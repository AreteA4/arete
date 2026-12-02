//! One-shot view reads: connect, subscribe, wait for the snapshot, read the
//! entities, disconnect.
//!
//! This backs the `read_view` tool, for an agent that wants the current
//! value of a view ("the current ORE round") without managing a connection
//! and a subscription across several calls. Nothing it opens outlives the
//! call: a read dropped part way (its call cancelled, or cut off by its
//! deadline) stops its connection's task at once, a token request or socket
//! write in flight included ([`ConnectionManager::abort`]).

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
    // Read to its end: the connection is closed the usual way.
    read.finish().await;
    result
}

/// The connection of one read. Dropped before [`Read::finish`], it aborts
/// the connection's task: the task only reads the closing of its command
/// channel between its steps, so a refresh of its token or a write it is
/// waiting on would otherwise keep the socket, the request and the task
/// past the read.
struct Read(Option<ConnectionManager>);

impl Read {
    fn manager(&self) -> &ConnectionManager {
        self.0
            .as_ref()
            .expect("a read's connection until it finishes")
    }

    async fn finish(mut self) {
        if let Some(manager) = self.0.take() {
            manager.disconnect().await;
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

    /// A read cancelled while its connection waits on a token refresh
    /// that never answers: the socket, the refresh's request and the
    /// connection's task all go within the bound, although the task never
    /// gets back to reading its commands.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_read_cancelled_during_a_stalled_token_refresh_releases_its_connections_and_task() {
        let (stream_url, stream) = stream_server().await;
        let (token_url, tokens) = token_server(4).await;
        let tasks_before = alive_tasks();

        let cancel = Arc::new(Notify::new());
        let read = tokio::spawn({
            let cancel = Arc::clone(&cancel);
            async move {
                let auth = AuthConfig::default().with_token_endpoint(token_url);
                let deadline = Instant::now() + Duration::from_secs(30);
                let read =
                    read_view_with(stream_url, Some(auth), "Round/list", None, None, deadline);
                crate::cancel::unless_cancelled(cancel.notified(), read).await
            }
        });
        // Connected and subscribed, waiting on a snapshot that never comes,
        // until the token is due a refresh, which stalls.
        within(Duration::from_secs(10), "the refresh", || {
            tokens.accepted() == 2
        })
        .await;
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(stream.open(), 1, "the read's socket is open");
        assert_eq!(tokens.open(), 1, "the refresh is waiting");

        cancel.notify_one();
        let bound = Duration::from_secs(1);
        let output = tokio::time::timeout(bound, read)
            .await
            .expect("the cancelled read stops")
            .unwrap();
        assert!(output.is_none());
        within(bound, "the socket closed", || stream.open() == 0).await;
        within(bound, "the refresh's request closed", || tokens.open() == 0).await;
        within(bound, "the connection's task gone", || {
            alive_tasks() <= tasks_before
        })
        .await;
    }
}
