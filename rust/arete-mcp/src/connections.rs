//! Connection registry: tracks open WebSocket connections to Arete stacks.
//!
//! Each `connect` MCP call creates a new [`ConnectionEntry`]; each `disconnect`
//! removes one. The registry is a `DashMap` so per-entry locking does not
//! contend across tools running concurrently.
//!
//! Each connection owns one [`SharedStore`] (from `arete-sdk`). The SDK applies
//! inbound protocol v2 frames directly and keeps normalized entities separate
//! from exact query membership. Subscription bookkeeping lives in
//! [`crate::subscriptions`].
//!
//! ## Subscribe/disconnect race safety
//!
//! Each entry carries a `tokio::sync::RwLock<bool>` (`alive`). The `subscribe`
//! tool acquires a read guard on it for the entire insert-sub + dispatch
//! window, after checking that the flag is still `true`. The `disconnect`
//! tool (a) acquires the write lock — waiting for any in-flight subscribe
//! read-guards to drop — then (b) flips the flag, removes the entry from the
//! DashMap so no new `get()` can find it, and only then sweeps stale
//! subscription entries. The effect is that a concurrent subscribe either
//! finishes fully (and its subscription entry is later swept) or sees
//! `!alive` and returns without inserting anything. No orphans possible.
//!
//! ## Cancellation
//!
//! A `disconnect` changes nothing until it holds the write lock, so one
//! dropped while it waits for it (cancelled, or cut off by its deadline)
//! leaves the connection open and registered, to be disconnected again.
//! From the lock on it is past its point of no return
//! ([`crate::cancel::point_of_no_return`]) and does not yield until the
//! connection is stopped and its subscriptions swept. A `subscribe` marks
//! its point just before it subscribes on the connection.

use std::sync::Arc;

use arete_sdk::{
    AreteError, AuthConfig, ConnectionConfig, ConnectionManager, ConnectionState, SharedStore,
};
use dashmap::DashMap;
use tokio::sync::RwLock;
use uuid::Uuid;

/// Opaque identifier returned to the MCP client. Hex UUID v4.
pub type ConnectionId = String;

/// One open WebSocket connection to a Arete stack.
pub struct ConnectionEntry {
    pub id: ConnectionId,
    pub url: String,
    pub manager: ConnectionManager,
    /// Per-connection cache. All subscribed views on this connection land here,
    /// keyed by view name internally. Shared with query tools via `Arc`.
    pub store: Arc<SharedStore>,
    /// Alive flag gated by a read/write lock. Subscribe takes a read guard
    /// for the full insert + dispatch window; disconnect takes the write lock
    /// to wait for in-flight subscribes before sweeping. See module docs for
    /// the full race-safety argument.
    pub alive: Arc<RwLock<bool>>,
    /// For a connection read through a sandbox: the sandbox's last refusal
    /// of a session for it.
    pub sandbox_refusal: Option<crate::sandbox::LastRefusal>,
}

impl ConnectionEntry {
    pub async fn state(&self) -> ConnectionState {
        self.manager.state().await
    }

    /// The sandbox refusal that ended this connection's reads: one that
    /// will not pass on a retry (its programs left the rules, the sandbox
    /// was paused or revoked). The connection mints no more sessions.
    pub fn ended_by_sandbox(&self) -> Option<crate::sandbox::SandboxRefusal> {
        ended_by(self.sandbox_refusal.as_ref())
    }
}

/// The permanent refusal `last` holds, if any.
pub fn ended_by(
    last: Option<&crate::sandbox::LastRefusal>,
) -> Option<crate::sandbox::SandboxRefusal> {
    last?
        .lock()
        .ok()?
        .clone()
        .filter(|refusal| !refusal.retryable())
}

/// Server-wide registry of open connections.
#[derive(Clone, Default)]
pub struct ConnectionRegistry {
    inner: Arc<DashMap<ConnectionId, Arc<ConnectionEntry>>>,
}

impl ConnectionRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Open a new connection. `api_key` (publishable, secret or agent key) is
    /// sent to the token endpoint when present; absent means the stack must be
    /// public.
    pub async fn connect(
        &self,
        url: String,
        api_key: Option<String>,
    ) -> Result<ConnectionId, AreteError> {
        self.connect_with(
            url,
            api_key.map(|key| AuthConfig::default().with_api_key(key)),
            None,
        )
        .await
    }

    /// Open a new connection with `auth` (none: the stack must be public).
    /// `sandbox_refusal` is where a sandbox's session refusals land, for a
    /// connection read through one.
    pub async fn connect_with(
        &self,
        url: String,
        auth: Option<AuthConfig>,
        sandbox_refusal: Option<crate::sandbox::LastRefusal>,
    ) -> Result<ConnectionId, AreteError> {
        let config = ConnectionConfig {
            auth,
            ..ConnectionConfig::default()
        };

        // TODO: SDK's StoreConfig defaults to 10k entries/view.
        // Revisit per-subscription overrides once we have real agent usage data.
        let store = SharedStore::new();
        let manager = ConnectionManager::new(url.clone(), config, store.clone()).await?;
        let store = Arc::new(store);

        let id = Uuid::new_v4().simple().to_string();
        let entry = Arc::new(ConnectionEntry {
            id: id.clone(),
            url,
            manager,
            store,
            alive: Arc::new(RwLock::new(true)),
            sandbox_refusal,
        });
        self.inner.insert(id.clone(), entry);
        Ok(id)
    }

    /// Look up a connection by id.
    pub fn get(&self, id: &str) -> Option<Arc<ConnectionEntry>> {
        self.inner.get(id).map(|e| e.clone())
    }

    /// Disconnect and remove a connection. Returns the dropped entry if the
    /// id was present (and not disconnected meanwhile). The caller (MCP `disconnect` tool) is responsible for
    /// sweeping `SubscriptionRegistry` for this connection, which must happen
    /// **after** the `alive` write lock is acquired to wait out any in-flight
    /// `subscribe` calls — see the module-level race-safety note.
    pub async fn disconnect(&self, id: &str) -> Option<Arc<ConnectionEntry>> {
        let entry = self.get(id)?;

        // Step 1: acquire the write lock. This blocks until every in-flight
        // subscribe holding a read guard has released. Nothing has changed
        // yet, so a call dropped while it waits here leaves the connection
        // as it was.
        let mut alive = entry.alive.write().await;
        if !*alive {
            // Another disconnect got here first.
            return None;
        }

        // Step 2: from here the call changes the connection, and runs to its
        // end without yielding. Set alive=false (any subscribe that wakes up
        // next will see it and bail), then remove the entry from the map so
        // no new `get()` can find it.
        crate::cancel::point_of_no_return();
        *alive = false;
        self.inner.remove(id);
        drop(alive);

        // Step 3: stop the underlying WebSocket (this only queues the
        // command). We still return the Arc so the caller can delay
        // destruction until after the subscription sweep.
        entry.manager.disconnect().await;
        Some(entry)
    }

    /// Snapshot of all open connections for `list_connections`.
    pub fn list(&self) -> Vec<Arc<ConnectionEntry>> {
        self.inner.iter().map(|e| e.value().clone()).collect()
    }
}

#[cfg(test)]
mod tests {
    //! Tests for the race-safety contract between `subscribe` and `disconnect`.
    //!
    //! We can't construct a real `ConnectionEntry` in a unit test because
    //! `ConnectionManager` has no public constructor and opens a WebSocket.
    //! Instead these tests exercise the `alive` flag protocol directly —
    //! that's the entire mechanism the `subscribe`/`disconnect` handlers in
    //! `main.rs` rely on for ordering. If someone removes the locking or
    //! reorders the steps in `disconnect`, these tests break.
    use std::sync::Arc;
    use std::time::Duration;
    use tokio::sync::RwLock;

    /// Simulates: subscribe holds a read guard, disconnect tries to write,
    /// and we verify disconnect waits until subscribe releases.
    #[tokio::test]
    async fn disconnect_waits_for_in_flight_subscribe() {
        let alive: Arc<RwLock<bool>> = Arc::new(RwLock::new(true));

        // Subscribe: acquire read guard, then "dispatch" for a bit, then drop.
        let sub_alive = alive.clone();
        let subscribe = tokio::spawn(async move {
            let guard = sub_alive.read().await;
            assert!(*guard, "subscribe should see alive=true");
            tokio::time::sleep(Duration::from_millis(100)).await;
            drop(guard);
        });

        // Give subscribe a moment to grab the read guard.
        tokio::time::sleep(Duration::from_millis(10)).await;

        // Disconnect: try to acquire write lock. Should block on subscribe's
        // read guard until it's released.
        let disc_alive = alive.clone();
        let disconnect_start = std::time::Instant::now();
        let disconnect = tokio::spawn(async move {
            let mut guard = disc_alive.write().await;
            *guard = false;
        });

        subscribe.await.unwrap();
        disconnect.await.unwrap();

        // Disconnect must have waited for subscribe — at least ~80ms of the
        // 100ms sleep. Using real time so no tokio test-util feature needed.
        let elapsed = disconnect_start.elapsed();
        assert!(
            elapsed >= Duration::from_millis(80),
            "disconnect finished in {elapsed:?}, should have waited for subscribe's ~100ms read hold"
        );

        // After disconnect, alive must be false.
        assert!(!*alive.read().await);
    }

    /// Simulates: disconnect wins the write lock first, subscribe then tries
    /// to take the read guard and MUST see alive=false before inserting.
    #[tokio::test]
    async fn subscribe_sees_alive_false_after_disconnect_wins_race() {
        let alive: Arc<RwLock<bool>> = Arc::new(RwLock::new(true));

        // Disconnect runs first synchronously — flips the flag.
        {
            let mut guard = alive.write().await;
            *guard = false;
        }

        // Subscribe now takes its read guard and must see alive=false.
        let guard = alive.read().await;
        assert!(
            !*guard,
            "subscribe must see alive=false so it can bail before inserting an orphan"
        );
    }

    /// Many concurrent subscribes + one disconnect: every subscribe that
    /// observed alive=true must have completed its "insert + dispatch" work
    /// before disconnect returns. Uses a shared counter to detect violations.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn disconnect_observes_all_inflight_subscribes() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let alive = Arc::new(RwLock::new(true));
        let inflight = Arc::new(AtomicUsize::new(0));
        let completed = Arc::new(AtomicUsize::new(0));

        // Spawn 20 subscribes that each hold the read guard briefly.
        let mut subs = Vec::new();
        for _ in 0..20 {
            let a = alive.clone();
            let inf = inflight.clone();
            let com = completed.clone();
            subs.push(tokio::spawn(async move {
                let guard = a.read().await;
                if !*guard {
                    return; // lost the race, correctly bailing out
                }
                inf.fetch_add(1, Ordering::SeqCst);
                // Simulate some work inside the critical section.
                tokio::time::sleep(Duration::from_millis(20)).await;
                com.fetch_add(1, Ordering::SeqCst);
                drop(guard);
            }));
        }

        // Let some subscribes start.
        tokio::time::sleep(Duration::from_millis(5)).await;

        // Disconnect: take write lock, flip flag. Must wait for every
        // subscribe that already grabbed a read guard.
        {
            let mut guard = alive.write().await;
            *guard = false;
        }

        // After disconnect's write lock, every subscribe that incremented
        // inflight must also have incremented completed (i.e. no subscribe
        // is still mid-critical-section once disconnect returns).
        let inf_count = inflight.load(Ordering::SeqCst);
        let com_count = completed.load(Ordering::SeqCst);
        assert_eq!(
            inf_count, com_count,
            "disconnect returned with {inf_count} in-flight subscribes but only {com_count} completed"
        );

        // Drain any subscribes that ran after the flag flip.
        for s in subs {
            s.await.unwrap();
        }
    }

    /// A real connection, to a loopback WebSocket server that counts the
    /// sockets it has seen closed.
    mod cancel {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;
        use std::time::Duration;

        use futures_util::StreamExt;
        use tokio::sync::Notify;

        use super::super::ConnectionRegistry;

        async fn stream_server() -> (String, Arc<AtomicUsize>) {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("ws://{}/", listener.local_addr().unwrap());
            let closed = Arc::new(AtomicUsize::new(0));
            let counted = Arc::clone(&closed);
            tokio::spawn(async move {
                while let Ok((stream, _)) = listener.accept().await {
                    let closed = Arc::clone(&counted);
                    tokio::spawn(async move {
                        if let Ok(mut socket) = tokio_tungstenite::accept_async(stream).await {
                            while let Some(Ok(_)) = socket.next().await {}
                        }
                        closed.fetch_add(1, Ordering::SeqCst);
                    });
                }
            });
            (url, closed)
        }

        /// A `disconnect` cancelled while it waits for an in-flight
        /// subscribe changes nothing: the connection stays open and
        /// registered, and a later `disconnect` closes it.
        #[tokio::test]
        async fn a_disconnect_cancelled_while_it_waits_on_the_lock_leaves_the_connection_whole() {
            let (url, closed) = stream_server().await;
            let registry = ConnectionRegistry::new();
            let id = registry.connect_with(url, None, None).await.unwrap();
            let entry = registry.get(&id).unwrap();
            let subscribing = entry.alive.read().await;

            let cancel = Arc::new(Notify::new());
            let disconnect = tokio::spawn({
                let (registry, id, cancel) = (registry.clone(), id.clone(), Arc::clone(&cancel));
                async move {
                    let call = registry.disconnect(&id);
                    crate::cancel::unless_cancelled(cancel.notified(), call).await
                }
            });
            tokio::time::sleep(Duration::from_millis(100)).await;
            assert!(!disconnect.is_finished(), "disconnect waits on the lock");
            cancel.notify_one();
            let output = tokio::time::timeout(Duration::from_secs(1), disconnect)
                .await
                .expect("the cancelled disconnect stops at once")
                .unwrap();
            assert!(output.is_none());
            drop(subscribing);

            assert!(registry.get(&id).is_some(), "still registered");
            assert!(*entry.alive.read().await, "still alive");
            tokio::time::sleep(Duration::from_millis(100)).await;
            assert_eq!(closed.load(Ordering::SeqCst), 0, "the socket is still open");

            assert!(registry.disconnect(&id).await.is_some());
            assert!(registry.get(&id).is_none());
            assert!(!*entry.alive.read().await);
            for _ in 0..100 {
                if closed.load(Ordering::SeqCst) == 1 {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            assert_eq!(closed.load(Ordering::SeqCst), 1, "the socket closes");
            assert!(registry.disconnect(&id).await.is_none());
        }
    }
}
