//! One-shot view reads: connect, subscribe, wait for the snapshot, read the
//! entities, disconnect.
//!
//! This backs the `read_view` tool, for an agent that wants the current
//! value of a view ("the current ORE round") without managing a connection
//! and a subscription across several calls. Nothing it opens outlives the
//! call: a read that fails (the snapshot not in by its deadline, say) or
//! is dropped part way (its call cancelled, or cut off by the tool's
//! deadline) stops its connection's task at once, a token request or socket
//! write in flight included ([`ConnectionManager::abort`]). A read that
//! succeeds closes the connection the usual way, and stops its task after
//! [`CLOSE_GRACE`] if it has not stopped by then.

use arete_sdk::{
    AreteError, AuthConfig, ConnectionConfig, ConnectionManager, SharedStore, SocketIssue,
    Subscription, SubscriptionQuery,
};
use serde_json::Value;
use tokio::sync::broadcast;
use tokio::time::Instant;

/// Why a one-shot read failed.
#[derive(Debug)]
pub enum ReadError {
    /// Opening the connection or subscribing failed, or the server refused
    /// the subscription (an [`AreteError::SocketIssue`]).
    Sdk(AreteError),
    /// The connection or the snapshot did not arrive in time.
    TimedOut { waiting_for: &'static str },
}

/// Read the entities of `view` (at `key`, when given; at most `take`, when
/// given) on the stack at `url`, in the view's order, by `deadline`.
pub async fn read_view(
    url: String,
    api_key: Option<String>,
    view: &str,
    key: Option<String>,
    take: Option<usize>,
    deadline: Instant,
) -> Result<Vec<Value>, ReadError> {
    let auth = api_key.map(|key| AuthConfig::default().with_api_key(key));
    read_view_with(url, auth, view, key, take, deadline).await
}

/// [`read_view`] with `auth` (none: the stack must be public).
pub async fn read_view_with(
    url: String,
    auth: Option<AuthConfig>,
    view: &str,
    key: Option<String>,
    take: Option<usize>,
    deadline: Instant,
) -> Result<Vec<Value>, ReadError> {
    let config = ConnectionConfig {
        // A one-shot read reports a dropped connection instead of retrying
        // past its deadline.
        auto_reconnect: false,
        auth,
        ..ConnectionConfig::default()
    };
    let store = SharedStore::new();
    let manager =
        tokio::time::timeout_at(deadline, ConnectionManager::new(url, config, store.clone()))
            .await
            .map_err(|_| ReadError::TimedOut {
                waiting_for: "the connection",
            })?
            .map_err(ReadError::Sdk)?;

    let read = Read(Some(manager));
    let result = read_on(read.manager(), &store, view, key, take, deadline).await;
    if result.is_ok() {
        read.finish().await;
    }
    // Otherwise `read` is dropped here, and the connection aborted.
    result
}

/// How long a read that succeeded gives its connection to close the usual
/// way before its task is stopped.
const CLOSE_GRACE: std::time::Duration = std::time::Duration::from_secs(1);

/// The connection of one read. Dropped before [`Read::finish`], it aborts
/// the connection's task: the task only reads its commands, a disconnect
/// or the closing of its command channel, between its steps, so a refresh
/// of its token or a write it is waiting on would otherwise keep the
/// socket, the request and the task past the read.
struct Read(Option<ConnectionManager>);

impl Read {
    fn manager(&self) -> &ConnectionManager {
        self.0
            .as_ref()
            .expect("a read's connection until it finishes")
    }

    /// Close the connection the usual way, with a close frame, and stop
    /// its task after [`CLOSE_GRACE`] if it is still waiting on a step then.
    async fn finish(mut self) {
        if let Some(manager) = self.0.take() {
            manager.disconnect().await;
            tokio::spawn(async move {
                tokio::time::sleep(CLOSE_GRACE).await;
                manager.abort();
            });
        }
    }
}

impl Drop for Read {
    fn drop(&mut self) {
        if let Some(manager) = self.0.take() {
            manager.abort();
        }
    }
}

async fn read_on(
    manager: &ConnectionManager,
    store: &SharedStore,
    view: &str,
    key: Option<String>,
    take: Option<usize>,
    deadline: Instant,
) -> Result<Vec<Value>, ReadError> {
    let mut issues = manager.subscribe_socket_issues();
    let mut query = SubscriptionQuery::new(view);
    query.key = key;
    if let Some(take) = take {
        query = query.with_take(take);
    }
    let id = format!("read-{}", uuid::Uuid::new_v4().simple());
    let lease = manager
        .subscribe(Subscription::new(&id, query))
        .await
        .map_err(ReadError::Sdk)?;
    let wire_id = lease.subscription_id().to_string();

    let remaining = deadline.saturating_duration_since(Instant::now());
    tokio::select! {
        ready = store.wait_for_subscription_ready(&wire_id, remaining) => {
            if !ready {
                return Err(ReadError::TimedOut { waiting_for: "the snapshot" });
            }
        }
        issue = refusal(&mut issues, &wire_id) => return Err(ReadError::Sdk(AreteError::SocketIssue(Box::new(issue)))),
    }

    // One read under one store lock, in the view's declared order: live
    // updates arriving meanwhile cannot drop or reorder rows mid-read.
    let entities = store.list_for_subscription::<Value>(&wire_id).await;
    drop(lease);
    Ok(entities)
}

/// The first socket issue that ends the read: a fatal one, or one about
/// this subscription. Never resolves when the channel closes, so the
/// deadline decides.
async fn refusal(
    issues: &mut broadcast::Receiver<SocketIssue>,
    subscription_id: &str,
) -> SocketIssue {
    loop {
        match issues.recv().await {
            Ok(issue)
                if issue.fatal || issue.subscription_id.as_deref() == Some(subscription_id) =>
            {
                return issue;
            }
            Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => continue,
            Err(broadcast::error::RecvError::Closed) => std::future::pending().await,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    use std::time::{Duration, Instant as StdInstant};

    use futures_util::StreamExt;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::sync::Notify;

    use super::*;

    /// Connections a test server has accepted, and seen closed.
    #[derive(Default)]
    struct Seen {
        accepted: AtomicUsize,
        closed: AtomicUsize,
    }

    impl Seen {
        fn accepted(&self) -> usize {
            self.accepted.load(Ordering::SeqCst)
        }

        fn open(&self) -> usize {
            self.accepted() - self.closed.load(Ordering::SeqCst)
        }
    }

    /// A stream server that takes subscriptions and never sends a
    /// snapshot.
    async fn stream_server() -> (String, Arc<Seen>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("ws://{}/", listener.local_addr().unwrap());
        let seen = Arc::new(Seen::default());
        let counts = Arc::clone(&seen);
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                counts.accepted.fetch_add(1, Ordering::SeqCst);
                let counts = Arc::clone(&counts);
                tokio::spawn(async move {
                    if let Ok(mut socket) = tokio_tungstenite::accept_async(stream).await {
                        while let Some(Ok(_)) = socket.next().await {}
                    }
                    counts.closed.fetch_add(1, Ordering::SeqCst);
                });
            }
        });
        (url, seen)
    }

    /// A token endpoint that mints one token, `lifetime` seconds long, and
    /// then never answers again.
    async fn token_server(lifetime: u64) -> (String, Arc<Seen>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/token", listener.local_addr().unwrap());
        let seen = Arc::new(Seen::default());
        let counts = Arc::clone(&seen);
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let first = counts.accepted.fetch_add(1, Ordering::SeqCst) == 0;
                let counts = Arc::clone(&counts);
                tokio::spawn(async move {
                    let mut buffer = [0u8; 4096];
                    let mut seen = Vec::new();
                    while !seen.windows(4).any(|bytes| bytes == b"\r\n\r\n") {
                        match stream.read(&mut buffer).await {
                            Ok(read @ 1..) => seen.extend_from_slice(&buffer[..read]),
                            _ => break,
                        }
                    }
                    if first {
                        let expires_at = std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .unwrap()
                            .as_secs()
                            + lifetime;
                        let body = format!(r#"{{"token":"t","expires_at":{expires_at}}}"#);
                        let response = format!(
                            "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                            body.len()
                        );
                        let _ = stream.write_all(response.as_bytes()).await;
                    } else {
                        // Hold the request until the client lets go of it.
                        while let Ok(1..) = stream.read(&mut buffer).await {}
                    }
                    counts.closed.fetch_add(1, Ordering::SeqCst);
                });
            }
        });
        (url, seen)
    }

    async fn within(limit: Duration, what: &str, ready: impl Fn() -> bool) {
        let since = StdInstant::now();
        while !ready() {
            assert!(since.elapsed() < limit, "{what} not within {limit:?}");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    fn alive_tasks() -> usize {
        tokio::runtime::Handle::current()
            .metrics()
            .num_alive_tasks()
    }

    /// A read whose connection waits on a token refresh that never
    /// answers: connected and subscribed, with a snapshot that never comes,
    /// until its token (4 s long) is due a refresh, which stalls. The read
    /// gives up at `deadline` (from its start), or when `cancel` is
    /// notified.
    struct StalledRefresh {
        stream: Arc<Seen>,
        tokens: Arc<Seen>,
        tasks_before: usize,
        cancel: Arc<Notify>,
        read: tokio::task::JoinHandle<Option<Result<Vec<Value>, ReadError>>>,
    }

    impl StalledRefresh {
        async fn start(deadline: Duration) -> Self {
            let (stream_url, stream) = stream_server().await;
            let (token_url, tokens) = token_server(4).await;
            let tasks_before = alive_tasks();
            let cancel = Arc::new(Notify::new());
            let read = tokio::spawn({
                let cancel = Arc::clone(&cancel);
                async move {
                    let auth = AuthConfig::default().with_token_endpoint(token_url);
                    let deadline = Instant::now() + deadline;
                    let read =
                        read_view_with(stream_url, Some(auth), "Round/list", None, None, deadline);
                    crate::cancel::unless_cancelled(cancel.notified(), read).await
                }
            });
            within(Duration::from_secs(10), "the refresh", || {
                tokens.accepted() == 2
            })
            .await;
            tokio::time::sleep(Duration::from_millis(100)).await;
            assert_eq!(stream.open(), 1, "the read's socket is open");
            assert_eq!(tokens.open(), 1, "the refresh is waiting");
            Self {
                stream,
                tokens,
                tasks_before,
                cancel,
                read,
            }
        }

        /// What the read ended with, once it has; then that the socket, the
        /// refresh's request and the connection's task all go within the
        /// bound, although the task never gets back to reading its
        /// commands.
        async fn ended(self, limit: Duration) -> Option<Result<Vec<Value>, ReadError>> {
            let output = tokio::time::timeout(limit, self.read)
                .await
                .expect("the read ends")
                .unwrap();
            let bound = Duration::from_secs(1);
            within(bound, "the socket closed", || self.stream.open() == 0).await;
            within(bound, "the refresh's request closed", || {
                self.tokens.open() == 0
            })
            .await;
            within(bound, "the connection's task gone", || {
                alive_tasks() <= self.tasks_before
            })
            .await;
            output
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_read_cancelled_during_a_stalled_token_refresh_releases_its_connections_and_task() {
        let read = StalledRefresh::start(Duration::from_secs(30)).await;
        read.cancel.notify_one();
        let output = read.ended(Duration::from_secs(1)).await;
        assert!(output.is_none(), "cancelled");
    }

    // The read's own deadline passes while the refresh stalls: the read
    // fails as timed out, and lets go of everything all the same.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_read_whose_snapshot_times_out_during_a_stalled_token_refresh_releases_its_connections_and_task(
    ) {
        let read = StalledRefresh::start(Duration::from_millis(3500)).await;
        let output = read.ended(Duration::from_secs(5)).await;
        assert!(
            matches!(
                output,
                Some(Err(ReadError::TimedOut {
                    waiting_for: "the snapshot"
                }))
            ),
            "{output:?}"
        );
    }
}
