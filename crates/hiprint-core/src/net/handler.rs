//! The application-facing hook surface.

use super::session::SessionCtx;
use hiprint_proto::socketio::Value;

/// Why a handshake was refused. Rendered into a socket.io `CONNECT_ERROR`.
#[derive(Debug, Clone)]
pub struct AuthError {
    pub message: String,
    pub data: Option<Value>,
}

impl AuthError {
    /// Matches what the Electron client sends: message `Authentication error`
    /// with `data.content` carrying the human-readable reason.
    pub fn token_mismatch() -> Self {
        AuthError {
            message: "Authentication error".into(),
            data: Some(Value::Object(
                [(
                    "content".to_string(),
                    Value::String("Token 错误".to_string()),
                )]
                .into_iter()
                .collect(),
            )),
        }
    }
}

#[async_trait::async_trait]
pub trait EventHandler: Send + Sync + 'static {
    /// Called on the socket.io CONNECT packet, before the connect reply is
    /// sent. Returning `Err` rejects the connection.
    async fn authorize(&self, _ctx: &SessionCtx, _auth: Option<&Value>) -> Result<(), AuthError> {
        Ok(())
    }

    /// The client is connected and authenticated. Push the initial state here
    /// (`printerList`, `clientInfo`).
    async fn on_connect(&self, ctx: &SessionCtx);

    /// An event arrived. `args` already has binary attachments resolved.
    async fn on_event(&self, ctx: &SessionCtx, name: &str, args: Vec<Value>);

    async fn on_disconnect(&self, _ctx: &SessionCtx) {}
}
