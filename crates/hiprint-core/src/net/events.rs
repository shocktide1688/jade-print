//! The event surface exposed to plugin clients.
//!
//! Implements the twelve inbound events of the local server and the eight of
//! the transit client, with the payload shapes and callback names the
//! `vue-plugin-hiprint` ecosystem depends on.
//!
//! Deliberately preserved quirks, because plugin clients depend on them:
//!
//! * `success` and `successs` are both emitted, `successs` first — the latter
//!   is what `vue-plugin-hiprint` < 0.0.56 listens for.
//! * `getPaperSizeInfo` answers nothing at all when there is no answer, rather
//!   than emitting `null`.
//! * `address` normalises anything unrecognised to `all`, and answers the
//!   retired types with a three-argument payload.
//! * `printByFragments` counts *packets*, not distinct indices, and drops
//!   expired tasks silently. Both are bugs, but changing them changes what
//!   existing clients observe.

use super::handler::{AuthError, EventHandler};
use super::emitter::Emitter;
use super::session::SessionCtx;
use crate::config::Config;
use crate::db::{NewLogEntry, PrintLogStore};
use crate::platform::{Platform, PlatformError, UiSink};
use crate::print::{
    ClientType, JobKind, PaperSizeInfo, PrintJob, PrintOutcome, PrinterInfo, RenderRequest,
    SerialQueue,
};
use hiprint_proto::socketio::Value;
use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::{Mutex, RwLock};

/// Which side of the connection the events are arriving on. The two differ in
/// how IPP callbacks carry `replyId` and in which events exist at all.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    Local,
    Transit,
}

/// How long an incomplete fragment task is kept.
const FRAGMENT_EXPIRE: Duration = Duration::from_secs(10 * 60);
/// How often expired fragment tasks are swept.
const FRAGMENT_CHECK_INTERVAL: Duration = Duration::from_secs(5 * 60);

struct FragmentTask {
    total: u64,
    count: u64,
    /// Sparse by design: index is the position in the final document.
    fragments: Vec<Option<String>>,
    update_time: Instant,
}

pub struct Dispatcher<P: Platform, U: UiSink> {
    pub config: Arc<RwLock<Config>>,
    pub store: Arc<PrintLogStore>,
    pub platform: Arc<P>,
    pub ui: Arc<U>,
    pub print_queue: SerialQueue,
    pub render_queue: SerialQueue,
    side: Side,
    fragments: Arc<Mutex<HashMap<String, FragmentTask>>>,
    fragment_watching: Arc<AtomicBool>,
}

impl<P: Platform, U: UiSink> Dispatcher<P, U> {
    /// Emit `ippPrinterCallback` / `ippRequestCallback` in the error shape.
    ///
    /// Codec errors keep `type: "Error"`; platform errors carry their original
    /// kind, which is how `IppResponseError` reaches the plugin client.
    fn emit_ipp_error(
        &self,
        ctx: &(dyn Emitter + Send + Sync),
        event: &str,
        kind: &str,
        message: &str,
        side: Side,
        reply_id: Option<&Value>,
    ) {
        let mut fields = vec![
            ("type", Value::String(kind.to_string())),
            ("msg", Value::String(message.to_string())),
        ];
        if side == Side::Transit {
            fields.push(("replyId", reply_id.cloned().unwrap_or(Value::Null)));
        }
        ctx.emit(event, vec![obj(fields)]);
    }

    fn emit_ipp_codec_error(
        &self,
        ctx: &(dyn Emitter + Send + Sync),
        event: &str,
        err: &hiprint_proto::ipp::IppError,
        side: Side,
        reply_id: Option<&Value>,
    ) {
        self.emit_ipp_error(ctx, event, "Error", &err.message, side, reply_id);
    }

    fn emit_ipp_platform_error(
        &self,
        ctx: &(dyn Emitter + Send + Sync),
        event: &str,
        err: &PlatformError,
        side: Side,
        reply_id: Option<&Value>,
    ) {
        self.emit_ipp_error(ctx, event, &err.kind, &err.message, side, reply_id);
    }

    pub fn new(
        config: Arc<RwLock<Config>>,
        store: Arc<PrintLogStore>,
        platform: Arc<P>,
        ui: Arc<U>,
        side: Side,
        queue_timeout: Duration,
    ) -> Self {
        Dispatcher {
            config,
            store,
            platform,
            ui,
            print_queue: SerialQueue::new(queue_timeout),
            render_queue: SerialQueue::new(queue_timeout),
            side,
            fragments: Arc::new(Mutex::new(HashMap::new())),
            fragment_watching: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn side(&self) -> Side {
        self.side
    }

    // ---------------------------------------------------------------- payloads

    /// `clientInfo`: ten fields, with Node-style platform and architecture.
    pub async fn client_info(&self) -> Value {
        let host = self.platform.host_info().await;
        let net = self.platform.network_addresses().await;
        let port = self.config.read().await.port;
        let nick_name = self.config.read().await.nick_name.clone();
        let ip = net.ip.clone().unwrap_or_default();
        obj(vec![
            ("hostname", Value::String(host.hostname)),
            ("version", Value::String(host.version)),
            ("platform", Value::String(host.platform)),
            ("arch", Value::String(host.arch)),
            ("mac", opt_string(net.mac)),
            ("ip", opt_string(net.ip)),
            ("ipv6", opt_string(net.ipv6)),
            (
                "clientUrl",
                Value::String(format!("http://{ip}:{port}")),
            ),
            ("machineId", Value::String(host.machine_id)),
            ("nickName", Value::String(nick_name)),
        ])
    }

    async fn printer_list_value(&self) -> Value {
        let printers = self.platform.printers().await;
        printers_to_value(printers)
    }

    // ------------------------------------------------------------------ events

    pub async fn handle_address(&self, ctx: &(dyn Emitter + Send + Sync), address_type: Option<&str>) {
        match address_type {
            Some("ip") | Some("ipv6") => {
                let net = self.platform.network_addresses().await;
                let value = if address_type == Some("ip") {
                    opt_string(net.ip)
                } else {
                    opt_string(net.ipv6)
                };
                ctx.emit(
                    "address",
                    vec![Value::String(address_type.unwrap().to_string()), value],
                );
            }
            Some("dns") | Some("interface") | Some("vboxnet") => {
                ctx.emit(
                    "address",
                    vec![
                        Value::String(address_type.unwrap().to_string()),
                        Value::Null,
                        Value::String("This type is removed.".to_string()),
                    ],
                );
            }
            other => {
                // Anything else, including `mac`, `all` and no argument at all,
                // collapses to one of the two async lookups.
                let normalised = if other == Some("mac") { "mac" } else { "all" };
                let net = self.platform.network_addresses().await;
                let value = if normalised == "mac" {
                    opt_string(net.mac)
                } else {
                    obj(vec![
                        ("ip", opt_string(net.ip)),
                        ("ipv6", opt_string(net.ipv6)),
                        ("mac", opt_string(net.mac)),
                    ])
                };
                ctx.emit(
                    "address",
                    vec![Value::String(normalised.to_string()), value],
                );
            }
        }
    }

    pub async fn handle_refresh_printer_list(&self, ctx: &(dyn Emitter + Send + Sync)) {
        ctx.emit("printerList", vec![self.printer_list_value().await]);
    }

    /// Windows-only. Emits nothing at all when there is no answer, which is
    /// what the Electron client did and what clients still expect.
    pub async fn handle_get_paper_size_info(&self, ctx: &(dyn Emitter + Send + Sync), arg: Option<&Value>) {
        let requested = match arg {
            Some(Value::String(s)) => Some(s.clone()),
            Some(Value::Object(_)) => arg
                .and_then(|a| a.get("printer"))
                .and_then(Value::as_str)
                .map(|s| s.to_string()),
            _ => None,
        };
        let Some(all) = self.platform.paper_size_info(requested.as_deref()).await else {
            return;
        };
        let payload = match requested {
            Some(name) => match all.iter().find(|p| p.printer_name == name) {
                Some(found) => paper_info_to_value(found),
                // Printer not found: stay silent, as before.
                None => return,
            },
            None => Value::Array(all.iter().map(paper_info_to_value).collect()),
        };
        ctx.emit("paperSizeInfo", vec![payload]);
    }

    /// `news`: the main print entry point.
    pub async fn handle_news(&self, ctx: &(dyn Emitter + Send + Sync), payload: Value, client_type: ClientType) {
        let Some(job) = self.build_print_job(ctx, payload, client_type) else {
            return;
        };
        self.run_print_job(ctx, job).await;
    }

    /// `printByFragments`: assemble an HTML document from ordered pieces.
    pub async fn handle_print_by_fragments(
        &self,
        ctx: &(dyn Emitter + Send + Sync),
        payload: Value,
        client_type: ClientType,
    ) {
        let Some(id) = payload.get("id").and_then(Value::as_str) else {
            tracing::warn!("printByFragments without an id");
            return;
        };
        let id = id.to_string();
        let Some(total) = payload.get("total").and_then(Value::as_f64) else {
            tracing::warn!(id = %id, "printByFragments without a total");
            return;
        };
        let Some(index) = payload.get("index").and_then(Value::as_f64) else {
            tracing::warn!(id = %id, "printByFragments without an index");
            return;
        };
        let Some(fragment) = payload.get("htmlFragment").and_then(Value::as_str) else {
            tracing::warn!(id = %id, "printByFragments without an htmlFragment");
            return;
        };
        let total = total.max(0.0) as u64;
        let index = index.max(0.0) as usize;

        let assembled = {
            let mut map = self.fragments.lock().await;
            let entry = map.entry(id.clone()).or_insert_with(|| FragmentTask {
                // `total` is taken from the first packet only; later packets
                // cannot change it.
                total,
                count: 0,
                fragments: Vec::new(),
                update_time: Instant::now(),
            });
            if entry.fragments.len() <= index {
                entry.fragments.resize(index + 1, None);
            }
            entry.fragments[index] = Some(fragment.to_string());
            // Counts packets received, not distinct indices. A retransmitted
            // index therefore pushes `count` past `total` and the task never
            // completes — preserved deliberately.
            entry.count += 1;
            entry.update_time = Instant::now();

            if entry.count == entry.total {
                let done = map.remove(&id).expect("entry was just inserted");
                Some(
                    done.fragments
                        .iter()
                        .map(|f| f.clone().unwrap_or_default())
                        .collect::<String>(),
                )
            } else {
                None
            }
        };

        self.start_fragment_watch();

        if let Some(html) = assembled {
            let mut merged = payload.clone();
            set_field(&mut merged, "html", Value::String(html));
            self.handle_news(ctx, merged, client_type).await;
        }
    }

    /// Sweep expired fragment tasks. A single timer for the whole map, started
    /// on demand and stopped when the map empties.
    fn start_fragment_watch(&self) {
        if self.fragment_watching.swap(true, Ordering::SeqCst) {
            return;
        }
        let fragments = self.fragments.clone();
        let watching = self.fragment_watching.clone();
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(FRAGMENT_CHECK_INTERVAL).await;
                let mut map = fragments.lock().await;
                let before = map.len();
                map.retain(|_, task| task.update_time.elapsed() <= FRAGMENT_EXPIRE);
                let removed = before - map.len();
                if removed > 0 {
                    // Expired tasks disappear without notifying the client, which
                    // is the existing behaviour; log it so it is diagnosable.
                    tracing::warn!(removed, "dropped expired printByFragments tasks");
                }
                if map.is_empty() {
                    watching.store(false, Ordering::SeqCst);
                    break;
                }
            }
        });
    }

    pub async fn handle_render(
        &self,
        ctx: &(dyn Emitter + Send + Sync),
        kind: RenderKind,
        payload: Value,
        client_type: ClientType,
    ) {
        let Some(mut request) = self.build_render_request(ctx, payload, client_type) else {
            return;
        };
        let template_id = request.template_id.clone();
        let reply_id = request.reply_id.clone();
        let ui = self.ui.clone();

        // `render-print` goes through the same printer selection and status
        // gate as `news`, and writes a log row; the jpeg and pdf variants do
        // neither.
        if kind == RenderKind::Print {
            match self
                .resolve_printer(request.requested_printer.as_deref())
                .await
            {
                PrinterResolution::Abnormal {
                    device,
                    status,
                    status_msg,
                } => {
                    let label = request
                        .requested_printer
                        .clone()
                        .unwrap_or_else(|| device.clone());
                    tracing::warn!(
                        printer = %device,
                        status,
                        status_msg = %status_msg,
                        "render-print rejected: printer abnormal"
                    );
                    emit_render_error(
                        ctx,
                        kind,
                        &format!("{label}打印机异常"),
                        &template_id,
                        &reply_id,
                    );
                    return;
                }
                PrinterResolution::Ok(device) => request.device_name = Some(device),
            }
        }

        let result = self
            .render_queue
            .run("render", self.run_render(kind, &request))
            .await;

        ui.print_task(self.render_queue.is_busy());

        match (kind, result) {
            (_, Err(crate::print::QueueError::Timeout)) => {
                emit_render_error(ctx, kind, "渲染超时", &template_id, &reply_id);
                if kind == RenderKind::Print {
                    self.log_render_print(&request, "failed", Some("渲染超时"));
                }
            }
            (RenderKind::Print, Ok(Ok(_))) => {
                ctx.emit(
                    "render-print-success",
                    vec![obj(vec![
                        ("msg", Value::String("打印成功".into())),
                        ("templateId", template_id.clone().unwrap_or(Value::Null)),
                        ("replyId", reply_id.clone().unwrap_or(Value::Null)),
                    ])],
                );
                self.log_render_print(&request, "success", None);
            }
            (RenderKind::Print, Ok(Err(e))) => {
                emit_render_error(ctx, kind, &e.message, &template_id, &reply_id);
                self.log_render_print(&request, "failed", Some(&e.message));
            }
            (RenderKind::Jpeg, Ok(Ok(buffer))) => {
                ctx.emit(
                    "render-jpeg-success",
                    vec![obj(vec![
                        ("msg", Value::String("获取 jpeg 成功".into())),
                        ("templateId", template_id.clone().unwrap_or(Value::Null)),
                        ("buffer", Value::Binary(buffer)),
                        ("replyId", reply_id.clone().unwrap_or(Value::Null)),
                    ])],
                );
            }
            (RenderKind::Jpeg, Ok(Err(_))) => {
                // The Electron client reported every jpeg failure with this
                // wording, including "png".
                emit_render_error(ctx, kind, "获取 png 失败", &template_id, &reply_id);
            }
            (RenderKind::Pdf, Ok(Ok(buffer))) => {
                // Note: no `msg` on the success payload, matching render.js.
                ctx.emit(
                    "render-pdf-success",
                    vec![obj(vec![
                        ("templateId", template_id.clone().unwrap_or(Value::Null)),
                        ("buffer", Value::Binary(buffer)),
                        ("replyId", reply_id.clone().unwrap_or(Value::Null)),
                    ])],
                );
            }
            (RenderKind::Pdf, Ok(Err(_))) => {
                emit_render_error(ctx, kind, "获取 pdf 失败", &template_id, &reply_id);
            }
        }
    }

    fn log_render_print(&self, request: &RenderRequest, status: &str, error_message: Option<&str>) {
        let entry = NewLogEntry {
            socket_id: request.socket_id.clone(),
            client_type: Some(request.client_type.as_str().to_string()),
            printer: request.device_name.clone(),
            template_id: request
                .template_id
                .as_ref()
                .and_then(Value::as_str)
                .map(|s| s.to_string()),
            data: Some(
                serde_json::to_string(&request.raw.to_json_lossy()).unwrap_or_default(),
            ),
            page_num: request.raw.get("pageNum").and_then(Value::as_f64).map(|n| n as i64),
            status: Some(status.to_string()),
            re_print_able: Some(1),
            error_message: error_message.map(|s| s.to_string()),
        };
        if let Err(e) = self.store.insert(&entry) {
            tracing::error!(error = %e, "failed to record render-print log");
        }
    }

    async fn run_render(
        &self,
        kind: RenderKind,
        request: &RenderRequest,
    ) -> Result<Result<Vec<u8>, PlatformError>, std::convert::Infallible> {
        let outcome = match kind {
            RenderKind::Print => self
                .platform
                .render_print(request)
                .await
                .map(|_| Vec::new()),
            RenderKind::Jpeg => self.platform.render_jpeg(request).await,
            RenderKind::Pdf => self.platform.render_pdf(request).await,
        };
        Ok(outcome)
    }

    pub async fn handle_get_print_status(&self, ctx: &(dyn Emitter + Send + Sync), payload: Value) {
        let ids: Vec<String> = match payload.get("templateIds") {
            Some(Value::Array(items)) => items
                .iter()
                .filter_map(Value::as_str)
                .map(|s| s.to_string())
                .collect(),
            _ => Vec::new(),
        };
        match self.store.query_status(&ids) {
            Ok(rows) => {
                let value = serde_json::to_value(&rows).unwrap_or(serde_json::Value::Null);
                ctx.emit("printStatus", vec![Value::from(value)]);
            }
            Err(e) => {
                ctx.emit(
                    "printStatusError",
                    vec![obj(vec![("msg", Value::String(e.to_string()))])],
                );
            }
        }
    }

    /// `ippPrint`: replicates `ipp.Printer#execute` end to end — message
    /// assembly, encoding, the HTTP POST, response parsing, and the two events
    /// the plugin client observes.
    pub async fn handle_ipp_print(
        &self,
        ctx: &(dyn Emitter + Send + Sync),
        payload: Value,
    ) {
        let reply_id = payload.get("replyId").cloned();
        let url = payload
            .get("url")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let opt = payload.get("opt").cloned();
        // Printer#_message defaults the operation to Get-Printer-Attributes.
        let action = payload
            .get("action")
            .and_then(Value::as_str)
            .unwrap_or("Get-Printer-Attributes");
        // utils.js wrapped every message with Object.assign defaults:
        // `{ "operation-attributes-tag": { "requesting-user-name": "hiPrint" } }`.
        // A caller-provided operation-attributes-tag (even an empty object)
        // replaces the default wholesale, matching Object.assign.
        let default_attrs = obj(vec![(
            "requesting-user-name",
            Value::String("hiPrint".into()),
        )]);
        let message = match payload.get("message").cloned() {
            Some(Value::Object(mut map)) => {
                map.entry("operation-attributes-tag".to_string())
                    .or_insert(default_attrs);
                Value::Object(map)
            }
            // The original ignored non-object messages entirely, leaving the
            // defaults in place.
            _ => obj(vec![("operation-attributes-tag", default_attrs)]),
        };

        // 1. assemble and encode. Errors here are what used to escape as
        //    {type, msg} on ippPrinterCallback.
        let connected = print_connected_payload(&url, opt.as_ref());
        let bytes = match (ipp_message(&url, opt.as_ref(), action, &message), message_has_data(&message))
        {
            (Ok(mut msg), true) => {
                // Printer.execute passes message.data straight through; the
                // dispatcher's own coercion (string -> utf-8 bytes) ran before
                // it in utils.js.
                match coerce_data(&message) {
                    Some(data) => {
                        if let Value::Object(map) = &mut msg {
                            map.insert("data".into(), Value::Binary(data));
                        }
                        ipp_serialize(&msg)
                    }
                    None => ipp_serialize(&msg),
                }
            }
            (Ok(msg), false) => ipp_serialize(&msg),
            (Err(e), _) => {
                self.emit_ipp_codec_error(ctx, "ippPrinterCallback", &e, self.side, reply_id.as_ref());
                return;
            }
        };
        let bytes = match bytes {
            Ok(bytes) => bytes,
            Err(e) => {
                self.emit_ipp_codec_error(ctx, "ippPrinterCallback", &e, self.side, reply_id.as_ref());
                return;
            }
        };

        // The connected event goes out before the callback, exactly as the
        // original emitted the Printer instance before executing.
        let connected_payload = match self.side {
            Side::Local => connected,
            Side::Transit => obj(vec![
                ("printer", connected),
                ("replyId", reply_id.clone().unwrap_or(Value::Null)),
            ]),
        };
        ctx.emit("ippPrinterConnected", vec![connected_payload]);

        // 2. POST and parse.
        match self.platform.ipp_http_post(&url, &bytes).await {
            Ok((200, body)) => match ipp_parse(&body) {
                Ok(mut res) => {
                    // request.js deletes `operation` before the callback.
                    if let Value::Object(map) = &mut res {
                        map.remove("operation");
                    }
                    let first = match self.side {
                        Side::Local => Value::Null,
                        Side::Transit => obj(vec![(
                            "replyId",
                            reply_id.clone().unwrap_or(Value::Null),
                        )]),
                    };
                    ctx.emit("ippPrinterCallback", vec![first, res]);
                }
                Err(e) => {
                    self.emit_ipp_codec_error(ctx, "ippPrinterCallback", &e, self.side, reply_id.as_ref());
                }
            },
            Ok((status, _)) => {
                let err = PlatformError::with_kind(
                    "IppResponseError",
                    format!("Received unexpected response status {status} from the printer"),
                );
                self.emit_ipp_platform_error(ctx, "ippPrinterCallback", &err, self.side, reply_id.as_ref());
            }
            Err(e) => {
                self.emit_ipp_platform_error(ctx, "ippPrinterCallback", &e, self.side, reply_id.as_ref());
            }
        }
    }

    /// `ippRequest`: raw message passthrough — `ipp.serialize(data)`, POST,
    /// parse, callback. No Printer wrapping happens here.
    pub async fn handle_ipp_request(
        &self,
        ctx: &(dyn Emitter + Send + Sync),
        payload: Value,
    ) {
        let reply_id = payload.get("replyId").cloned();
        let url = payload
            .get("url")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let data = payload.get("data").cloned().unwrap_or(Value::Null);

        let bytes = match ipp_serialize(&data) {
            Ok(bytes) => bytes,
            Err(e) => {
                self.emit_ipp_codec_error(ctx, "ippRequestCallback", &e, self.side, reply_id.as_ref());
                return;
            }
        };

        match self.platform.ipp_http_post(&url, &bytes).await {
            Ok((200, body)) => match ipp_parse(&body) {
                Ok(mut res) => {
                    if let Value::Object(map) = &mut res {
                        map.remove("operation");
                    }
                    let first = match self.side {
                        Side::Local => Value::Null,
                        Side::Transit => obj(vec![(
                            "replyId",
                            reply_id.clone().unwrap_or(Value::Null),
                        )]),
                    };
                    ctx.emit("ippRequestCallback", vec![first, res]);
                }
                Err(e) => {
                    self.emit_ipp_codec_error(ctx, "ippRequestCallback", &e, self.side, reply_id.as_ref());
                }
            },
            Ok((status, _)) => {
                let err = PlatformError::with_kind(
                    "IppResponseError",
                    format!("Received unexpected response status {status} from the printer"),
                );
                self.emit_ipp_platform_error(ctx, "ippRequestCallback", &err, self.side, reply_id.as_ref());
            }
            Err(e) => {
                self.emit_ipp_platform_error(ctx, "ippRequestCallback", &e, self.side, reply_id.as_ref());
            }
        }
    }

    // ------------------------------------------------------------- job plumbing

    fn build_print_job(
        &self,
        ctx: &(dyn Emitter + Send + Sync),
        payload: Value,
        client_type: ClientType,
    ) -> Option<PrintJob> {
        if !matches!(payload, Value::Object(_)) {
            tracing::warn!("print payload is not an object; ignoring");
            return None;
        }
        let task_id = uuid::Uuid::now_v7().to_string();
        let socket_id = Some(ctx.sid().to_string());
        let reply_id = payload.get("replyId").cloned();
        let template_id = payload
            .get("templateId")
            .and_then(Value::as_str)
            .map(|s| s.to_string());

        let kind = JobKind::from_type(payload.get("type").and_then(Value::as_str));
        let pdf_blob = match payload.get("pdf_blob") {
            Some(Value::Binary(b)) => Some(b.clone()),
            _ => None,
        };

        // The Electron client injected these three before dispatching, so they
        // also appear in `print_logs.data`.
        let mut raw = payload.clone();
        set_field(&mut raw, "socketId", Value::String(ctx.sid().to_string()));
        set_field(&mut raw, "taskId", Value::String(task_id.clone()));
        set_field(
            &mut raw,
            "clientType",
            Value::String(client_type.as_str().to_string()),
        );
        // `pdf_blob` is removed before logging, which is why blob_pdf jobs
        // cannot be reprinted.
        remove_field(&mut raw, "pdf_blob");

        Some(PrintJob {
            task_id,
            client_type,
            socket_id,
            reply_id,
            template_id,
            requested_printer: printer_name(payload.get("printer")),
            device_name: String::new(),
            kind,
            html: payload.get("html").and_then(Value::as_str).map(String::from),
            pdf_path: payload
                .get("pdf_path")
                .and_then(Value::as_str)
                .map(String::from),
            pdf_blob,
            params: crate::print::PrintParams::from_payload(&payload),
            pdf_params: crate::print::PdfParams::from_payload(&payload, true),
            pdf_print_params: crate::print::PdfPrintParams::from_payload(&payload),
            page_num: payload.get("pageNum").and_then(Value::as_f64).map(|n| n as i64),
            re_print_able: payload
                .get("rePrintAble")
                .and_then(Value::as_f64)
                .map(|n| n as i64)
                .unwrap_or(1)
                != 0,
            raw,
        })
    }

    fn build_render_request(
        &self,
        ctx: &(dyn Emitter + Send + Sync),
        payload: Value,
        client_type: ClientType,
    ) -> Option<RenderRequest> {
        if !matches!(payload, Value::Object(_)) {
            tracing::warn!("render payload is not an object; ignoring");
            return None;
        }
        let template = payload.get("template").cloned();
        // `render.html` fell back to `template.id`, but in the jpeg handler
        // `template` resolved to the PrintTemplate *instance* rather than the
        // template JSON. Reading the id off the JSON is what was intended.
        let template_id = payload
            .get("templateId")
            .cloned()
            .or_else(|| template.as_ref().and_then(|t| t.get("id")).cloned());

        let mut raw = payload.clone();
        set_field(&mut raw, "socketId", Value::String(ctx.sid().to_string()));
        set_field(
            &mut raw,
            "taskId",
            Value::String(uuid::Uuid::now_v7().to_string()),
        );
        set_field(
            &mut raw,
            "clientType",
            Value::String(client_type.as_str().to_string()),
        );

        Some(RenderRequest {
            task_id: uuid::Uuid::now_v7().to_string(),
            client_type,
            socket_id: Some(ctx.sid().to_string()),
            reply_id: payload.get("replyId").cloned(),
            template_id,
            requested_printer: printer_name(payload.get("printer")),
            device_name: None,
            template,
            data: payload.get("data").cloned(),
            html: payload.get("html").and_then(Value::as_str).map(String::from),
            params: crate::print::PrintParams::from_payload(&payload),
            pdf_params: crate::print::PdfParams::from_payload(&payload, false),
            raw,
        })
    }

    /// Resolve which printer to use and whether it is in a printable state.
    async fn resolve_printer(&self, requested: Option<&str>) -> PrinterResolution {
        let configured = self.config.read().await.default_printer.clone();
        let mut target = requested
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string())
            .unwrap_or(configured);

        let printers = self.platform.printers().await;
        if target.is_empty() {
            if let Some(default) = printers.iter().find(|p| p.is_default) {
                target = default.name.clone();
            }
        }

        let faulty = printers
            .iter()
            .find(|p| p.name == target)
            .filter(|p| !p.is_printable());
        match faulty {
            Some(p) => PrinterResolution::Abnormal {
                device: target,
                status: p.status,
                status_msg: self.platform.printer_status_message(&p.name).await,
            },
            None => PrinterResolution::Ok(target),
        }
    }

    async fn run_print_job(&self, ctx: &(dyn Emitter + Send + Sync), job: PrintJob) {
        self.execute_print(Some(ctx), job, true).await;
    }

    /// Shared print path.
    ///
    /// `ctx` is `None` for reprints, which must not emit anything: the Electron
    /// client cleared `socketId` before dispatching, so every
    /// `socket && socket.emit(...)` short-circuited. `use_queue` is also false
    /// for reprints, which bypassed `PRINT_RUNNER` entirely.
    async fn execute_print(&self, ctx: Option<&(dyn Emitter + Send + Sync)>, mut job: PrintJob, use_queue: bool) {
        let ui = self.ui.clone();
        let resolution = self.resolve_printer(job.requested_printer.as_deref()).await;

        let device = match resolution {
            PrinterResolution::Ok(device) => device,
            PrinterResolution::Abnormal {
                device,
                status,
                status_msg,
            } => {
                let label = job
                    .requested_printer
                    .clone()
                    .unwrap_or_else(|| device.clone());
                tracing::warn!(
                    printer = %device,
                    status,
                    status_msg = %status_msg,
                    template = ?job.template_id,
                    "print rejected: printer abnormal"
                );
                if let Some(ctx) = ctx {
                    emit_print_error(
                        ctx,
                        &format!("{label}打印机异常"),
                        job.template_id.as_deref(),
                        job.reply_id.as_ref(),
                    );
                }
                // The Electron client released the queue without logging this
                // path, so no print_logs row is written.
                return;
            }
        };
        job.device_name = device;

        // blob_pdf must carry its bytes; the Electron client rejected the job
        // before touching the printer.
        if job.kind == JobKind::BlobPdf && job.pdf_blob.is_none() {
            let msg = "blob_pdf类型打印缺少pdf_blob参数";
            tracing::warn!(template = ?job.template_id, "{msg}");
            if let Some(ctx) = ctx {
                emit_print_error(ctx, msg, job.template_id.as_deref(), job.reply_id.as_ref());
            }
            self.log_print(&job, "failed", Some(msg));
            return;
        }

        let result = if use_queue {
            let queued = self
                .print_queue
                .run("print", self.platform.print(&job))
                .await;
            ui.print_task(self.print_queue.is_busy());
            queued.map_err(|e| match e {
                crate::print::QueueError::Timeout => PlatformError::new("打印任务超时"),
                crate::print::QueueError::Inner(e) => e,
            })
        } else {
            self.platform.print(&job).await
        };

        match result {
            Ok(PrintOutcome { device_name, page_num }) => {
                let mut logged = job.clone();
                logged.device_name = device_name;
                if page_num.is_some() {
                    logged.page_num = page_num;
                }
                tracing::info!(
                    printer = %logged.device_name,
                    template = ?logged.template_id,
                    kind = logged.params_for_kind(),
                    pages = ?logged.page_num,
                    "print succeeded"
                );
                if let Some(ctx) = ctx {
                    emit_print_success(
                        ctx,
                        logged.template_id.as_deref(),
                        logged.reply_id.as_ref(),
                    );
                }
                self.log_print(&logged, "success", None);
            }
            Err(e) => {
                let msg = format!("打印失败: {}", e.message);
                tracing::warn!(printer = %job.device_name, error = %e.message, "print failed");
                if let Some(ctx) = ctx {
                    emit_print_error(ctx, &msg, job.template_id.as_deref(), job.reply_id.as_ref());
                }
                self.log_print(&job, "failed", Some(&e.message));
            }
        }
    }

    fn log_print(&self, job: &PrintJob, status: &str, error_message: Option<&str>) {
        let entry = NewLogEntry {
            socket_id: job.socket_id.clone(),
            client_type: Some(job.client_type.as_str().to_string()),
            printer: Some(job.device_name.clone()),
            template_id: job.template_id.clone(),
            data: Some(serde_json::to_string(&job.raw.to_json_lossy()).unwrap_or_default()),
            page_num: job.page_num,
            status: Some(status.to_string()),
            re_print_able: Some(if job.re_print_able { 1 } else { 0 }),
            error_message: error_message.map(|s| s.to_string()),
        };
        if let Err(e) = self.store.insert(&entry) {
            tracing::error!(error = %e, "failed to record print log");
        }
    }

    /// Rebuild and run a job from a stored log row, bypassing the queue.
    ///
    /// Mirrors `src/printLog.js`: `taskId`, `replyId` and `socketId` are
    /// cleared, `clientType` is forced to `local`, and no callback is emitted
    /// because there is no socket to emit to.
    pub async fn reprint(&self, ctx: &(dyn Emitter + Send + Sync), row_id: i64) -> Result<(), String> {
        let row = self
            .store
            .get_for_reprint(row_id)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| format!("打印记录 {row_id} 不存在"))?;
        let data = row.data.ok_or_else(|| "该记录没有可重打的数据".to_string())?;
        let json: serde_json::Value =
            serde_json::from_str(&data).map_err(|e| format!("打印记录数据损坏: {e}"))?;
        let mut payload = Value::from(json);
        remove_field(&mut payload, "taskId");
        remove_field(&mut payload, "replyId");
        remove_field(&mut payload, "socketId");
        set_field(
            &mut payload,
            "clientType",
            Value::String("local".to_string()),
        );

        let Some(job) = self.build_print_job(ctx, payload, ClientType::Local) else {
            return Err("打印记录无法转换为打印任务".into());
        };
        // No callbacks and no queue slot, matching src/printLog.js.
        self.execute_print(None, job, false).await;
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RenderKind {
    Print,
    Jpeg,
    Pdf,
}

enum PrinterResolution {
    Ok(String),
    Abnormal {
        device: String,
        status: u32,
        status_msg: String,
    },
}

/// The local-server event handler.
pub struct LocalHandler<P: Platform, U: UiSink> {
    dispatcher: Arc<Dispatcher<P, U>>,
    sessions: Arc<AtomicUsize>,
}

impl<P: Platform, U: UiSink> LocalHandler<P, U> {
    pub fn new(dispatcher: Arc<Dispatcher<P, U>>) -> Self {
        LocalHandler {
            dispatcher,
            sessions: Arc::new(AtomicUsize::new(0)),
        }
    }

    pub fn dispatcher(&self) -> &Arc<Dispatcher<P, U>> {
        &self.dispatcher
    }
}

#[async_trait::async_trait]
impl<P: Platform, U: UiSink> EventHandler for LocalHandler<P, U> {
    async fn authorize(&self, _ctx: &SessionCtx, auth: Option<&Value>) -> Result<(), AuthError> {
        let token = self.dispatcher.config.read().await.token.clone();
        if token.is_empty() {
            return Ok(());
        }
        let provided = auth.and_then(|a| a.get("token")).and_then(Value::as_str);
        if provided == Some(token.as_str()) {
            Ok(())
        } else {
            Err(AuthError::token_mismatch())
        }
    }

    async fn on_connect(&self, ctx: &SessionCtx) {
        let count = self.sessions.fetch_add(1, Ordering::SeqCst) + 1;
        self.dispatcher.ui.server_connection(count);

        if self.dispatcher.config.read().await.allow_notify {
            self.dispatcher.ui.notify(
                "新的连接",
                &format!("已建立新的连接，当前连接数：{count}"),
            );
        }

        // Order matters: printerList first, then clientInfo.
        ctx.emit("printerList", vec![self.dispatcher.printer_list_value().await]);
        ctx.emit("clientInfo", vec![self.dispatcher.client_info().await]);
    }

    async fn on_event(&self, ctx: &SessionCtx, name: &str, args: Vec<Value>) {
        let first = args.first();
        match name {
            "getClientInfo" => {
                ctx.emit("clientInfo", vec![self.dispatcher.client_info().await]);
            }
            "address" => {
                let address_type = first.and_then(Value::as_str);
                self.dispatcher.handle_address(ctx, address_type).await;
            }
            "refreshPrinterList" => {
                self.dispatcher.handle_refresh_printer_list(ctx).await;
            }
            "getPaperSizeInfo" => {
                self.dispatcher.handle_get_paper_size_info(ctx, first).await;
            }
            "news" => {
                let Some(payload) = first.cloned() else {
                    return;
                };
                self.dispatcher
                    .handle_news(ctx, payload, ClientType::Local)
                    .await;
            }
            "printByFragments" => {
                let Some(payload) = first.cloned() else {
                    return;
                };
                self.dispatcher
                    .handle_print_by_fragments(ctx, payload, ClientType::Local)
                    .await;
            }
            "render-print" | "render-jpeg" | "render-pdf" => {
                let Some(payload) = first.cloned() else {
                    return;
                };
                let kind = match name {
                    "render-print" => RenderKind::Print,
                    "render-jpeg" => RenderKind::Jpeg,
                    _ => RenderKind::Pdf,
                };
                self.dispatcher
                    .handle_render(ctx, kind, payload, ClientType::Local)
                    .await;
            }
            "getPrintStatus" => {
                let payload = first.cloned().unwrap_or(Value::Null);
                self.dispatcher.handle_get_print_status(ctx, payload).await;
            }
            "ippPrint" => {
                let Some(payload) = first.cloned() else {
                    return;
                };
                self.dispatcher.handle_ipp_print(ctx, payload).await;
            }
            "ippRequest" => {
                let Some(payload) = first.cloned() else {
                    return;
                };
                self.dispatcher.handle_ipp_request(ctx, payload).await;
            }
            other => {
                tracing::debug!(event = %other, "unhandled event");
            }
        }
    }

    async fn on_disconnect(&self, _ctx: &SessionCtx) {
        let count = self.sessions.load(Ordering::SeqCst).saturating_sub(1);
        self.sessions.store(count, Ordering::SeqCst);
        self.dispatcher.ui.server_connection(count);
    }
}

/// The transit-client event handler.
///
/// Deliberately does *not* handle `address`, `getPaperSizeInfo` or
/// `printByFragments`: the Electron client never registered them on the transit
/// side, and the README documents that transit services do not support paper
/// information.
pub struct TransitHandler<P: Platform, U: UiSink> {
    dispatcher: Arc<Dispatcher<P, U>>,
    transit_url: String,
}

impl<P: Platform, U: UiSink> TransitHandler<P, U> {
    pub fn new(dispatcher: Arc<Dispatcher<P, U>>, transit_url: impl Into<String>) -> Self {
        TransitHandler {
            dispatcher,
            transit_url: transit_url.into(),
        }
    }
}

#[async_trait::async_trait]
impl<P: Platform, U: UiSink> super::client::ClientEvents for TransitHandler<P, U> {
    async fn on_connect(&self, ctx: &super::client::ClientCtx) {
        self.dispatcher.ui.client_connection(true);
        if self.dispatcher.config.read().await.allow_notify {
            self.dispatcher.ui.notify(
                "已连接中转服务器",
                &format!("已连接至中转服务器【{}】，即刻开印！", self.transit_url),
            );
        }
        ctx.emit("printerList", vec![self.dispatcher.printer_list_value().await]);
        ctx.emit("clientInfo", vec![self.dispatcher.client_info().await]);
    }

    async fn on_event(&self, ctx: &super::client::ClientCtx, name: &str, args: Vec<Value>) {
        let first = args.first();
        match name {
            "getClientInfo" => {
                ctx.emit("clientInfo", vec![self.dispatcher.client_info().await]);
            }
            "refreshPrinterList" => {
                self.dispatcher.handle_refresh_printer_list(ctx).await;
            }
            "news" => {
                let Some(payload) = first.cloned() else {
                    return;
                };
                self.dispatcher
                    .handle_news(ctx, payload, ClientType::Transit)
                    .await;
            }
            "render-print" | "render-jpeg" | "render-pdf" => {
                let Some(payload) = first.cloned() else {
                    return;
                };
                let kind = match name {
                    "render-print" => RenderKind::Print,
                    "render-jpeg" => RenderKind::Jpeg,
                    _ => RenderKind::Pdf,
                };
                self.dispatcher
                    .handle_render(ctx, kind, payload, ClientType::Transit)
                    .await;
            }
            "getPrintStatus" => {
                let payload = first.cloned().unwrap_or(Value::Null);
                self.dispatcher.handle_get_print_status(ctx, payload).await;
            }
            "ippPrint" => {
                let Some(payload) = first.cloned() else {
                    return;
                };
                self.dispatcher.handle_ipp_print(ctx, payload).await;
            }
            "ippRequest" => {
                let Some(payload) = first.cloned() else {
                    return;
                };
                self.dispatcher.handle_ipp_request(ctx, payload).await;
            }
            other => {
                tracing::debug!(event = %other, "unhandled transit event");
            }
        }
    }

    async fn on_disconnect(&self, _ctx: &super::client::ClientCtx) {
        self.dispatcher.ui.client_connection(false);
    }
}


// ------------------------------------------------------------------ emit shapes

/// `successs` before `success`: the legacy name must arrive first so that
/// `vue-plugin-hiprint` < 0.0.56 sees it even if it stops listening after the
/// first callback.
fn emit_print_success(ctx: &(dyn Emitter + Send + Sync), template_id: Option<&str>, reply_id: Option<&Value>) {
    let payload = obj(vec![
        ("msg", Value::String("打印成功".into())),
        (
            "templateId",
            template_id
                .map(|s| Value::String(s.to_string()))
                .unwrap_or(Value::Null),
        ),
        ("replyId", reply_id.cloned().unwrap_or(Value::Null)),
    ]);
    ctx.emit("successs", vec![payload.clone()]);
    ctx.emit("success", vec![payload]);
}

fn emit_print_error(
    ctx: &(dyn Emitter + Send + Sync),
    msg: &str,
    template_id: Option<&str>,
    reply_id: Option<&Value>,
) {
    ctx.emit(
        "error",
        vec![obj(vec![
            ("msg", Value::String(msg.to_string())),
            (
                "templateId",
                template_id
                    .map(|s| Value::String(s.to_string()))
                    .unwrap_or(Value::Null),
            ),
            ("replyId", reply_id.cloned().unwrap_or(Value::Null)),
        ])],
    );
}

fn emit_render_error(
    ctx: &(dyn Emitter + Send + Sync),
    kind: RenderKind,
    msg: &str,
    template_id: &Option<Value>,
    reply_id: &Option<Value>,
) {
    let event = match kind {
        RenderKind::Print => "render-print-error",
        RenderKind::Jpeg => "render-jpeg-error",
        RenderKind::Pdf => "render-pdf-error",
    };
    ctx.emit(
        event,
        vec![obj(vec![
            ("msg", Value::String(msg.to_string())),
            ("templateId", template_id.clone().unwrap_or(Value::Null)),
            ("replyId", reply_id.clone().unwrap_or(Value::Null)),
        ])],
    );
}

// ------------------------------------------------------------------- utilities

/// utils.js coerced `message.data` to a Buffer before `Printer.execute`:
/// strings encoded via `message.encoding || utf-8`, anything else via
/// `Buffer.from`. Binary values arrive as bytes already; everything else
/// matches the original's JSON-shape miss and gets dropped (the serializer
/// then rejects it, exactly as `data must be a Buffer` used to).
fn coerce_data(message: &Value) -> Option<Vec<u8>> {
    let data = message.get("data")?;
    match data {
        Value::Binary(bytes) => Some(bytes.clone()),
        Value::String(s) => Some(s.as_bytes().to_vec()),
        _ => None,
    }
}

fn message_has_data(message: &Value) -> bool {
    !matches!(message.get("data"), None | Some(Value::Null))
}

fn ipp_message(url: &str, opt: Option<&Value>, action: &str, message: &Value) -> hiprint_proto::ipp::Result<Value> {
    hiprint_proto::ipp::printer_execute_message(url, opt, Some(action), message)
}

fn ipp_serialize(msg: &Value) -> hiprint_proto::ipp::Result<Vec<u8>> {
    hiprint_proto::ipp::serialize(msg)
}

fn ipp_parse(bytes: &[u8]) -> hiprint_proto::ipp::Result<Value> {
    hiprint_proto::ipp::parse(bytes)
}

fn print_connected_payload(url: &str, opt: Option<&Value>) -> Value {
    hiprint_proto::ipp::printer_connected_payload(url, opt)
}

pub fn obj(pairs: Vec<(&str, Value)>) -> Value {
    Value::Object(
        pairs
            .into_iter()
            .map(|(k, v)| (k.to_string(), v))
            .collect::<BTreeMap<_, _>>(),
    )
}

fn opt_string(value: Option<String>) -> Value {
    value.map(Value::String).unwrap_or(Value::Null)
}

fn printers_to_value(printers: Vec<PrinterInfo>) -> Value {
    Value::Array(
        printers
            .into_iter()
            .map(|p| Value::from(serde_json::to_value(p).unwrap_or(serde_json::Value::Null)))
            .collect(),
    )
}

fn paper_info_to_value(info: &PaperSizeInfo) -> Value {
    Value::from(serde_json::to_value(info).unwrap_or(serde_json::Value::Null))
}

fn set_field(payload: &mut Value, key: &str, value: Value) {
    if let Value::Object(map) = payload {
        map.insert(key.to_string(), value);
    }
}

fn remove_field(payload: &mut Value, key: &str) {
    if let Value::Object(map) = payload {
        map.remove(key);
    }
}

/// Accept either a printer name or a printer object, since transit callers may
/// send either.
fn printer_name(value: Option<&Value>) -> Option<String> {
    match value? {
        Value::String(s) if !s.is_empty() => Some(s.clone()),
        Value::Object(_) => value
            .and_then(|v| v.get("name"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::{HostInfo, NetworkAddresses};
    use std::sync::atomic::AtomicU32;

    fn host_info() -> HostInfo {
        HostInfo {
            hostname: "host".into(),
            machine_id: "machine-1".into(),
            version: "1.1.0".into(),
            platform: "win32".into(),
            arch: "x64".into(),
        }
    }

    /// Records what the platform was asked to do, and can be told to fail.
    struct FakePlatform {
        printers: Mutex<Vec<PrinterInfo>>,
        paper: Mutex<Option<Vec<PaperSizeInfo>>>,
        status_msg: Mutex<String>,
        fail_with: Mutex<Option<String>>,
        print_calls: AtomicU32,
        jpeg_calls: AtomicU32,
        pdf_calls: AtomicU32,
        render_print_calls: AtomicU32,
        last_job: Mutex<Option<PrintJob>>,
        /// What ipp_http_post answers; None keeps the trait default error.
        ipp_response: Mutex<Option<(u16, Vec<u8>)>>,
        ipp_post_urls: std::sync::Mutex<Vec<String>>,
    }

    impl FakePlatform {
        fn new() -> Self {
            FakePlatform {
                printers: Mutex::new(vec![
                    PrinterInfo {
                        name: "XP-58".into(),
                        display_name: "XP-58".into(),
                        description: "热敏".into(),
                        is_default: true,
                        status: 0,
                        options: BTreeMap::new(),
                        port: String::new(),
                    },
                    PrinterInfo {
                        name: "Laser".into(),
                        display_name: "Laser".into(),
                        description: String::new(),
                        is_default: false,
                        status: 0,
                        options: BTreeMap::new(),
                        port: String::new(),
                    },
                ]),
                paper: Mutex::new(None),
                status_msg: Mutex::new("准备就绪（Ready）".into()),
                fail_with: Mutex::new(None),
                print_calls: AtomicU32::new(0),
                jpeg_calls: AtomicU32::new(0),
                pdf_calls: AtomicU32::new(0),
                render_print_calls: AtomicU32::new(0),
                last_job: Mutex::new(None),
                ipp_response: Mutex::new(None),
                ipp_post_urls: std::sync::Mutex::new(Vec::new()),
            }
        }

        fn ipp_ok_response() -> Vec<u8> {
            hiprint_proto::ipp::serialize(&obj(vec![
                ("version", Value::String("2.0".into())),
                ("statusCode", Value::String("successful-ok".into())),
                ("id", Value::Number(1.into())),
                (
                    "operation-attributes-tag",
                    obj(vec![
                        ("attributes-charset", Value::String("utf-8".into())),
                        ("printer-uri", Value::String("ipp://p/".into())),
                    ]),
                ),
                (
                    "printer-attributes-tag",
                    obj(vec![("printer-name", Value::String("XP-58".into()))]),
                ),
            ]))
            .unwrap()
        }
    }

    #[async_trait::async_trait]
    impl Platform for FakePlatform {
        async fn host_info(&self) -> HostInfo {
            host_info()
        }
        async fn network_addresses(&self) -> NetworkAddresses {
            NetworkAddresses {
                ip: Some("192.168.1.10".into()),
                ipv6: Some("fe80::1".into()),
                mac: Some("00:11:22:33:44:55".into()),
            }
        }
        async fn printers(&self) -> Vec<PrinterInfo> {
            self.printers.lock().await.clone()
        }
        async fn paper_size_info(&self, printer: Option<&str>) -> Option<Vec<PaperSizeInfo>> {
            let all = self.paper.lock().await.clone()?;
            Some(match printer {
                Some(name) => all.into_iter().filter(|p| p.printer_name == name).collect(),
                None => all,
            })
        }
        async fn printer_status_message(&self, _printer: &str) -> String {
            self.status_msg.lock().await.clone()
        }
        async fn print(&self, job: &PrintJob) -> Result<PrintOutcome, PlatformError> {
            self.print_calls.fetch_add(1, Ordering::SeqCst);
            *self.last_job.lock().await = Some(job.clone());
            if let Some(msg) = self.fail_with.lock().await.clone() {
                return Err(PlatformError::new(msg));
            }
            Ok(PrintOutcome {
                device_name: job.device_name.clone(),
                page_num: job.page_num.or(Some(1)),
            })
        }
        async fn render_jpeg(&self, _r: &RenderRequest) -> Result<Vec<u8>, PlatformError> {
            self.jpeg_calls.fetch_add(1, Ordering::SeqCst);
            if let Some(msg) = self.fail_with.lock().await.clone() {
                return Err(PlatformError::new(msg));
            }
            Ok(vec![0xff, 0xd8, 0xff])
        }
        async fn render_pdf(&self, _r: &RenderRequest) -> Result<Vec<u8>, PlatformError> {
            self.pdf_calls.fetch_add(1, Ordering::SeqCst);
            if let Some(msg) = self.fail_with.lock().await.clone() {
                return Err(PlatformError::new(msg));
            }
            Ok(b"%PDF-1.7".to_vec())
        }
        async fn render_print(&self, _r: &RenderRequest) -> Result<(), PlatformError> {
            self.render_print_calls.fetch_add(1, Ordering::SeqCst);
            if let Some(msg) = self.fail_with.lock().await.clone() {
                return Err(PlatformError::new(msg));
            }
            Ok(())
        }
        async fn ipp_http_post(&self, url: &str, _body: &[u8]) -> Result<(u16, Vec<u8>), PlatformError> {
            self.ipp_post_urls.lock().unwrap().push(url.to_string());
            match self.ipp_response.lock().await.clone() {
                Some(answer) => Ok(answer),
                None => Err(PlatformError::new("IPP over HTTP 尚未实现")),
            }
        }
    }

    #[derive(Default)]
    struct RecordingUi {
        // A plain mutex: `UiSink` methods are synchronous.
        connections: std::sync::Mutex<Vec<usize>>,
        busy: std::sync::Mutex<Vec<bool>>,
        notifications: std::sync::Mutex<Vec<(String, String)>>,
    }

    impl UiSink for RecordingUi {
        fn server_connection(&self, count: usize) {
            self.connections.lock().unwrap().push(count);
        }
        fn client_connection(&self, _connected: bool) {}
        fn print_task(&self, busy: bool) {
            self.busy.lock().unwrap().push(busy);
        }
        fn notify(&self, title: &str, body: &str) {
            self.notifications
                .lock()
                .unwrap()
                .push((title.to_string(), body.to_string()));
        }
    }

    struct Harness {
        dispatcher: Arc<Dispatcher<FakePlatform, RecordingUi>>,
        platform: Arc<FakePlatform>,
        ui: Arc<RecordingUi>,
        store: Arc<PrintLogStore>,
        ctx: SessionCtx,
        _dir: std::path::PathBuf,
    }

    async fn harness() -> Harness {
        let dir = std::env::temp_dir().join(format!("hiprint-events-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Arc::new(PrintLogStore::open(&dir.join("database.sqlite")).unwrap());
        let platform = Arc::new(FakePlatform::new());
        let ui = Arc::new(RecordingUi::default());
        let config = Arc::new(RwLock::new(Config::default()));
        let dispatcher = Arc::new(Dispatcher::new(
            config,
            store.clone(),
            platform.clone(),
            ui.clone(),
            Side::Local,
            Duration::from_secs(5),
        ));
        let ctx = SessionCtx {
            sid: "sock-1".into(),
            version: hiprint_proto::engineio::Version::V4,
            outbox: crate::net::Outbox::new(),
            query: HashMap::new(),
            remote: None,
            connected: Arc::new(AtomicBool::new(true)),
        };
        Harness {
            dispatcher,
            platform,
            ui,
            store,
            ctx,
            _dir: dir,
        }
    }

    /// Decode the queued frames into events, reassembling binary attachments
    /// from the frames that follow a `BINARY_EVENT` header.
    fn emitted(ctx: &(dyn Emitter + Send + Sync)) -> Vec<(String, Vec<Value>)> {
        let frames = ctx.outbox().drain();
        let mut out = Vec::new();
        let mut i = 0usize;
        while i < frames.len() {
            let hiprint_proto::engineio::Payload::Text(text) = &frames[i] else {
                i += 1;
                continue;
            };
            // Strip the engine.io message prefix.
            let body = text.strip_prefix('4').unwrap_or(text.as_str());
            let Ok(decoded) = hiprint_proto::socketio::decode(body) else {
                i += 1;
                continue;
            };
            let mut attachments = Vec::new();
            for _ in 0..decoded.attachment_count {
                i += 1;
                if let Some(hiprint_proto::engineio::Payload::Binary(b)) = frames.get(i) {
                    attachments.push(b.clone());
                }
            }
            i += 1;
            if let Ok(hiprint_proto::socketio::Packet::Event { name, args, .. }) =
                decoded.resolve(attachments)
            {
                out.push((name, args));
            }
        }
        out
    }

    fn names(events: &[(String, Vec<Value>)]) -> Vec<&str> {
        events.iter().map(|(n, _)| n.as_str()).collect()
    }

    #[tokio::test]
    async fn client_info_has_the_ten_contract_fields() {
        let h = harness().await;
        let info = h.dispatcher.client_info().await;
        for key in [
            "hostname",
            "version",
            "platform",
            "arch",
            "mac",
            "ip",
            "ipv6",
            "clientUrl",
            "machineId",
            "nickName",
        ] {
            assert!(info.get(key).is_some(), "missing {key}");
        }
        assert_eq!(info.get("platform").and_then(Value::as_str), Some("win32"));
        assert_eq!(info.get("arch").and_then(Value::as_str), Some("x64"));
        assert_eq!(
            info.get("clientUrl").and_then(Value::as_str),
            Some("http://192.168.1.10:17521")
        );
    }

    #[tokio::test]
    async fn address_event_shapes() {
        let h = harness().await;

        h.dispatcher.handle_address(&h.ctx, Some("ip")).await;
        let ev = emitted(&h.ctx);
        assert_eq!(ev[0].0, "address");
        assert_eq!(ev[0].1.len(), 2, "ip uses two arguments");
        assert_eq!(ev[0].1[0], Value::String("ip".into()));
        assert_eq!(ev[0].1[1], Value::String("192.168.1.10".into()));

        h.dispatcher.handle_address(&h.ctx, Some("dns")).await;
        let ev = emitted(&h.ctx);
        assert_eq!(ev[0].1.len(), 3, "retired types use three arguments");
        assert_eq!(ev[0].1[1], Value::Null);
        assert_eq!(ev[0].1[2], Value::String("This type is removed.".into()));

        h.dispatcher.handle_address(&h.ctx, Some("mac")).await;
        let ev = emitted(&h.ctx);
        assert_eq!(ev[0].1[0], Value::String("mac".into()));
        assert_eq!(ev[0].1[1], Value::String("00:11:22:33:44:55".into()));

        // Unrecognised and absent types both collapse to `all`.
        for arg in [Some("nonsense"), None] {
            h.dispatcher.handle_address(&h.ctx, arg).await;
            let ev = emitted(&h.ctx);
            assert_eq!(ev[0].1[0], Value::String("all".into()));
            assert!(ev[0].1[1].get("ip").is_some());
            assert!(ev[0].1[1].get("mac").is_some());
        }
    }

    #[tokio::test]
    async fn paper_size_info_stays_silent_without_an_answer() {
        let h = harness().await;
        // No paper info configured: nothing must be emitted at all.
        h.dispatcher
            .handle_get_paper_size_info(&h.ctx, Some(&Value::String("XP-58".into())))
            .await;
        assert!(emitted(&h.ctx).is_empty());

        // Unknown printer also stays silent.
        *h.platform.paper.lock().await = Some(vec![PaperSizeInfo {
            printer_name: "Other".into(),
            task_number: 0,
            status: 0,
            status_msg: "准备就绪（Ready）".into(),
            paper_sizes: vec![],
        }]);
        h.dispatcher
            .handle_get_paper_size_info(&h.ctx, Some(&Value::String("XP-58".into())))
            .await;
        assert!(emitted(&h.ctx).is_empty());

        // Known printer responds, and accepts the `{printer}` object form.
        h.dispatcher
            .handle_get_paper_size_info(
                &h.ctx,
                Some(&obj(vec![("printer", Value::String("Other".into()))])),
            )
            .await;
        let ev = emitted(&h.ctx);
        assert_eq!(ev[0].0, "paperSizeInfo");
        assert_eq!(ev[0].1[0].get("PrinterName").and_then(Value::as_str), Some("Other"));

        // No argument returns the whole array.
        h.dispatcher.handle_get_paper_size_info(&h.ctx, None).await;
        let ev = emitted(&h.ctx);
        assert!(matches!(ev[0].1[0], Value::Array(_)));
    }

    #[tokio::test]
    async fn news_emits_successs_then_success_and_logs() {
        let h = harness().await;
        let payload = obj(vec![
            ("templateId", Value::String("tpl-1".into())),
            ("replyId", Value::String("reply-9".into())),
            ("html", Value::String("<div>中文</div>".into())),
            ("printer", Value::String("XP-58".into())),
            ("pageNum", Value::from(2u32)),
        ]);
        h.dispatcher
            .handle_news(&h.ctx, payload, ClientType::Local)
            .await;

        let ev = emitted(&h.ctx);
        assert_eq!(names(&ev), vec!["successs", "success"]);
        for (_, args) in &ev {
            assert_eq!(args[0].get("msg").and_then(Value::as_str), Some("打印成功"));
            assert_eq!(args[0].get("templateId").and_then(Value::as_str), Some("tpl-1"));
            assert_eq!(args[0].get("replyId").and_then(Value::as_str), Some("reply-9"));
        }

        let rows = h.store.query_status(&[]).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].status.as_deref(), Some("success"));
        assert_eq!(rows[0].printer.as_deref(), Some("XP-58"));
        assert_eq!(rows[0].template_id.as_deref(), Some("tpl-1"));
        assert_eq!(rows[0].page_num, Some(2));
        assert_eq!(rows[0].socket_id.as_deref(), Some("sock-1"));
        assert_eq!(rows[0].client_type.as_deref(), Some("local"));
        // The injected identifiers must be in the stored payload.
        let stored: serde_json::Value =
            serde_json::from_str(h.store.get_for_reprint(rows[0].id).unwrap().unwrap().data.as_ref().unwrap())
                .unwrap();
        assert_eq!(stored["socketId"], "sock-1");
        assert_eq!(stored["clientType"], "local");
        assert!(stored["taskId"].is_string());
    }

    #[tokio::test]
    async fn news_failure_emits_error_and_logs_failed() {
        let h = harness().await;
        *h.platform.fail_with.lock().await = Some("打印机离线".into());
        let payload = obj(vec![
            ("templateId", Value::String("tpl-1".into())),
            ("html", Value::String("<div/>".into())),
        ]);
        h.dispatcher
            .handle_news(&h.ctx, payload, ClientType::Local)
            .await;

        let ev = emitted(&h.ctx);
        assert_eq!(names(&ev), vec!["error"]);
        assert_eq!(
            ev[0].1[0].get("msg").and_then(Value::as_str),
            Some("打印失败: 打印机离线")
        );

        let rows = h.store.query_status(&[]).unwrap();
        assert_eq!(rows[0].status.as_deref(), Some("failed"));
        assert_eq!(rows[0].error_message.as_deref(), Some("打印机离线"));
    }

    #[tokio::test]
    async fn abnormal_printer_blocks_the_job_and_writes_no_log() {
        let h = harness().await;
        h.platform.printers.lock().await[0].status = 2; // error
        let payload = obj(vec![
            ("printer", Value::String("XP-58".into())),
            ("html", Value::String("<div/>".into())),
        ]);
        h.dispatcher
            .handle_news(&h.ctx, payload, ClientType::Local)
            .await;

        let ev = emitted(&h.ctx);
        assert_eq!(names(&ev), vec!["error"]);
        assert_eq!(
            ev[0].1[0].get("msg").and_then(Value::as_str),
            Some("XP-58打印机异常")
        );
        assert_eq!(h.platform.print_calls.load(Ordering::SeqCst), 0);
        assert!(h.store.query_status(&[]).unwrap().is_empty());
    }

    #[tokio::test]
    async fn busy_and_printing_statuses_are_allowed_through() {
        let h = harness().await;
        for status in [512u32, 1024] {
            h.platform.printers.lock().await[0].status = status;
            let payload = obj(vec![("html", Value::String("<div/>".into()))]);
            h.dispatcher
                .handle_news(&h.ctx, payload, ClientType::Local)
                .await;
            let ev = emitted(&h.ctx);
            assert_eq!(names(&ev), vec!["successs", "success"], "status {status}");
        }
        assert_eq!(h.platform.print_calls.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn default_printer_is_used_when_none_is_requested() {
        let h = harness().await;
        h.dispatcher
            .handle_news(&h.ctx, obj(vec![("html", Value::String("x".into()))]), ClientType::Local)
            .await;
        let job = h.platform.last_job.lock().await.clone().unwrap();
        assert_eq!(job.device_name, "XP-58", "the isDefault printer");
    }

    #[tokio::test]
    async fn configured_default_printer_wins_over_the_system_default() {
        let h = harness().await;
        h.dispatcher.config.write().await.default_printer = "Laser".into();
        h.dispatcher
            .handle_news(&h.ctx, obj(vec![("html", Value::String("x".into()))]), ClientType::Local)
            .await;
        let job = h.platform.last_job.lock().await.clone().unwrap();
        assert_eq!(job.device_name, "Laser");
    }

    #[tokio::test]
    async fn blob_pdf_without_bytes_is_rejected_before_printing() {
        let h = harness().await;
        let payload = obj(vec![("type", Value::String("blob_pdf".into()))]);
        h.dispatcher
            .handle_news(&h.ctx, payload, ClientType::Local)
            .await;

        let ev = emitted(&h.ctx);
        assert_eq!(names(&ev), vec!["error"]);
        assert_eq!(
            ev[0].1[0].get("msg").and_then(Value::as_str),
            Some("blob_pdf类型打印缺少pdf_blob参数")
        );
        assert_eq!(h.platform.print_calls.load(Ordering::SeqCst), 0);
        let rows = h.store.query_status(&[]).unwrap();
        assert_eq!(rows[0].status.as_deref(), Some("failed"));
    }

    #[tokio::test]
    async fn blob_pdf_bytes_never_reach_the_log() {
        let h = harness().await;
        let payload = obj(vec![
            ("type", Value::String("blob_pdf".into())),
            ("pdf_blob", Value::Binary(vec![1, 2, 3, 4])),
            ("templateId", Value::String("t".into())),
        ]);
        h.dispatcher
            .handle_news(&h.ctx, payload, ClientType::Local)
            .await;
        assert_eq!(h.platform.print_calls.load(Ordering::SeqCst), 1);

        let rows = h.store.query_status(&[]).unwrap();
        let data = h.store.get_for_reprint(rows[0].id).unwrap().unwrap().data.unwrap();
        assert!(!data.contains("pdf_blob"), "blob must be stripped: {data}");
        assert!(!data.contains("Buffer"));
    }

    #[tokio::test]
    async fn job_kind_and_params_come_from_the_payload() {
        let h = harness().await;
        let payload = obj(vec![
            ("type", Value::String("URL_PDF".into())),
            ("pdf_path", Value::String("https://example.com/a.pdf".into())),
            ("copies", Value::from(3u32)),
            ("landscape", Value::Bool(true)),
            ("dpi", Value::from(203u32)),
            ("silent", Value::Bool(false)),
        ]);
        h.dispatcher
            .handle_news(&h.ctx, payload, ClientType::Local)
            .await;
        let job = h.platform.last_job.lock().await.clone().unwrap();
        assert_eq!(job.kind, JobKind::UrlPdf);
        assert_eq!(job.pdf_path.as_deref(), Some("https://example.com/a.pdf"));
        assert_eq!(job.params.copies, 3);
        assert!(job.params.landscape);
        assert_eq!(job.params.dpi, 203);
        assert!(!job.params.silent);
    }

    #[tokio::test]
    async fn transit_printer_object_is_accepted() {
        let h = harness().await;
        let payload = obj(vec![
            ("printer", obj(vec![("name", Value::String("Laser".into()))])),
            ("html", Value::String("x".into())),
        ]);
        h.dispatcher
            .handle_news(&h.ctx, payload, ClientType::Transit)
            .await;
        let job = h.platform.last_job.lock().await.clone().unwrap();
        assert_eq!(job.device_name, "Laser");
        assert_eq!(job.client_type, ClientType::Transit);
    }

    #[tokio::test]
    async fn fragments_assemble_in_index_order() {
        let h = harness().await;
        for (index, part) in [(2u32, "C"), (0, "A"), (1, "B")] {
            let payload = obj(vec![
                ("id", Value::String("frag-1".into())),
                ("total", Value::from(3u32)),
                ("index", Value::from(index)),
                ("htmlFragment", Value::String(part.into())),
            ]);
            h.dispatcher
                .handle_print_by_fragments(&h.ctx, payload, ClientType::Local)
                .await;
        }
        let ev = emitted(&h.ctx);
        assert_eq!(names(&ev), vec!["successs", "success"]);
        let job = h.platform.last_job.lock().await.clone().unwrap();
        assert_eq!(job.html.as_deref(), Some("ABC"));
    }

    #[tokio::test]
    async fn fragments_leave_a_gap_as_an_empty_string() {
        let h = harness().await;
        // Only indices 0 and 2 arrive, but two packets were received and total
        // is 2, so the task completes with a hole.
        for (index, part) in [(0u32, "A"), (2, "C")] {
            let payload = obj(vec![
                ("id", Value::String("frag-2".into())),
                ("total", Value::from(2u32)),
                ("index", Value::from(index)),
                ("htmlFragment", Value::String(part.into())),
            ]);
            h.dispatcher
                .handle_print_by_fragments(&h.ctx, payload, ClientType::Local)
                .await;
        }
        let job = h.platform.last_job.lock().await.clone().unwrap();
        assert_eq!(job.html.as_deref(), Some("AC"));
    }

    #[tokio::test]
    async fn fragments_complete_early_when_an_index_is_retransmitted() {
        // Preserved quirk: `count` tracks packets, not distinct indices. Two
        // packets for index 0 with total 2 therefore finish the task even
        // though index 1 never arrived, and the hole becomes an empty string.
        let h = harness().await;
        for _ in 0..2 {
            let payload = obj(vec![
                ("id", Value::String("frag-3".into())),
                ("total", Value::from(2u32)),
                ("index", Value::from(0u32)),
                ("htmlFragment", Value::String("A".into())),
            ]);
            h.dispatcher
                .handle_print_by_fragments(&h.ctx, payload, ClientType::Local)
                .await;
        }
        let ev = emitted(&h.ctx);
        assert_eq!(names(&ev), vec!["successs", "success"]);
        let job = h.platform.last_job.lock().await.clone().unwrap();
        assert_eq!(job.html.as_deref(), Some("A"));
    }

    #[tokio::test]
    async fn fragments_never_complete_while_a_piece_is_missing() {
        // The other half of the same quirk: with total 3 and only two distinct
        // packets the task simply waits until the ten-minute sweep drops it.
        let h = harness().await;
        for index in [0u32, 1] {
            let payload = obj(vec![
                ("id", Value::String("frag-5".into())),
                ("total", Value::from(3u32)),
                ("index", Value::from(index)),
                ("htmlFragment", Value::String("A".into())),
            ]);
            h.dispatcher
                .handle_print_by_fragments(&h.ctx, payload, ClientType::Local)
                .await;
        }
        assert!(emitted(&h.ctx).is_empty());
        assert_eq!(h.platform.print_calls.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn fragments_ignore_a_later_total() {
        let h = harness().await;
        let first = obj(vec![
            ("id", Value::String("frag-4".into())),
            ("total", Value::from(2u32)),
            ("index", Value::from(0u32)),
            ("htmlFragment", Value::String("A".into())),
        ]);
        h.dispatcher
            .handle_print_by_fragments(&h.ctx, first, ClientType::Local)
            .await;
        // A second packet claiming a different total must not change the task.
        let second = obj(vec![
            ("id", Value::String("frag-4".into())),
            ("total", Value::from(5u32)),
            ("index", Value::from(1u32)),
            ("htmlFragment", Value::String("B".into())),
        ]);
        h.dispatcher
            .handle_print_by_fragments(&h.ctx, second, ClientType::Local)
            .await;
        let ev = emitted(&h.ctx);
        assert_eq!(names(&ev), vec!["successs", "success"]);
        let job = h.platform.last_job.lock().await.clone().unwrap();
        assert_eq!(job.html.as_deref(), Some("AB"));
    }

    #[tokio::test]
    async fn render_jpeg_success_carries_the_buffer() {
        let h = harness().await;
        let payload = obj(vec![
            ("templateId", Value::String("tpl".into())),
            ("replyId", Value::String("r".into())),
        ]);
        h.dispatcher
            .handle_render(&h.ctx, RenderKind::Jpeg, payload, ClientType::Local)
            .await;
        let frames = h.ctx.outbox.drain();
        // Header plus one binary attachment.
        assert_eq!(frames.len(), 2);
        let text = match &frames[0] {
            hiprint_proto::engineio::Payload::Text(t) => t.clone(),
            _ => panic!("expected a text header"),
        };
        assert!(text.contains("render-jpeg-success"), "{text}");
        assert!(text.contains("获取 jpeg 成功"), "{text}");
        assert!(text.contains("_placeholder"), "{text}");
        assert_eq!(
            frames[1],
            hiprint_proto::engineio::Payload::Binary(vec![0xff, 0xd8, 0xff])
        );
    }

    #[tokio::test]
    async fn render_pdf_success_has_no_msg_field() {
        let h = harness().await;
        h.dispatcher
            .handle_render(
                &h.ctx,
                RenderKind::Pdf,
                obj(vec![("templateId", Value::String("tpl".into()))]),
                ClientType::Local,
            )
            .await;
        let ev = emitted(&h.ctx);
        // The binary frame is filtered out by `emitted`, so only the header
        // remains; its args must not contain `msg`.
        assert_eq!(ev[0].0, "render-pdf-success");
        assert!(
            ev[0].1[0].get("msg").is_none(),
            "render-pdf-success must not carry msg"
        );
        assert_eq!(
            ev[0].1[0].get("templateId").and_then(Value::as_str),
            Some("tpl")
        );
    }

    #[tokio::test]
    async fn render_failures_use_the_legacy_wording() {
        let h = harness().await;
        *h.platform.fail_with.lock().await = Some("boom".into());

        h.dispatcher
            .handle_render(&h.ctx, RenderKind::Jpeg, obj(vec![]), ClientType::Local)
            .await;
        let ev = emitted(&h.ctx);
        assert_eq!(names(&ev), vec!["render-jpeg-error"]);
        assert_eq!(
            ev[0].1[0].get("msg").and_then(Value::as_str),
            Some("获取 png 失败"),
            "the jpeg error has always said png"
        );

        h.dispatcher
            .handle_render(&h.ctx, RenderKind::Pdf, obj(vec![]), ClientType::Local)
            .await;
        let ev = emitted(&h.ctx);
        assert_eq!(names(&ev), vec!["render-pdf-error"]);
        assert_eq!(
            ev[0].1[0].get("msg").and_then(Value::as_str),
            Some("获取 pdf 失败")
        );

        h.dispatcher
            .handle_render(&h.ctx, RenderKind::Print, obj(vec![]), ClientType::Local)
            .await;
        let ev = emitted(&h.ctx);
        assert_eq!(names(&ev), vec!["render-print-error"]);
        assert_eq!(ev[0].1[0].get("msg").and_then(Value::as_str), Some("boom"));
    }

    #[tokio::test]
    async fn render_print_logs_like_a_print() {
        let h = harness().await;
        h.dispatcher
            .handle_render(
                &h.ctx,
                RenderKind::Print,
                obj(vec![("templateId", Value::String("tpl".into()))]),
                ClientType::Local,
            )
            .await;
        let rows = h.store.query_status(&[]).unwrap();
        assert_eq!(rows.len(), 1, "render-print writes a log row");
        assert_eq!(rows[0].status.as_deref(), Some("success"));
    }

    #[tokio::test]
    async fn render_jpeg_and_pdf_do_not_log() {
        let h = harness().await;
        h.dispatcher
            .handle_render(&h.ctx, RenderKind::Jpeg, obj(vec![]), ClientType::Local)
            .await;
        h.dispatcher
            .handle_render(&h.ctx, RenderKind::Pdf, obj(vec![]), ClientType::Local)
            .await;
        assert!(h.store.query_status(&[]).unwrap().is_empty());
    }

    #[tokio::test]
    async fn render_template_id_falls_back_to_the_template_json() {
        let h = harness().await;
        let payload = obj(vec![(
            "template",
            obj(vec![("id", Value::String("from-template".into()))]),
        )]);
        h.dispatcher
            .handle_render(&h.ctx, RenderKind::Pdf, payload, ClientType::Local)
            .await;
        let ev = emitted(&h.ctx);
        assert_eq!(
            ev[0].1[0].get("templateId").and_then(Value::as_str),
            Some("from-template")
        );
    }

    #[tokio::test]
    async fn get_print_status_emits_rows_and_respects_the_limit() {
        let h = harness().await;
        h.store
            .insert(&NewLogEntry {
                template_id: Some("a".into()),
                status: Some("success".into()),
                ..NewLogEntry::default()
            })
            .unwrap();
        h.dispatcher
            .handle_get_print_status(&h.ctx, obj(vec![]))
            .await;
        let ev = emitted(&h.ctx);
        assert_eq!(names(&ev), vec!["printStatus"]);
        assert!(matches!(ev[0].1[0], Value::Array(_)));

        let too_many: Vec<Value> = (0..1000).map(|i| Value::String(format!("t{i}"))).collect();
        h.dispatcher
            .handle_get_print_status(&h.ctx, obj(vec![("templateIds", Value::Array(too_many))]))
            .await;
        let ev = emitted(&h.ctx);
        assert_eq!(names(&ev), vec!["printStatusError"]);
        assert!(ev[0].1[0]
            .get("msg")
            .and_then(Value::as_str)
            .unwrap()
            .contains("999"));
    }

    #[tokio::test]
    async fn ipp_callback_shapes_differ_by_side() {
        let h = harness().await;
        // The fake platform reports IPP as unimplemented.
        h.dispatcher
            .handle_ipp_print(&h.ctx, obj(vec![("url", Value::String("ipp://p".into()))]))
            .await;
        let ev = emitted(&h.ctx);
        assert_eq!(
            names(&ev),
            vec!["ippPrinterConnected", "ippPrinterCallback"]
        );
        assert_eq!(ev[1].1.len(), 1, "the error branch omits the result");
        assert_eq!(ev[1].1[0].get("type").and_then(Value::as_str), Some("Error"));

        h.dispatcher
            .handle_ipp_request(&h.ctx, obj(vec![("url", Value::String("ipp://p".into()))]))
            .await;
        let ev = emitted(&h.ctx);
        assert_eq!(names(&ev), vec!["ippRequestCallback"]);
        assert_eq!(ev[0].1.len(), 1);
    }

    #[tokio::test]
    async fn reprint_clears_identifiers_and_bypasses_the_queue() {
        let h = harness().await;
        let payload = obj(vec![
            ("templateId", Value::String("tpl".into())),
            ("replyId", Value::String("reply-1".into())),
            ("html", Value::String("<div>重打</div>".into())),
            ("printer", Value::String("XP-58".into())),
        ]);
        h.dispatcher
            .handle_news(&h.ctx, payload, ClientType::Local)
            .await;
        let id = h.store.query_status(&[]).unwrap()[0].id;
        h.ctx.outbox.drain();

        h.dispatcher.reprint(&h.ctx, id).await.unwrap();

        // Reprints emit nothing: there is no socket to answer.
        assert!(emitted(&h.ctx).is_empty());
        let job = h.platform.last_job.lock().await.clone().unwrap();
        assert_eq!(job.reply_id, None, "replyId must be cleared");
        assert_eq!(job.client_type, ClientType::Local);
        assert_eq!(job.html.as_deref(), Some("<div>重打</div>"));
        // A second row is written for the reprint.
        assert_eq!(h.store.query_status(&[]).unwrap().len(), 2);
    }

    #[tokio::test]
    async fn reprint_rejects_a_blob_pdf_row() {
        let h = harness().await;
        // A blob_pdf row has no bytes stored, so the rebuild fails the same way
        // the original would have. Reprints emit nothing, so the only trace is
        // the failed log row.
        let id = h
            .store
            .insert(&NewLogEntry {
                template_id: Some("t".into()),
                data: Some(r#"{"type":"blob_pdf"}"#.into()),
                status: Some("success".into()),
                ..NewLogEntry::default()
            })
            .unwrap();
        h.dispatcher.reprint(&h.ctx, id).await.unwrap();
        assert!(emitted(&h.ctx).is_empty(), "reprints must not emit");
        assert_eq!(h.platform.print_calls.load(Ordering::SeqCst), 0);
        let rows = h.store.query_status(&[]).unwrap();
        assert_eq!(rows.len(), 2, "the original plus the failed reprint");
        // Newest first, so the reprint leads.
        assert_eq!(rows[0].status.as_deref(), Some("failed"));
        assert_eq!(
            rows[0].error_message.as_deref(),
            Some("blob_pdf类型打印缺少pdf_blob参数")
        );
    }

    #[tokio::test]
    async fn reprint_of_a_missing_row_is_an_error() {
        let h = harness().await;
        assert!(h.dispatcher.reprint(&h.ctx, 4242).await.is_err());
    }

    #[tokio::test]
    async fn non_object_payloads_are_ignored() {
        let h = harness().await;
        h.dispatcher
            .handle_news(&h.ctx, Value::String("oops".into()), ClientType::Local)
            .await;
        assert!(emitted(&h.ctx).is_empty());
        assert_eq!(h.platform.print_calls.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn ui_is_told_when_the_queue_is_busy() {
        let h = harness().await;
        h.dispatcher
            .handle_news(&h.ctx, obj(vec![("html", Value::String("x".into()))]), ClientType::Local)
            .await;
        let busy = h.ui.busy.lock().unwrap().clone();
        assert!(!busy.is_empty(), "print_task must be reported");
        assert!(!*busy.last().unwrap(), "ends idle");
    }

    // --------------------------------------------------------------- IPP wiring

    #[tokio::test]
    async fn ipp_print_emits_connected_then_callback_with_parsed_response() {
        let h = harness().await;
        *h.platform.ipp_response.lock().await =
            Some((200, FakePlatform::ipp_ok_response()));

        let payload = obj(vec![
            ("url", Value::String("http://192.168.1.50:631/ipp/print".into())),
            (
                "message",
                obj(vec![(
                    "operation-attributes-tag",
                    obj(vec![("requesting-user-name", Value::String("hiPrint".into()))]),
                )]),
            ),
            ("data", Value::Binary(b"pdf".to_vec())),
        ]);
        h.dispatcher.handle_ipp_print(&h.ctx, payload).await;

        let ev = emitted(&h.ctx);
        assert_eq!(
            names(&ev),
            vec!["ippPrinterConnected", "ippPrinterCallback"]
        );
        // Local side: bare printer payload.
        let connected = &ev[0].1[0];
        assert_eq!(
            connected.get("uri").and_then(Value::as_str),
            Some("ipp://192.168.1.50:631/ipp/print")
        );
        assert_eq!(
            connected.get("version").and_then(Value::as_str),
            Some("2.0")
        );
        // The printer-uri must have been rewritten to the ipp scheme.
        assert_eq!(
            connected
                .get("url")
                .and_then(|u| u.get("protocol"))
                .and_then(Value::as_str),
            Some("http:")
        );
        // Callback: [null, res] with `operation` removed.
        assert_eq!(ev[1].1.len(), 2);
        assert_eq!(ev[1].1[0], Value::Null);
        let res = &ev[1].1[1];
        assert_eq!(
            res.get("statusCode").and_then(Value::as_str),
            Some("successful-ok")
        );
        assert!(res.get("operation").is_none(), "operation must be deleted");
        // The fake response is a fixed payload, not an echo.
        assert_eq!(
            res.get("printer-attributes-tag")
                .and_then(|a| a.get("printer-name"))
                .and_then(Value::as_str),
            Some("XP-58")
        );
        // The POST went to the caller's URL as-is.
        assert_eq!(
            h.platform.ipp_post_urls.lock().unwrap().last().unwrap(),
            "http://192.168.1.50:631/ipp/print"
        );
    }

    #[tokio::test]
    async fn ipp_print_non_200_maps_to_ipp_response_error() {
        let h = harness().await;
        *h.platform.ipp_response.lock().await = Some((404, b"nope".to_vec()));
        let payload = obj(vec![
            ("url", Value::String("http://p/ipp".into())),
            ("message", obj(vec![])),
        ]);
        h.dispatcher.handle_ipp_print(&h.ctx, payload).await;

        // The original emitted the Printer instance before executing, so the
        // connected event precedes even an HTTP-level failure.
        let ev = emitted(&h.ctx);
        assert_eq!(
            names(&ev),
            vec!["ippPrinterConnected", "ippPrinterCallback"]
        );
        assert_eq!(ev[1].1[0].get("type").and_then(Value::as_str), Some("IppResponseError"));
        assert_eq!(
            ev[1].1[0].get("msg").and_then(Value::as_str),
            Some("Received unexpected response status 404 from the printer")
        );
    }

    #[tokio::test]
    async fn ipp_print_codec_errors_report_the_attribute_name() {
        let h = harness().await;
        let payload = obj(vec![
            ("url", Value::String("http://p/ipp".into())),
            (
                "message",
                obj(vec![(
                    "operation-attributes-tag",
                    obj(vec![("media-source", Value::String("tray-1".into()))]),
                )]),
            ),
        ]);
        h.dispatcher.handle_ipp_print(&h.ctx, payload).await;

        let ev = emitted(&h.ctx);
        assert_eq!(names(&ev), vec!["ippPrinterCallback"]);
        assert_eq!(ev[0].1[0].get("type").and_then(Value::as_str), Some("Error"));
        assert_eq!(
            ev[0].1[0].get("msg").and_then(Value::as_str),
            Some("Unknown attribute: media-source")
        );
    }

    #[tokio::test]
    async fn ipp_request_roundtrips_a_raw_message() {
        let h = harness().await;
        *h.platform.ipp_response.lock().await =
            Some((200, FakePlatform::ipp_ok_response()));
        let payload = obj(vec![
            ("url", Value::String("ipp://p:631/ipp".into())),
            (
                "data",
                obj(vec![
                    ("version", Value::String("2.0".into())),
                    ("operation", Value::String("Get-Printer-Attributes".into())),
                    ("id", Value::Number(9.into())),
                    (
                        "operation-attributes-tag",
                        obj(vec![
                            ("attributes-charset", Value::String("utf-8".into())),
                            (
                                "attributes-natural-language",
                                Value::String("en-us".into()),
                            ),
                            ("printer-uri", Value::String("ipp://p:631/ipp".into())),
                        ]),
                    ),
                ]),
            ),
        ]);
        h.dispatcher.handle_ipp_request(&h.ctx, payload).await;

        let ev = emitted(&h.ctx);
        assert_eq!(names(&ev), vec!["ippRequestCallback"]);
        assert_eq!(ev[0].1[0], Value::Null);
        assert_eq!(
            ev[0].1[1].get("statusCode").and_then(Value::as_str),
            Some("successful-ok")
        );
    }

    // ------------------------------------------------------------- transit side

    fn client_ctx() -> crate::net::ClientCtx {
        crate::net::ClientCtx {
            sid: "transit-sock".into(),
            outbox: crate::net::Outbox::new(),
        }
    }

    fn client_emitted(ctx: &crate::net::ClientCtx) -> Vec<(String, Vec<Value>)> {
        emitted(ctx)
    }

    #[tokio::test]
    async fn transit_connect_pushes_state_and_reports_the_connection() {
        let h = harness().await;
        let dispatcher = Arc::new(Dispatcher::new(
            h.dispatcher.config.clone(),
            h.store.clone(),
            h.platform.clone(),
            h.ui.clone(),
            Side::Transit,
            Duration::from_secs(5),
        ));
        let handler = TransitHandler::new(dispatcher, "http://transit.example.com");
        let ctx = client_ctx();

        use crate::net::ClientEvents;
        handler.on_connect(&ctx).await;

        let ev = client_emitted(&ctx);
        assert_eq!(names(&ev), vec!["printerList", "clientInfo"]);
        assert_eq!(h.ui.notifications.lock().unwrap().len(), 1);
        let (title, body) = h.ui.notifications.lock().unwrap()[0].clone();
        assert_eq!(title, "已连接中转服务器");
        assert!(body.contains("http://transit.example.com"), "{body}");

        handler.on_disconnect(&ctx).await;
    }

    #[tokio::test]
    async fn transit_does_not_register_the_local_only_events() {
        let h = harness().await;
        let dispatcher = Arc::new(Dispatcher::new(
            h.dispatcher.config.clone(),
            h.store.clone(),
            h.platform.clone(),
            h.ui.clone(),
            Side::Transit,
            Duration::from_secs(5),
        ));
        let handler = TransitHandler::new(dispatcher, "http://transit.example.com");
        let ctx = client_ctx();

        use crate::net::ClientEvents;
        for (event, payload) in [
            ("address", Value::String("ip".into())),
            ("getPaperSizeInfo", Value::String("XP-58".into())),
            (
                "printByFragments",
                obj(vec![
                    ("id", Value::String("f".into())),
                    ("total", Value::from(1u32)),
                    ("index", Value::from(0u32)),
                    ("htmlFragment", Value::String("x".into())),
                ]),
            ),
        ] {
            handler.on_event(&ctx, event, vec![payload]).await;
            assert!(
                client_emitted(&ctx).is_empty(),
                "{event} must not be handled on the transit side"
            );
        }
        assert_eq!(h.platform.print_calls.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn transit_news_uses_the_transit_client_type() {
        let h = harness().await;
        let dispatcher = Arc::new(Dispatcher::new(
            h.dispatcher.config.clone(),
            h.store.clone(),
            h.platform.clone(),
            h.ui.clone(),
            Side::Transit,
            Duration::from_secs(5),
        ));
        let handler = TransitHandler::new(dispatcher, "http://transit.example.com");
        let ctx = client_ctx();

        use crate::net::ClientEvents;
        handler
            .on_event(
                &ctx,
                "news",
                vec![obj(vec![
                    ("templateId", Value::String("tpl".into())),
                    ("replyId", Value::String("r-1".into())),
                    ("html", Value::String("<div/>".into())),
                ])],
            )
            .await;

        let ev = client_emitted(&ctx);
        assert_eq!(names(&ev), vec!["successs", "success"]);
        for (_, args) in &ev {
            assert_eq!(args[0].get("replyId").and_then(Value::as_str), Some("r-1"));
        }
        let rows = h.store.query_status(&[]).unwrap();
        assert_eq!(rows[0].client_type.as_deref(), Some("transit"));
        assert_eq!(rows[0].socket_id.as_deref(), Some("transit-sock"));
    }

    #[tokio::test]
    async fn transit_ipp_callbacks_carry_reply_id() {
        let h = harness().await;
        let dispatcher = Arc::new(Dispatcher::new(
            h.dispatcher.config.clone(),
            h.store.clone(),
            h.platform.clone(),
            h.ui.clone(),
            Side::Transit,
            Duration::from_secs(5),
        ));
        let handler = TransitHandler::new(dispatcher, "http://transit.example.com");
        let ctx = client_ctx();

        use crate::net::ClientEvents;
        handler
            .on_event(
                &ctx,
                "ippPrint",
                vec![obj(vec![
                    ("url", Value::String("ipp://p".into())),
                    ("replyId", Value::String("r-2".into())),
                ])],
            )
            .await;

        let ev = client_emitted(&ctx);
        assert_eq!(
            names(&ev),
            vec!["ippPrinterConnected", "ippPrinterCallback"]
        );
        // The connected payload wraps the printer with the replyId on transit.
        assert_eq!(
            ev[0].1[0].get("replyId").and_then(Value::as_str),
            Some("r-2")
        );
        // The error branch carries replyId on the transit side but not locally.
        assert_eq!(ev[1].1[0].get("replyId").and_then(Value::as_str), Some("r-2"));
        assert_eq!(ev[1].1[0].get("type").and_then(Value::as_str), Some("Error"));
    }
}
