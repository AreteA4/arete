//! A cap on the request handlers running at once, cancelled requests'
//! included, on the replies not yet written or discarded, and on the bytes
//! of the results those replies carry.
//!
//! rmcp runs each request's handler in a task of its own. A
//! `notifications/cancelled` only cancels the request's token. The Arete
//! server's tool calls watch it and stop at once, unless they have passed
//! their point of no return ([`crate::cancel`]); a handler that does not
//! stop runs on to its end, and its reply is then dropped unsent. The stdio
//! transport forgets a cancelled request at once, as no reply will answer
//! it, so its place among the requests the transport has in flight is free
//! again while its handler may still run. Nothing is written for such a
//! handler either, so a stdout the client does not read holds nothing
//! back. A client that sent requests to a slow tool that does not stop and
//! cancelled each one could so start handlers without end, each with a
//! task and the memory its call holds.
//!
//! A [`Budget`] holds [`MAX_RUNNING_HANDLERS`] places. The stdio transport
//! takes one as it admits a request ([`StdioTransport::with_budget`]) and
//! answers a request it finds none for with a `Server busy` error (code
//! -32000) itself, written before any further input is decoded: refusals
//! so never pile up behind a stalled stdout.
//! The place, an [`Admission`], rides on the request to its handler, and is
//! given back only once the handler has finished, whether or not the
//! request was cancelled, and the transport is done with the request: its
//! reply written, or, for a cancelled request, its reply handed back by
//! rmcp and dropped. [`HandlerBudget`] holds it for the handler, and takes
//! a place itself for a request that arrives without one.
//!
//! The transport keeps a cancelled request's cancellation from rmcp, which
//! would otherwise drop the reply where the transport cannot see it, after
//! the handler gave its place back but while its task still waits to hand
//! the reply over: a burst of such replies would wait with no place held
//! while new requests took the places they freed. It cancels the request
//! through its [`Admission`] instead, which cancels the handler's token as
//! rmcp would have. A handler that finds its request cancelled drops its
//! result before handing it over, so what waits is a small error, never
//! the result of the call.
//!
//! The places bound how many results wait, not how long they are, and a
//! result waits as its handler returned it: the transport encodes a reply
//! only when it is its turn to be written. The results handlers have
//! returned are therefore held to [`MAX_RESULT_BYTES`] between them, each
//! from when its handler returns it until its reply is written or dropped.
//! [`HandlerBudget`] measures a result as its handler returns it, as the
//! JSON it is sent as, counted without being encoded. One longer than a
//! message may be could never be sent: it is dropped there, and its
//! request answered with the `Internal error` (code -32603) the transport
//! would have written in its place. An error longer than a tool result
//! may be ([`MAX_RESPONSE_BYTES`]) is cut short there as well: some errors
//! repeat what the request sent (rmcp answers an unknown method with the
//! method's name), and would otherwise wait as long as the request made
//! them. For any other, the handler takes the
//! result's bytes from the budget before it hands the result over, and
//! waits while there is no room: its request so keeps its place among the
//! requests the transport has in flight, and no other is passed on in its
//! stead. What waits for room is so at most one result for each of those
//! requests, none longer than a message; a handler whose request is
//! cancelled meanwhile drops its result and waits no longer. The bytes
//! ride on the request's [`Admission`], so they are given back with the
//! place, once the reply is written or dropped, and not when a
//! cancellation frees the request's place in flight: a request cancelled
//! after its handler returned its result gives that place to the next
//! request while the result is still on its way to be dropped, and the
//! bytes are what still counts it. (A request that reached its handler
//! without a place has no reply the transport follows: its bytes are
//! given back as its handler ends.) Only the results of handlers are
//! counted: what the server sends of its own accord (notifications, and
//! requests to the client) and the replies no handler returned (the
//! transport's own errors, rmcp's answer to a `ping` before the session
//! starts) are outside this budget.
//!
//! A handler that panics is answered with an `Internal error` (code
//! -32603), so its request is answered and its place given back as for any
//! other reply; rmcp would otherwise drop the request without a reply and
//! the transport would keep its place until the session ends.
//!
//! Handlers are not stopped here on cancellation: whether one may be
//! dropped part way is the server's to decide, as dropping it could cut a
//! tool off between a change and the record of it (a transaction sent but
//! its answer never built, a dev environment change half made). The Arete
//! server drops a cancelled tool call only before such a change is sent
//! ([`crate::cancel`]); one past that point runs to its end under its own
//! deadline. Counting each handler until it ends bounds every handler,
//! whatever it awaits, those that run on included.
//!
//! [`StdioTransport::with_budget`]: crate::stdio_framing::StdioTransport::with_budget

use std::any::Any;
use std::borrow::Cow;
use std::future::Future;
use std::io;
use std::panic::AssertUnwindSafe;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use futures_util::FutureExt;
use rmcp::model::{ErrorCode, ErrorData, ProtocolVersion};
use rmcp::service::{MaybeSendFuture, NotificationContext, RequestContext, ServiceRole};
use rmcp::{RoleServer, Service};
use serde::Serialize;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use crate::registry::MAX_RESPONSE_BYTES;
use crate::stdio_framing::{MAX_MESSAGE_BYTES, REPLY_TOO_LONG};

/// Cap on requests whose handler is running or whose reply is not yet
/// written, cancelled requests' included until their handler stops and
/// their reply is dropped. Far above the stdio transport's cap on requests
/// in flight, which counts only requests not cancelled: what fills this
/// one is cancelled requests whose handler runs on. A cancelled tool call
/// of the Arete server stops at once and gives its place back, unless it
/// has passed its point of no return ([`crate::cancel`]): only those run
/// on, each under its own deadline.
pub const MAX_RUNNING_HANDLERS: usize = 1024;

/// Cap on the results handlers have returned whose reply is not yet written
/// or dropped, in the bytes of their JSON between them: twice the limit on
/// a message. A result may be as long as a message, so with less than that
/// limit the largest one that can be sent would wait for room for good.
/// The same again keeps one such result, while it waits to be written,
/// from holding back the others: it is what the results of all the
/// requests the transport has in flight come to at the 512 KiB a tool's
/// result is held to. It counts JSON, which the text of
/// a result takes about as much memory as.
pub(crate) const MAX_RESULT_BYTES: usize = 2 * MAX_MESSAGE_BYTES;

/// The code of the error answering a request over the cap: the one the
/// stdio transport answers a request over its own budget with.
const SERVER_BUSY: ErrorCode = ErrorCode(-32000);

/// Why a request over the cap is refused, as reported to the client.
pub const OVER_BUDGET: &str = "too many requests are still being handled, cancelled ones included";

/// Why a request whose handler panicked is answered with an error, as
/// reported to the client. What the panic said is logged, not sent.
const HANDLER_PANICKED: &str = "the request's handler panicked";

/// How much of its message an error over [`MAX_RESPONSE_BYTES`] keeps.
const ERROR_MESSAGE_KEPT: usize = 256;

/// The places under [`MAX_RUNNING_HANDLERS`] and the bytes under
/// [`MAX_RESULT_BYTES`], shared by the transport and [`HandlerBudget`].
#[derive(Clone)]
pub struct Budget {
    places: Arc<Semaphore>,
    result_bytes: Arc<Semaphore>,
}

impl Budget {
    pub fn new() -> Self {
        Self {
            places: Arc::new(Semaphore::new(MAX_RUNNING_HANDLERS)),
            result_bytes: Arc::new(Semaphore::new(MAX_RESULT_BYTES)),
        }
    }

    /// A place, if one is free.
    pub fn admit(&self) -> Option<Admission> {
        let permit = Arc::clone(&self.places).try_acquire_owned().ok()?;
        Some(Admission(Arc::new(Place {
            _permit: permit,
            cancel: Mutex::new(Cancel::Open(None)),
            result_bytes: OnceLock::new(),
        })))
    }

    /// Take `bytes` under [`MAX_RESULT_BYTES`] for the result of the request
    /// that holds `admission`, once there is room for them: they are kept
    /// with its place, and given back with it. `bytes` is at most
    /// [`MAX_MESSAGE_BYTES`], so there is room once enough results are
    /// written. Cancel safe: a call dropped while it waits has taken
    /// nothing.
    pub(crate) async fn reserve(&self, admission: &Admission, bytes: u32) {
        let room = Arc::clone(&self.result_bytes).acquire_many_owned(bytes);
        // The bytes are never closed.
        if let Ok(room) = room.await {
            let _ = admission.0.result_bytes.set(room);
        }
    }

    /// How many places are free.
    #[cfg(test)]
    pub(crate) fn free(&self) -> usize {
        self.places.available_permits()
    }

    /// How many bytes under [`MAX_RESULT_BYTES`] are free. None while a
    /// result waits for room: what is free is then kept for the first in
    /// line.
    #[cfg(test)]
    pub(crate) fn free_result_bytes(&self) -> usize {
        self.result_bytes.available_permits()
    }
}

impl Default for Budget {
    fn default() -> Self {
        Self::new()
    }
}

/// A request's place under the [`Budget`], given back once every clone of
/// it is dropped, with the bytes taken for its result; and the way the
/// transport cancels the request's handler when it keeps the cancellation
/// from rmcp; see the module docs.
#[derive(Clone)]
pub struct Admission(Arc<Place>);

struct Place {
    _permit: OwnedSemaphorePermit,
    cancel: Mutex<Cancel>,
    /// The bytes taken for the request's result, once its handler has
    /// returned one; see [`Budget::reserve`].
    result_bytes: OnceLock<OwnedSemaphorePermit>,
}

/// Whether the request is cancelled, and what to run when it is.
enum Cancel {
    Open(Option<Box<dyn FnOnce() + Send>>),
    Cancelled,
}

impl Admission {
    /// Run `hook` once the request is cancelled: now, if it already is.
    pub(crate) fn on_cancel(&self, hook: impl FnOnce() + Send + 'static) {
        let mut cancel = self.0.cancel.lock().unwrap_or_else(PoisonError::into_inner);
        match &mut *cancel {
            Cancel::Open(waiting) => *waiting = Some(Box::new(hook)),
            Cancel::Cancelled => {
                drop(cancel);
                hook();
            }
        }
    }

    /// Cancel the request, running the hook given to `on_cancel`, if any.
    pub(crate) fn cancel(&self) {
        let hook = {
            let mut cancel = self.0.cancel.lock().unwrap_or_else(PoisonError::into_inner);
            match std::mem::replace(&mut *cancel, Cancel::Cancelled) {
                Cancel::Open(hook) => hook,
                Cancel::Cancelled => None,
            }
        };
        if let Some(hook) = hook {
            hook();
        }
    }
}

/// `S`, with each request's handler holding its [`Admission`] until it
/// finishes, a panic in a handler answered with an error, and the result
/// of each handed over only under [`MAX_RESULT_BYTES`]; see the module
/// docs.
pub struct HandlerBudget<S> {
    inner: S,
    budget: Budget,
}

impl<S> HandlerBudget<S> {
    pub fn new(inner: S, budget: Budget) -> Self {
        Self { inner, budget }
    }
}

impl<S: Service<RoleServer>> Service<RoleServer> for HandlerBudget<S> {
    fn handle_request(
        &self,
        request: <RoleServer as ServiceRole>::PeerReq,
        context: RequestContext<RoleServer>,
    ) -> impl Future<Output = Result<<RoleServer as ServiceRole>::Resp, ErrorData>> + MaybeSendFuture + '_
    {
        // Held by the handler's future, so the handler gives its place back
        // when it finishes or is dropped. rmcp does not wait for handlers
        // when the client disconnects, but cancels their tokens: one that
        // does not stop on that keeps its place until it ends on its own.
        let admission = context
            .extensions
            .get::<Admission>()
            .cloned()
            .or_else(|| self.budget.admit());
        let token = context.ct.clone();
        if let Some(admission) = &admission {
            let token = token.clone();
            admission.on_cancel(move || token.cancel());
        }
        async move {
            let Some(admission) = admission else {
                tracing::warn!(
                    running = MAX_RUNNING_HANDLERS,
                    "answering a request over the cap on running handlers with an error"
                );
                return Err(ErrorData::new(
                    SERVER_BUSY,
                    "Server busy",
                    Some(OVER_BUDGET.into()),
                ));
            };
            // Unwinding is caught at the handler, so the request is still
            // answered: while its future is made as well as while it runs.
            // The future is dropped with the panic, as rmcp drops it when it
            // catches none.
            let handled =
                AssertUnwindSafe(async move { self.inner.handle_request(request, context).await })
                    .catch_unwind()
                    .await;
            let result = handled.unwrap_or_else(|panic| {
                tracing::error!(
                    panic = panic_message(&*panic),
                    "answering a request whose handler panicked with an error"
                );
                Err(ErrorData::internal_error(
                    "Internal error",
                    Some(HANDLER_PANICKED.into()),
                ))
            });
            if token.is_cancelled() {
                // No reply is written for a cancelled request, nor once the
                // session is over. The result is dropped here, under the
                // place, rather than wait with rmcp to be dropped there.
                drop(result);
                return Err(ErrorData::internal_error("Request cancelled", None));
            }
            // A result that could never be sent is not kept until the
            // transport finds that out: the error it would write in its
            // place stands in here.
            let Some(mut bytes) = result_bytes(&result) else {
                tracing::error!(
                    max_bytes = MAX_MESSAGE_BYTES,
                    "answering a request whose result is longer than a message may be with an error"
                );
                return Err(ErrorData::internal_error(
                    "Internal error",
                    Some(REPLY_TOO_LONG.into()),
                ));
            };
            // An error can be as long as what it repeats of its request.
            // One over the cap on a tool result is cut short, so that no
            // error waits for room at more than that cap.
            let result = match result {
                Err(error) if bytes as usize > MAX_RESPONSE_BYTES => {
                    tracing::warn!(
                        bytes,
                        max_bytes = MAX_RESPONSE_BYTES,
                        "cutting short an error longer than a tool result may be"
                    );
                    let short = Err(cut_short(&error, bytes));
                    bytes = result_bytes(&short).unwrap_or(bytes);
                    short
                }
                result => result,
            };
            // The result is handed over only once there is room for it, and
            // the room is kept with the place. A request cancelled while
            // its handler waits here has its result dropped, as above.
            tokio::select! {
                biased;
                () = token.cancelled() => {
                    Err(ErrorData::internal_error("Request cancelled", None))
                }
                () = self.budget.reserve(&admission, bytes) => result,
            }
        }
    }

    fn handle_notification(
        &self,
        notification: <RoleServer as ServiceRole>::PeerNot,
        context: NotificationContext<RoleServer>,
    ) -> impl Future<Output = Result<(), ErrorData>> + MaybeSendFuture + '_ {
        self.inner.handle_notification(notification, context)
    }

    fn get_info(&self) -> <RoleServer as ServiceRole>::Info {
        self.inner.get_info()
    }

    fn supported_protocol_versions(&self) -> Cow<'static, [ProtocolVersion]> {
        self.inner.supported_protocol_versions()
    }
}

/// What a panic said, when it said it with a string.
fn panic_message(panic: &(dyn Any + Send)) -> &str {
    panic
        .downcast_ref::<&str>()
        .copied()
        .or_else(|| panic.downcast_ref::<String>().map(String::as_str))
        .unwrap_or("a panic without a message")
}

/// `error`, whose JSON is `bytes` long, with the same code, the start of
/// its message, how long it was, and no data.
fn cut_short(error: &ErrorData, bytes: u32) -> ErrorData {
    let mut kept = ERROR_MESSAGE_KEPT.min(error.message.len());
    while !error.message.is_char_boundary(kept) {
        kept -= 1;
    }
    ErrorData::new(
        error.code,
        format!(
            "{} [cut short: the error is {bytes} bytes, over the {MAX_RESPONSE_BYTES} byte limit \
             for an error]",
            &error.message[..kept]
        ),
        None,
    )
}

/// How long `result` is as JSON, the form it is sent in, or `None` if that
/// is longer than [`MAX_MESSAGE_BYTES`]: counted as it is serialized, with
/// nothing kept, and no further than the limit.
fn result_bytes(result: &Result<impl Serialize, ErrorData>) -> Option<u32> {
    let mut counted = Counted(0);
    match result {
        Ok(result) => serde_json::to_writer(&mut counted, result),
        Err(error) => serde_json::to_writer(&mut counted, error),
    }
    .ok()?;
    u32::try_from(counted.0).ok()
}

/// Counts the bytes written to it, and takes no more than
/// [`MAX_MESSAGE_BYTES`].
struct Counted(usize);

impl io::Write for Counted {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0 += bytes.len();
        if self.0 > MAX_MESSAGE_BYTES {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    use rmcp::model::{
        CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, RequestId,
        ServerCapabilities, ServerConfig,
    };
    use rmcp::{ServerHandler, ServiceExt};
    use serde_json::{json, Value};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::sync::{mpsc, watch};

    use super::*;
    use crate::stdio_framing::{
        StdioTransport, MAX_MESSAGE_BYTES, MAX_REQUESTS_IN_FLIGHT, REPLY_TOO_LONG,
    };

    /// The text `slow_large` answers with: far more than a capped tool
    /// returns, and well within the limit on a message.
    const LARGE: usize = 2 << 20;

    /// A server whose `slow` tool runs until `release` turns true, counted
    /// in `running` while it does, and whose other tools answer at once,
    /// but for those of [`Tools`]. `slow_big`, `slow_large`, `slow_near` and
    /// `slow_over` run as `slow` does, then answer with 64 KiB of text,
    /// with [`LARGE`] of it, with text just within the limit on a message,
    /// and with text over it.
    struct Slow {
        running: Arc<AtomicUsize>,
        release: watch::Receiver<bool>,
        tools: Tools,
    }

    /// The rest of [`Slow`]'s tools: `hold`, which runs until `hold` turns
    /// true, counted in `held` while it does, and records in `peak_tasks`
    /// the most tasks alive as one starts; `panic`, which panics; and
    /// `big`, which answers with a MiB of text. `cancelled` counts the
    /// `slow` and `hold` calls that found their token cancelled as they
    /// finished, and `started` every such call that started.
    struct Tools {
        held: Arc<AtomicUsize>,
        hold: watch::Receiver<bool>,
        peak_tasks: Arc<AtomicUsize>,
        cancelled: Arc<AtomicUsize>,
        started: Arc<AtomicUsize>,
    }

    impl Default for Tools {
        fn default() -> Self {
            Self {
                held: Arc::default(),
                hold: watch::channel(true).1,
                peak_tasks: Arc::default(),
                cancelled: Arc::default(),
                started: Arc::default(),
            }
        }
    }

    impl Slow {
        fn new(running: &Arc<AtomicUsize>, release: watch::Receiver<bool>) -> Self {
            Self {
                running: Arc::clone(running),
                release,
                tools: Tools::default(),
            }
        }
    }

    fn alive_tasks() -> usize {
        tokio::runtime::Handle::current()
            .metrics()
            .num_alive_tasks()
    }

    /// One `slow` call in `running`, for as long as its handler runs.
    struct Running(Arc<AtomicUsize>);

    impl Running {
        fn new(running: &Arc<AtomicUsize>) -> Self {
            running.fetch_add(1, Ordering::SeqCst);
            Self(Arc::clone(running))
        }
    }

    impl Drop for Running {
        fn drop(&mut self) {
            self.0.fetch_sub(1, Ordering::SeqCst);
        }
    }

    impl ServerHandler for Slow {
        fn get_info(&self) -> ServerConfig {
            ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
        }

        async fn call_tool(
            &self,
            request: CallToolRequestParams,
            context: RequestContext<RoleServer>,
        ) -> Result<CallToolResponse, ErrorData> {
            let tools = &self.tools;
            let slow = Some((&self.running, &self.release));
            let (gate, text) = match &*request.name {
                "slow" => (slow, 0),
                "slow_big" => (slow, 64 * 1024),
                "slow_large" => (slow, LARGE),
                "slow_near" => (slow, MAX_MESSAGE_BYTES - 1024),
                "slow_over" => (slow, MAX_MESSAGE_BYTES),
                "hold" => {
                    tools.peak_tasks.fetch_max(alive_tasks(), Ordering::SeqCst);
                    (Some((&tools.held, &tools.hold)), 0)
                }
                "panic" => panic!("a tool that panics"),
                "big" => (None, 1 << 20),
                _ => (None, 0),
            };
            if let Some((count, gate)) = gate {
                tools.started.fetch_add(1, Ordering::SeqCst);
                let _running = Running::new(count);
                let _ = gate.clone().wait_for(|open| *open).await;
                if context.ct.is_cancelled() {
                    tools.cancelled.fetch_add(1, Ordering::SeqCst);
                }
            }
            let content = match text {
                0 => vec![],
                bytes => vec![ContentBlock::text("x".repeat(bytes))],
            };
            Ok(CallToolResponse::Complete(CallToolResult::success(content)))
        }
    }

    fn line(message: Value) -> String {
        format!("{message}\n")
    }

    fn call(id: usize, tool: &str) -> String {
        line(json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "tools/call",
            "params": { "name": tool, "arguments": {} },
        }))
    }

    fn cancel(id: usize) -> String {
        line(json!({
            "jsonrpc": "2.0",
            "method": "notifications/cancelled",
            "params": { "requestId": id },
        }))
    }

    async fn next(replies: &mut mpsc::UnboundedReceiver<Value>) -> Value {
        tokio::time::timeout(Duration::from_secs(30), replies.recv())
            .await
            .expect("no reply within 30 s")
            .expect("the server closed stdout")
    }

    /// Wait until `ready` holds of `running`, or fail after 30 s.
    async fn until_running(running: &AtomicUsize, ready: impl Fn(usize) -> bool) {
        let waited = tokio::time::timeout(Duration::from_secs(30), async {
            while !ready(running.load(Ordering::SeqCst)) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await;
        assert!(
            waited.is_ok(),
            "still {} slow handlers running after 30 s",
            running.load(Ordering::SeqCst)
        );
    }

    /// The reply to the request `id`. A cancelled call of the flood may be
    /// answered on the way: refused, when its handler had no place and
    /// rmcp took the refusal before the cancellation that followed it, but
    /// never with a result, as no call that ran is answered once cancelled.
    async fn reply_to(
        replies: &mut mpsc::UnboundedReceiver<Value>,
        id: usize,
        flood: usize,
    ) -> Value {
        loop {
            let reply = next(replies).await;
            if reply["id"] == json!(id) {
                return reply;
            }
            assert_flood_refusal(&reply, flood);
        }
    }

    fn assert_flood_refusal(reply: &Value, flood: usize) {
        let in_flood = reply["id"]
            .as_u64()
            .is_some_and(|id| (1..=flood as u64).contains(&id));
        assert!(in_flood, "an unexpected reply: {reply}");
        assert_eq!(reply["error"]["code"], json!(-32000), "{reply}");
    }

    #[tokio::test]
    async fn a_flood_of_cancelled_calls_to_a_slow_tool_keeps_handlers_and_tasks_bounded() {
        let flood = 3 * MAX_RUNNING_HANDLERS;
        let running = Arc::new(AtomicUsize::new(0));
        let (release, released) = watch::channel(false);
        let tasks_before = tokio::runtime::Handle::current()
            .metrics()
            .num_alive_tasks();

        let budget = Budget::new();
        let (client, server_end) = tokio::io::duplex(64 * 1024);
        let (read, write) = tokio::io::split(server_end);
        let served = tokio::spawn(crate::serve_under(
            Slow::new(&running, released),
            read,
            write,
            budget.clone(),
        ));
        let (client_read, mut client_write) = tokio::io::split(client);
        let (replies_tx, mut replies) = mpsc::unbounded_channel();
        tokio::spawn(async move {
            let mut lines = BufReader::new(client_read).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let _ = replies_tx.send(serde_json::from_str::<Value>(&line).unwrap());
            }
        });

        // The handshake, then every call to the slow tool cancelled right
        // after it is sent.
        let mut input = line(json!({
            "jsonrpc": "2.0",
            "id": 0,
            "method": "initialize",
            "params": {
                "protocolVersion": "2024-11-05",
                "capabilities": {},
                "clientInfo": { "name": "cancel-flood", "version": "0" },
            },
        }));
        input += &line(json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }));
        // The last few calls are written apart from their cancellations, so
        // their refusals may well be answered before they are cancelled.
        let apart = flood - 8;
        for id in 1..=apart {
            input += &call(id, "slow");
            input += &cancel(id);
        }
        client_write.write_all(input.as_bytes()).await.unwrap();
        for id in apart + 1..=flood {
            client_write
                .write_all(call(id, "slow").as_bytes())
                .await
                .unwrap();
            tokio::time::sleep(Duration::from_millis(5)).await;
            client_write.write_all(cancel(id).as_bytes()).await.unwrap();
        }
        let initialized = reply_to(&mut replies, 0, flood).await;
        assert!(initialized["result"].is_object(), "{initialized}");

        // Every call that is going to start has once the cap is full, the
        // rest refused; give any left over the time to start, if they can.
        until_running(&running, |running| running >= MAX_RUNNING_HANDLERS).await;
        tokio::time::sleep(Duration::from_millis(200)).await;
        let started = running.load(Ordering::SeqCst);
        assert_eq!(
            started, MAX_RUNNING_HANDLERS,
            "{started} slow handlers running for {flood} cancelled calls"
        );
        let tasks = tokio::runtime::Handle::current()
            .metrics()
            .num_alive_tasks();
        assert!(
            tasks <= tasks_before + MAX_RUNNING_HANDLERS + 16,
            "{tasks} tasks alive for {MAX_RUNNING_HANDLERS} running handlers"
        );

        // A call nobody cancels is refused while the cancelled calls still
        // running fill the cap.
        let probe = flood + 1;
        client_write
            .write_all(call(probe, "fast").as_bytes())
            .await
            .unwrap();
        let refused = reply_to(&mut replies, probe, flood).await;
        assert_eq!(refused["error"]["code"], json!(-32000), "{refused}");
        assert_eq!(
            refused["error"]["message"],
            json!("Server busy"),
            "{refused}"
        );

        // Once the slow calls finish and their replies are dropped, every
        // place is free again, and those replies are never written. Of a
        // second batch of slow calls, none cancelled, as many are passed on
        // as the transport has places in flight, the rest as their replies
        // are written, and each is answered with its result once released.
        release.send(true).unwrap();
        until_running(&running, |running| running == 0).await;
        until_free(&budget).await;
        release.send(false).unwrap();
        let batch = flood + 2..flood + 2 + 3 * MAX_REQUESTS_IN_FLIGHT;
        let second: String = batch.clone().map(|id| call(id, "slow")).collect();
        client_write.write_all(second.as_bytes()).await.unwrap();
        until_running(&running, |running| running >= MAX_REQUESTS_IN_FLIGHT).await;
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(running.load(Ordering::SeqCst), MAX_REQUESTS_IN_FLIGHT);
        release.send(true).unwrap();
        let mut answered = std::collections::BTreeSet::new();
        while answered.len() < batch.len() {
            let reply = next(&mut replies).await;
            let id = reply["id"].as_u64().map(|id| id as usize);
            match id.filter(|id| batch.contains(id)) {
                Some(id) => {
                    assert!(reply["result"].is_object(), "{reply}");
                    assert!(answered.insert(id), "answered twice: {reply}");
                }
                None => assert_flood_refusal(&reply, flood),
            }
        }
        until_running(&running, |running| running == 0).await;

        client_write.shutdown().await.unwrap();
        served.await.unwrap().unwrap();
        while let Some(reply) = replies.recv().await {
            assert_flood_refusal(&reply, flood);
        }
    }

    #[tokio::test]
    async fn results_that_finish_together_behind_a_stalled_stdout_are_those_of_the_places_in_flight(
    ) {
        let budget = Budget::new();
        let running = Arc::new(AtomicUsize::new(0));
        let (release, released) = watch::channel(false);
        let server = Slow::new(&running, released);
        let started = Arc::clone(&server.tools.started);
        // A pipe smaller than any reply, the error standing in for one
        // included, so the first to be written stalls on a client that does
        // not read, whichever of the calls it answers.
        let (client, server_end) = tokio::io::duplex(64);
        let (read, write) = tokio::io::split(server_end);
        let served = tokio::spawn(crate::serve_under(server, read, write, budget.clone()));
        let (client_read, mut client_write) = tokio::io::split(client);
        let mut lines = BufReader::new(client_read).lines();
        client_write
            .write_all(initialize().as_bytes())
            .await
            .unwrap();
        let initialized: Value =
            serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        assert_eq!(initialized["id"], json!(0), "{initialized}");

        // Four times the places in flight, to tools that wait and then
        // answer with 64 KiB each; one of the first answers with text just
        // within the limit on a message, and one with text over it.
        let calls = 4 * MAX_REQUESTS_IN_FLIGHT;
        let tool = |id| match id {
            2 => "slow_near",
            3 => "slow_over",
            _ => "slow_big",
        };
        let input: String = (1..=calls).map(|id| call(id, tool(id))).collect();
        let writer = tokio::spawn(async move {
            client_write.write_all(input.as_bytes()).await.unwrap();
            client_write
        });
        until_running(&running, |running| running >= MAX_REQUESTS_IN_FLIGHT).await;
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(running.load(Ordering::SeqCst), MAX_REQUESTS_IN_FLIGHT);

        // They all finish at once, into a stdout that takes none of it: the
        // results wait, and no request is passed on in their place.
        release.send(true).unwrap();
        until_running(&running, |running| running == 0).await;
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(started.load(Ordering::SeqCst), MAX_REQUESTS_IN_FLIGHT);
        assert_eq!(budget.free(), MAX_RUNNING_HANDLERS - MAX_REQUESTS_IN_FLIGHT);

        // Read, every call is answered once: whole, or for the one whose
        // answer is over the limit, with an error in its place.
        let mut answered = std::collections::BTreeMap::new();
        while answered.len() < calls {
            let line = lines.next_line().await.unwrap().unwrap();
            let reply: Value = serde_json::from_str(&line).unwrap();
            let id = reply["id"].as_u64().unwrap() as usize;
            let text = reply["result"]["content"][0]["text"].as_str().map(str::len);
            match id {
                2 => assert_eq!(text, Some(MAX_MESSAGE_BYTES - 1024)),
                3 => {
                    assert_eq!(reply["error"]["code"], json!(-32603));
                    assert_eq!(reply["error"]["data"], json!(REPLY_TOO_LONG));
                }
                _ => assert_eq!(text, Some(64 * 1024), "reply {id}"),
            }
            assert!(answered.insert(id, ()).is_none(), "reply {id} twice");
        }
        assert_eq!(started.load(Ordering::SeqCst), calls);
        until_free(&budget).await;
        let mut client_write = writer.await.unwrap();
        client_write.shutdown().await.unwrap();
        served.await.unwrap().unwrap();
        assert!(lines.next_line().await.unwrap().is_none());
    }

    fn initialize() -> String {
        line(json!({
            "jsonrpc": "2.0",
            "id": 0,
            "method": "initialize",
            "params": {
                "protocolVersion": "2024-11-05",
                "capabilities": {},
                "clientInfo": { "name": "cancel-flood", "version": "0" },
            },
        })) + &line(json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }))
    }

    #[tokio::test]
    async fn refusals_over_the_cap_wait_on_a_stalled_stdout_rather_than_pile_up() {
        let running = Arc::new(AtomicUsize::new(0));
        let (release, released) = watch::channel(false);
        let tasks_before = tokio::runtime::Handle::current()
            .metrics()
            .num_alive_tasks();

        // Small pipes, so a client that stops reading stalls stdout soon.
        let (client, server_end) = tokio::io::duplex(4 * 1024);
        let (read, write) = tokio::io::split(server_end);
        let served = tokio::spawn(crate::serve_streams(
            Slow::new(&running, released),
            read,
            write,
        ));
        let (client_read, mut client_write) = tokio::io::split(client);
        let mut lines = BufReader::new(client_read).lines();
        client_write
            .write_all(initialize().as_bytes())
            .await
            .unwrap();
        let initialized: Value =
            serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        assert_eq!(initialized["id"], json!(0), "{initialized}");

        // Cancelled slow calls fill the cap; nothing is written for them.
        let mut held = String::new();
        for id in 1..=MAX_RUNNING_HANDLERS {
            held += &call(id, "slow");
            held += &cancel(id);
        }
        client_write.write_all(held.as_bytes()).await.unwrap();
        until_running(&running, |running| running == MAX_RUNNING_HANDLERS).await;

        // Then, with stdout no longer read, calls that every one is refused.
        let refused = MAX_RUNNING_HANDLERS + 1..=5 * MAX_RUNNING_HANDLERS;
        let flood: String = refused.clone().map(|id| call(id, "fast")).collect();
        let writer = tokio::spawn(async move {
            client_write.write_all(flood.as_bytes()).await.unwrap();
            client_write
        });
        tokio::time::sleep(Duration::from_millis(300)).await;
        let tasks = tokio::runtime::Handle::current()
            .metrics()
            .num_alive_tasks();
        assert!(
            tasks <= tasks_before + MAX_RUNNING_HANDLERS + 16,
            "{tasks} tasks alive behind a stalled stdout for {MAX_RUNNING_HANDLERS} running handlers"
        );
        assert!(
            !writer.is_finished(),
            "the server read all of the input while it could not write its refusals"
        );

        // Read again: each call is refused, in order, and the rest of the
        // input is taken.
        for id in refused {
            let reply: Value =
                serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
            assert_eq!(reply["id"], json!(id), "{reply}");
            assert_eq!(reply["error"]["code"], json!(-32000), "{reply}");
        }
        let mut client_write = writer.await.unwrap();
        release.send(true).unwrap();
        until_running(&running, |running| running == 0).await;
        client_write.shutdown().await.unwrap();
        served.await.unwrap().unwrap();
        assert!(lines.next_line().await.unwrap().is_none());
    }

    /// Wait until every place under `budget` is free, or fail after 30 s.
    async fn until_free(budget: &Budget) {
        let waited = tokio::time::timeout(Duration::from_secs(30), async {
            while budget.free() != MAX_RUNNING_HANDLERS {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await;
        assert!(
            waited.is_ok(),
            "{} places still taken after 30 s",
            MAX_RUNNING_HANDLERS - budget.free()
        );
    }

    /// A session of `server` under `budget`, past its handshake: the input
    /// to it, and every reply it writes.
    struct Session {
        served: tokio::task::JoinHandle<anyhow::Result<()>>,
        input: tokio::io::WriteHalf<tokio::io::DuplexStream>,
        replies: mpsc::UnboundedReceiver<Value>,
    }

    async fn start(server: Slow, budget: &Budget) -> Session {
        let (client, server_end) = tokio::io::duplex(64 * 1024);
        let (read, write) = tokio::io::split(server_end);
        let served = tokio::spawn(crate::serve_under(server, read, write, budget.clone()));
        let (client_read, mut input) = tokio::io::split(client);
        let (replies_tx, mut replies) = mpsc::unbounded_channel();
        tokio::spawn(async move {
            let mut lines = BufReader::new(client_read).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let _ = replies_tx.send(serde_json::from_str::<Value>(&line).unwrap());
            }
        });
        input.write_all(initialize().as_bytes()).await.unwrap();
        let initialized = next(&mut replies).await;
        assert!(initialized["result"].is_object(), "{initialized}");
        Session {
            served,
            input,
            replies,
        }
    }

    #[tokio::test]
    async fn a_burst_of_cancelled_completions_under_churn_keeps_every_handler_task_under_a_place() {
        let budget = Budget::new();
        let running = Arc::new(AtomicUsize::new(0));
        let (release, released) = watch::channel(false);
        let (unhold, hold) = watch::channel(false);
        let mut server = Slow::new(&running, released);
        server.tools.hold = hold;
        let held = Arc::clone(&server.tools.held);
        let peak_tasks = Arc::clone(&server.tools.peak_tasks);
        let cancelled = Arc::clone(&server.tools.cancelled);
        let tasks_before = alive_tasks();
        let mut session = start(server, &budget).await;

        // Cancelled slow calls fill the cap.
        let fill: String = (1..=MAX_RUNNING_HANDLERS)
            .map(|id| call(id, "slow") + &cancel(id))
            .collect();
        session.input.write_all(fill.as_bytes()).await.unwrap();
        until_running(&running, |running| running == MAX_RUNNING_HANDLERS).await;
        assert_eq!(budget.free(), 0);

        // Every one finishes at once, its reply to be dropped, while more
        // cancelled calls arrive, to a tool that holds them. Each of those
        // starts only once a place is free, which is once a reply of the
        // burst has been dropped, not as soon as its handler ended: the
        // tasks still handing a reply over count under the cap.
        let flood = 3 * MAX_RUNNING_HANDLERS;
        let churn: String = (MAX_RUNNING_HANDLERS + 1..=flood)
            .map(|id| call(id, "hold") + &cancel(id))
            .collect();
        release.send(true).unwrap();
        session.input.write_all(churn.as_bytes()).await.unwrap();
        let probe = flood + 1;
        session
            .input
            .write_all(call(probe, "fast").as_bytes())
            .await
            .unwrap();
        reply_to(&mut session.replies, probe, flood).await;
        until_running(&running, |running| running == 0).await;
        tokio::time::sleep(Duration::from_millis(200)).await;

        // Each slow handler still saw its request cancelled.
        assert_eq!(cancelled.load(Ordering::SeqCst), MAX_RUNNING_HANDLERS);
        let holding = held.load(Ordering::SeqCst);
        assert!(holding > 0, "no held call started after the burst");
        assert_eq!(
            budget.free(),
            MAX_RUNNING_HANDLERS - holding,
            "places taken beyond the {holding} held calls running"
        );
        let peak = peak_tasks.load(Ordering::SeqCst);
        assert!(
            peak <= tasks_before + MAX_RUNNING_HANDLERS + 32,
            "{peak} tasks alive as a held call started, {tasks_before} before the session"
        );

        // Released, the held calls give every place back, and no cancelled
        // call is ever answered with a result.
        unhold.send(true).unwrap();
        until_running(&held, |held| held == 0).await;
        until_free(&budget).await;
        assert_eq!(
            cancelled.load(Ordering::SeqCst),
            MAX_RUNNING_HANDLERS + holding
        );
        let last = probe + 1;
        session
            .input
            .write_all(call(last, "fast").as_bytes())
            .await
            .unwrap();
        let answered = reply_to(&mut session.replies, last, flood).await;
        assert!(answered["result"].is_object(), "{answered}");
        session.input.shutdown().await.unwrap();
        session.served.await.unwrap().unwrap();
        while let Some(reply) = session.replies.recv().await {
            assert_flood_refusal(&reply, flood);
        }
    }

    #[tokio::test]
    async fn a_handler_that_panics_is_answered_with_an_internal_error_and_gives_its_place_back() {
        let budget = Budget::new();
        let running = Arc::new(AtomicUsize::new(0));
        let (_release, released) = watch::channel(false);
        let mut session = start(Slow::new(&running, released), &budget).await;
        let calls = call(1, "panic") + &call(2, "fast") + &call(3, "panic");
        session.input.write_all(calls.as_bytes()).await.unwrap();
        let mut replies = std::collections::BTreeMap::new();
        for _ in 0..3 {
            let reply = next(&mut session.replies).await;
            replies.insert(reply["id"].as_u64().unwrap(), reply);
        }
        for id in [1, 3] {
            let reply = &replies[&id];
            assert_eq!(reply["error"]["code"], json!(-32603), "{reply}");
            assert_eq!(
                reply["error"]["message"],
                json!("Internal error"),
                "{reply}"
            );
            assert_eq!(reply["error"]["data"], json!(HANDLER_PANICKED), "{reply}");
        }
        assert!(replies[&2]["result"].is_object(), "{}", replies[&2]);
        until_free(&budget).await;

        // The session goes on.
        session
            .input
            .write_all(call(4, "fast").as_bytes())
            .await
            .unwrap();
        let reply = next(&mut session.replies).await;
        assert_eq!(reply["id"], json!(4), "{reply}");
        assert!(reply["result"].is_object(), "{reply}");
        session.input.shutdown().await.unwrap();
        session.served.await.unwrap().unwrap();
    }

    /// [`Slow`], but a tool call panics before its handler's future is made.
    struct PanicsEarly(Slow);

    impl Service<RoleServer> for PanicsEarly {
        fn handle_request(
            &self,
            request: <RoleServer as ServiceRole>::PeerReq,
            context: RequestContext<RoleServer>,
        ) -> impl Future<Output = Result<<RoleServer as ServiceRole>::Resp, ErrorData>>
               + MaybeSendFuture
               + '_ {
            if matches!(request, rmcp::model::ClientRequest::CallToolRequest(_)) {
                panic!("a handler that panics before its future is made");
            }
            Service::handle_request(&self.0, request, context)
        }

        fn handle_notification(
            &self,
            notification: <RoleServer as ServiceRole>::PeerNot,
            context: NotificationContext<RoleServer>,
        ) -> impl Future<Output = Result<(), ErrorData>> + MaybeSendFuture + '_ {
            Service::handle_notification(&self.0, notification, context)
        }

        fn get_info(&self) -> <RoleServer as ServiceRole>::Info {
            Service::get_info(&self.0)
        }
    }

    #[tokio::test]
    async fn a_handler_that_panics_before_its_future_is_made_is_answered_too() {
        let budget = Budget::new();
        let running = Arc::new(AtomicUsize::new(0));
        let (_release, released) = watch::channel(false);
        let (client, server_end) = tokio::io::duplex(64 * 1024);
        let (read, write) = tokio::io::split(server_end);
        let served = tokio::spawn(crate::serve_under(
            PanicsEarly(Slow::new(&running, released)),
            read,
            write,
            budget.clone(),
        ));
        let (client_read, mut client_write) = tokio::io::split(client);
        let mut lines = BufReader::new(client_read).lines();
        let input = initialize() + &call(1, "fast");
        client_write.write_all(input.as_bytes()).await.unwrap();
        for id in [0, 1] {
            let reply: Value =
                serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
            assert_eq!(reply["id"], json!(id), "{reply}");
            if id == 1 {
                assert_eq!(reply["error"]["code"], json!(-32603), "{reply}");
                assert_eq!(reply["error"]["data"], json!(HANDLER_PANICKED), "{reply}");
            }
        }
        until_free(&budget).await;
        client_write.shutdown().await.unwrap();
        served.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn the_end_of_input_ends_the_session_and_frees_every_place_while_stdout_goes_unread() {
        let budget = Budget::new();
        let running = Arc::new(AtomicUsize::new(0));
        let (_release, released) = watch::channel(false);
        let (client, server_end) = tokio::io::duplex(4 * 1024);
        let (read, write) = tokio::io::split(server_end);
        let served = tokio::spawn(crate::serve_under(
            Slow::new(&running, released),
            read,
            write,
            budget.clone(),
        ));
        let (client_read, mut client_write) = tokio::io::split(client);
        let mut lines = BufReader::new(client_read).lines();
        client_write
            .write_all(initialize().as_bytes())
            .await
            .unwrap();
        let initialized: Value =
            serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        assert_eq!(initialized["id"], json!(0), "{initialized}");

        // Replies far bigger than the pipe, which the client leaves unread
        // and open as it ends its input.
        let calls: String = (1..=4).map(|id| call(id, "big")).collect();
        client_write.write_all(calls.as_bytes()).await.unwrap();
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(budget.free(), MAX_RUNNING_HANDLERS - 4);
        client_write.shutdown().await.unwrap();

        // rmcp waits 5 s for the replies, then closes the transport, which
        // gives them up rather than wait on the writer they hold.
        tokio::time::timeout(Duration::from_secs(30), served)
            .await
            .expect("the session outlived its input behind an unread stdout")
            .unwrap()
            .unwrap();
        until_free(&budget).await;
        drop(lines);
    }

    /// What each handler handed over as it finished, by request: how long
    /// its result is as JSON, or the error in its place.
    type Finished = Arc<Mutex<Vec<(RequestId, Result<usize, ErrorData>)>>>;

    /// `S`, noting in `finished` each request whose handler has finished.
    struct Watched<S> {
        inner: S,
        finished: Finished,
    }

    impl<S: Service<RoleServer>> Service<RoleServer> for Watched<S> {
        fn handle_request(
            &self,
            request: <RoleServer as ServiceRole>::PeerReq,
            context: RequestContext<RoleServer>,
        ) -> impl Future<Output = Result<<RoleServer as ServiceRole>::Resp, ErrorData>>
               + MaybeSendFuture
               + '_ {
            let id = context.id.clone();
            async move {
                let result = self.inner.handle_request(request, context).await;
                let handed_over = match &result {
                    Ok(result) => Ok(serde_json::to_vec(result).unwrap().len()),
                    Err(error) => Err(error.clone()),
                };
                self.finished.lock().unwrap().push((id, handed_over));
                result
            }
        }

        fn handle_notification(
            &self,
            notification: <RoleServer as ServiceRole>::PeerNot,
            context: NotificationContext<RoleServer>,
        ) -> impl Future<Output = Result<(), ErrorData>> + MaybeSendFuture + '_ {
            self.inner.handle_notification(notification, context)
        }

        fn get_info(&self) -> <RoleServer as ServiceRole>::Info {
            self.inner.get_info()
        }
    }

    /// A session of `server` under `budget` as [`crate::serve_under`] runs
    /// it, past its handshake, whose output the client reads only as the
    /// test does: its input, the lines of its output, and what each handler
    /// since the handshake handed over.
    struct WatchedSession {
        served: tokio::task::JoinHandle<()>,
        input: tokio::io::WriteHalf<tokio::io::DuplexStream>,
        lines: tokio::io::Lines<BufReader<tokio::io::ReadHalf<tokio::io::DuplexStream>>>,
        finished: Finished,
    }

    /// A [`WatchedSession`] over pipes with room for `room` bytes.
    async fn watched(server: Slow, budget: &Budget, room: usize) -> WatchedSession {
        let finished = Finished::default();
        let (client, server_end) = tokio::io::duplex(room);
        let (read, write) = tokio::io::split(server_end);
        let transport = StdioTransport::new(read, write).with_budget(budget.clone());
        let service = Watched {
            inner: HandlerBudget::new(server, budget.clone()),
            finished: Arc::clone(&finished),
        };
        let served = tokio::spawn(async move {
            let running = service.serve(transport).await.unwrap();
            running.waiting().await.unwrap();
        });
        let (client_read, mut input) = tokio::io::split(client);
        let mut lines = BufReader::new(client_read).lines();
        input.write_all(initialize().as_bytes()).await.unwrap();
        let initialized: Value =
            serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        assert_eq!(initialized["id"], json!(0), "{initialized}");
        finished.lock().unwrap().clear();
        WatchedSession {
            served,
            input,
            lines,
            finished,
        }
    }

    /// Wait until `ready` holds, or fail after 30 s for want of `what`.
    async fn until(what: &str, ready: impl Fn() -> bool) {
        let waited = tokio::time::timeout(Duration::from_secs(30), async {
            while !ready() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await;
        assert!(waited.is_ok(), "still waiting for {what} after 30 s");
    }

    #[tokio::test]
    async fn results_returned_into_a_stalled_stdout_are_held_to_the_result_budget() {
        let budget = Budget::new();
        let running = Arc::new(AtomicUsize::new(0));
        let (release, released) = watch::channel(false);
        let server = Slow::new(&running, released);
        let started = Arc::clone(&server.tools.started);
        // A pipe far smaller than any of the results, so the first reply
        // to be written stalls on a client that does not read.
        let mut session = watched(server, &budget, 64 * 1024).await;

        // One call more than there are places in flight, each to a tool
        // that waits and then answers with a result no cap holds: more
        // between them than the budget has room for.
        let calls = MAX_REQUESTS_IN_FLIGHT + 1;
        let input: String = (1..=calls).map(|id| call(id, "slow_large")).collect();
        session.input.write_all(input.as_bytes()).await.unwrap();
        until_running(&running, |running| running >= MAX_REQUESTS_IN_FLIGHT).await;

        // The tools all return at once, into a stdout that takes none of
        // it. Only as many handlers finish as have room for their result.
        release.send(true).unwrap();
        let finished = || session.finished.lock().unwrap().clone();
        until("a handler to finish", || !finished().is_empty()).await;
        let size = *finished()[0].1.as_ref().expect("a result");
        let fit = MAX_RESULT_BYTES / size;
        assert!(size > LARGE && fit < MAX_REQUESTS_IN_FLIGHT, "{size}");
        until("the results there is room for", || finished().len() >= fit).await;
        tokio::time::sleep(Duration::from_millis(200)).await;
        let handed_over = finished();
        assert_eq!(handed_over.len(), fit, "{handed_over:?}");
        for (id, result) in &handed_over {
            let places = 1..=MAX_REQUESTS_IN_FLIGHT as i64;
            assert!(
                matches!(id, RequestId::Number(id) if places.contains(id)),
                "{id}"
            );
            assert!(matches!(result, Ok(bytes) if *bytes == size), "{result:?}");
        }
        // What they left of the budget is less than one more takes.
        let free = budget.free_result_bytes();
        assert!(free <= MAX_RESULT_BYTES - fit * size, "{free}");
        assert!(free < size, "{free}");
        // The others wait with their results, each under its place in
        // flight: no request is passed on in their stead.
        assert_eq!(running.load(Ordering::SeqCst), 0);
        assert_eq!(started.load(Ordering::SeqCst), MAX_REQUESTS_IN_FLIGHT);
        assert_eq!(budget.free(), MAX_RUNNING_HANDLERS - MAX_REQUESTS_IN_FLIGHT);

        // One that waits is cancelled. Its handler waits no longer and
        // drops its result, and the place the cancellation frees goes to
        // the call that was held back, which then waits for room in turn.
        let waiting = (1..=MAX_REQUESTS_IN_FLIGHT)
            .find(|id| {
                let id = RequestId::Number(*id as i64);
                handed_over.iter().all(|(done, _)| *done != id)
            })
            .unwrap();
        session
            .input
            .write_all(cancel(waiting).as_bytes())
            .await
            .unwrap();
        until("the cancelled handler to finish", || finished().len() > fit).await;
        let (id, dropped) = finished().remove(fit);
        assert_eq!(id, RequestId::Number(waiting as i64));
        let error = dropped.expect_err("a cancelled call handed its result over");
        assert_eq!(error.message, "Request cancelled");
        until("the call held back to start", || {
            started.load(Ordering::SeqCst) == calls
        })
        .await;
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(finished().len(), fit + 1);
        assert!(budget.free_result_bytes() < size);

        // Read, every other call is answered whole: each reply written
        // gives its bytes back, and the next handler finishes.
        let mut answered = std::collections::BTreeSet::new();
        while answered.len() < calls - 1 {
            let line = session.lines.next_line().await.unwrap().unwrap();
            let reply: Value = serde_json::from_str(&line).unwrap();
            let id = reply["id"].as_u64().unwrap();
            assert_ne!(id, waiting as u64, "the cancelled call was answered");
            let text = reply["result"]["content"][0]["text"].as_str().map(str::len);
            assert_eq!(text, Some(LARGE), "reply {id}");
            assert!(answered.insert(id), "reply {id} twice");
        }
        assert_eq!(finished().len(), calls);
        until_free(&budget).await;
        assert_eq!(budget.free_result_bytes(), MAX_RESULT_BYTES);
        session.input.shutdown().await.unwrap();
        session.served.await.unwrap();
    }

    #[tokio::test]
    async fn a_result_longer_than_a_message_is_answered_with_the_error_as_it_is_returned_and_takes_no_room(
    ) {
        let budget = Budget::new();
        let running = Arc::new(AtomicUsize::new(0));
        // Released from the start: the tool answers at once.
        let (_release, released) = watch::channel(true);
        // A pipe smaller than the error, so that its reply waits on a
        // client that does not read yet.
        let mut session = watched(Slow::new(&running, released), &budget, 64).await;
        session
            .input
            .write_all(call(1, "slow_over").as_bytes())
            .await
            .unwrap();
        let finished = || session.finished.lock().unwrap().clone();
        until("the handler to finish", || !finished().is_empty()).await;

        // What the handler handed over is the error already, not the
        // result for the transport to refuse, and it took no bytes.
        let (id, handed_over) = finished().remove(0);
        assert_eq!(id, RequestId::Number(1));
        let error = handed_over.expect_err("the result was handed over whole");
        assert_eq!(error.code.0, -32603, "{error:?}");
        assert_eq!(error.data, Some(json!(REPLY_TOO_LONG)), "{error:?}");
        assert_eq!(budget.free_result_bytes(), MAX_RESULT_BYTES);
        assert_eq!(budget.free(), MAX_RUNNING_HANDLERS - 1);

        let reply: Value =
            serde_json::from_str(&session.lines.next_line().await.unwrap().unwrap()).unwrap();
        assert_eq!(reply["id"], json!(1), "{reply}");
        assert_eq!(reply["error"]["code"], json!(-32603), "{reply}");
        assert_eq!(reply["error"]["data"], json!(REPLY_TOO_LONG), "{reply}");
        until_free(&budget).await;
        session.input.shutdown().await.unwrap();
        session.served.await.unwrap();
    }

    #[tokio::test]
    async fn an_error_longer_than_a_tool_result_is_cut_short_as_it_is_returned_and_any_other_is_unchanged(
    ) {
        // rmcp answers a method it does not know with the method's name.
        let unknown =
            |id: usize, method: &str| line(json!({ "jsonrpc": "2.0", "id": id, "method": method }));
        let budget = Budget::new();
        let running = Arc::new(AtomicUsize::new(0));
        let (_release, released) = watch::channel(true);
        // A pipe smaller than the error, so that its reply waits on a
        // client that does not read yet.
        let mut session = watched(Slow::new(&running, released), &budget, 64).await;
        let finished = || session.finished.lock().unwrap().clone();

        let long = "m".repeat(MAX_RESPONSE_BYTES);
        session
            .input
            .write_all(unknown(1, &long).as_bytes())
            .await
            .unwrap();
        until("the handler to finish", || !finished().is_empty()).await;
        let (_, handed_over) = finished().remove(0);
        let error = handed_over.expect_err("an unknown method was answered with a result");
        assert_eq!(error.code.0, -32601, "{error:?}");
        assert!(
            error.message.starts_with(&long[..ERROR_MESSAGE_KEPT]),
            "{error:?}"
        );
        assert!(
            error.message.ends_with(&format!(
                " [cut short: the error is {} bytes, over the {MAX_RESPONSE_BYTES} byte limit \
                 for an error]",
                serde_json::to_vec(&ErrorData::new(error.code, long.clone(), None))
                    .unwrap()
                    .len()
            )),
            "{error:?}"
        );
        assert!(error.message.len() < 2 * ERROR_MESSAGE_KEPT, "{error:?}");
        assert_eq!(error.data, None);
        // What it takes of the budget is the short error's bytes.
        assert_eq!(
            budget.free_result_bytes(),
            MAX_RESULT_BYTES - serde_json::to_vec(&error).unwrap().len()
        );
        let reply: Value =
            serde_json::from_str(&session.lines.next_line().await.unwrap().unwrap()).unwrap();
        assert_eq!(
            reply,
            json!({ "jsonrpc": "2.0", "id": 1, "error": error }),
            "{reply}"
        );

        // An error within the cap is handed over and sent as it was made.
        let short = "m".repeat(64 * 1024);
        session
            .input
            .write_all(unknown(2, &short).as_bytes())
            .await
            .unwrap();
        let reply: Value =
            serde_json::from_str(&session.lines.next_line().await.unwrap().unwrap()).unwrap();
        assert_eq!(
            reply,
            json!({ "jsonrpc": "2.0", "id": 2, "error": { "code": -32601, "message": short } }),
        );
        let (_, handed_over) = finished().remove(1);
        assert_eq!(
            handed_over,
            Err(ErrorData::new(ErrorCode(-32601), short, None))
        );

        // The cut never splits a character.
        let wide = format!("x{}", "é".repeat(ERROR_MESSAGE_KEPT));
        let cut = cut_short(&ErrorData::internal_error(wide.clone(), None), 0);
        assert!(
            cut.message
                .starts_with(&format!("{} [", &wide[..ERROR_MESSAGE_KEPT - 1])),
            "{cut:?}"
        );
        until_free(&budget).await;
        session.input.shutdown().await.unwrap();
        session.served.await.unwrap();
    }
}
