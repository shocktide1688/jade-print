//! Serial task queue.
//!
//! The Electron client ran prints through `concurrent-tasks` with
//! `concurrency: 1` and released the slot from a `done` callback stored in a
//! map keyed by task id. If that callback was ever lost — a crash in the
//! renderer, a printer error path that returned early — the queue stalled
//! permanently and every later job waited forever.
//!
//! Here the slot is a semaphore permit that is released by scope, so it cannot
//! leak, and each task additionally gets a timeout so one wedged job cannot
//! block the queue indefinitely.

use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Semaphore;

#[derive(Debug)]
pub enum QueueError<E> {
    /// The task exceeded the queue's timeout and was abandoned.
    Timeout,
    /// The task itself failed.
    Inner(E),
}

impl<E: std::fmt::Display> std::fmt::Display for QueueError<E> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            QueueError::Timeout => write!(f, "task timed out"),
            QueueError::Inner(e) => write!(f, "{e}"),
        }
    }
}

impl<E: std::error::Error + 'static> std::error::Error for QueueError<E> {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            QueueError::Timeout => None,
            QueueError::Inner(e) => Some(e),
        }
    }
}

#[derive(Clone)]
pub struct SerialQueue {
    semaphore: Arc<Semaphore>,
    timeout: Duration,
}

impl SerialQueue {
    /// A queue that runs one task at a time and abandons a task after
    /// `timeout`.
    pub fn new(timeout: Duration) -> Self {
        SerialQueue {
            semaphore: Arc::new(Semaphore::new(1)),
            timeout,
        }
    }

    pub fn timeout(&self) -> Duration {
        self.timeout
    }

    /// Run `task` once the queue is free. The permit is released when the task
    /// finishes, fails, or times out.
    pub async fn run<F, T, E>(&self, label: &str, task: F) -> Result<T, QueueError<E>>
    where
        F: std::future::Future<Output = Result<T, E>>,
    {
        let _permit = self
            .semaphore
            .acquire()
            .await
            .expect("the queue semaphore is never closed");
        match tokio::time::timeout(self.timeout, task).await {
            Ok(Ok(value)) => Ok(value),
            Ok(Err(e)) => Err(QueueError::Inner(e)),
            Err(_) => {
                tracing::error!(task = label, timeout = ?self.timeout, "task timed out; releasing the queue slot");
                Err(QueueError::Timeout)
            }
        }
    }

    /// Whether a task currently holds the slot. Drives the main window's
    /// "printing" indicator.
    pub fn is_busy(&self) -> bool {
        self.semaphore.available_permits() == 0
    }

    /// Wait until no task holds the slot.
    pub async fn wait_idle(&self) {
        let _permit = self
            .semaphore
            .acquire()
            .await
            .expect("the queue semaphore is never closed");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[tokio::test]
    async fn runs_one_task_at_a_time() {
        let queue = SerialQueue::new(Duration::from_secs(5));
        let concurrent = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));

        let mut handles = Vec::new();
        for _ in 0..8 {
            let q = queue.clone();
            let concurrent = concurrent.clone();
            let peak = peak.clone();
            handles.push(tokio::spawn(async move {
                q.run("job", async {
                    let now = concurrent.fetch_add(1, Ordering::SeqCst) + 1;
                    peak.fetch_max(now, Ordering::SeqCst);
                    tokio::time::sleep(Duration::from_millis(5)).await;
                    concurrent.fetch_sub(1, Ordering::SeqCst);
                    Ok::<_, ()>(())
                })
                .await
            }));
        }
        for h in handles {
            h.await.unwrap().unwrap();
        }
        assert_eq!(peak.load(Ordering::SeqCst), 1, "tasks must not overlap");
        assert!(!queue.is_busy());
    }

    #[tokio::test]
    async fn reports_busy_while_a_task_runs() {
        let queue = SerialQueue::new(Duration::from_secs(5));
        assert!(!queue.is_busy());

        let q = queue.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        let handle = tokio::spawn(async move {
            q.run("job", async {
                tx.send(()).unwrap();
                tokio::time::sleep(Duration::from_millis(80)).await;
                Ok::<_, ()>(())
            })
            .await
        });

        rx.await.unwrap();
        assert!(queue.is_busy(), "should be busy while the task runs");
        handle.await.unwrap().unwrap();
        assert!(!queue.is_busy());
    }

    #[tokio::test]
    async fn a_timed_out_task_releases_the_slot() {
        let queue = SerialQueue::new(Duration::from_millis(40));
        let result = queue
            .run("wedged", async {
                tokio::time::sleep(Duration::from_secs(30)).await;
                Ok::<_, ()>(())
            })
            .await;
        assert!(matches!(result, Err(QueueError::Timeout)));
        assert!(!queue.is_busy(), "the slot must not leak after a timeout");

        // The queue must still accept work afterwards.
        let after = queue.run("next", async { Ok::<_, ()>(7) }).await.unwrap();
        assert_eq!(after, 7);
    }

    #[tokio::test]
    async fn a_failing_task_releases_the_slot() {
        let queue = SerialQueue::new(Duration::from_secs(5));
        let result = queue
            .run("boom", async { Err::<(), _>("printer offline") })
            .await;
        assert!(matches!(result, Err(QueueError::Inner("printer offline"))));
        assert!(!queue.is_busy());
    }

    #[tokio::test]
    async fn a_panicking_task_does_not_wedge_the_queue() {
        // The permit is held by a guard, so unwinding releases it.
        let queue = SerialQueue::new(Duration::from_secs(5));
        let q = queue.clone();
        let handle = tokio::spawn(async move {
            q.run("panic", async {
                panic!("renderer blew up");
                #[allow(unreachable_code)]
                Ok::<_, ()>(())
            })
            .await
        });
        assert!(handle.await.is_err(), "the panic should propagate");
        assert!(!queue.is_busy(), "the slot must be released on unwind");

        let after = queue.run("next", async { Ok::<_, ()>(1) }).await.unwrap();
        assert_eq!(after, 1);
    }

    #[tokio::test]
    async fn wait_idle_waits_for_the_running_task() {
        let queue = SerialQueue::new(Duration::from_secs(5));
        let q = queue.clone();
        tokio::spawn(async move {
            q.run("job", async {
                tokio::time::sleep(Duration::from_millis(60)).await;
                Ok::<_, ()>(())
            })
            .await
            .unwrap();
        });
        tokio::time::sleep(Duration::from_millis(10)).await;
        queue.wait_idle().await;
        assert!(!queue.is_busy());
    }
}
