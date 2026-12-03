use crate::auth::{
    build_websocket_url, hosted_auth_required_error, parse_jwt_expiry, token_is_expiring_since,
    token_refresh_delay_since, AuthConfig, AuthToken, ResolvedAuthStrategy, TokenEndpointRequest,
    TokenEndpointResponse, TokenTransport, MIN_REFRESH_DELAY_SECONDS,
};
use crate::config::ConnectionConfig;
use crate::error::{AreteError, SocketIssue};
use crate::frame::{parse_server_message, ProtocolErrorFrame, ServerMessage};
use crate::store::SharedStore;
use crate::subscription::{
    ClientMessage, SnapshotOptions, Subscription, SubscriptionQuery, SubscriptionRegistry,
    Unsubscription,
};
use futures_util::{SinkExt, StreamExt};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap};
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::sync::{broadcast, mpsc, oneshot, RwLock};
use tokio::time::{sleep, Sleep};
use tokio_tungstenite::{
    connect_async,
    tungstenite::{
        client::IntoClientRequest,
        http::{HeaderName, HeaderValue},
        Message,
    },
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnectionState {
    Disconnected,
    Connecting,
    Connected,
    Reconnecting { attempt: u32 },
    Error,
}

pub enum ConnectionCommand {
    Subscribe(Subscription),
    Release(String),
    Unsubscribe(Unsubscription),
    Disconnect,
}

#[derive(Debug, serde::Deserialize)]
struct RefreshAuthResponseMessage {
    success: bool,
    error: Option<String>,
    expires_at: Option<u64>,
}

#[derive(Debug, Clone, Default)]
pub struct SubscriptionOptions {
    pub partition: Option<String>,
    pub filters: BTreeMap<String, Value>,
    pub take: Option<usize>,
    pub skip: Option<usize>,
    pub with_snapshot: Option<bool>,
    pub after: Option<String>,
    pub snapshot_limit: Option<usize>,
}

struct ConnectionManagerInner {
    #[allow(dead_code)]
    url: String,
    state: Arc<RwLock<ConnectionState>>,
    subscriptions: Arc<RwLock<SubscriptionRegistry>>,
    #[allow(dead_code)]
    config: ConnectionConfig,
    command_tx: mpsc::UnboundedSender<ConnectionCommand>,
    last_error: Arc<RwLock<Option<Arc<AreteError>>>>,
    last_socket_issue: Arc<RwLock<Option<SocketIssue>>>,
    socket_issue_tx: broadcast::Sender<SocketIssue>,
    store: SharedStore,
    /// HTTP-only mode: no socket is ever opened and subscription acquisition
    /// fails with [`AreteError::WebSocketDisabled`].
    disabled: bool,
    /// Why a disabled manager has no socket, when it is not HTTP-only: a
    /// dev environment refused the stack.
    refused: Option<AreteError>,
    /// The connection task, for [`ConnectionManager::abort`]; none for a
    /// disabled manager.
    task: Option<tokio::task::AbortHandle>,
}

#[derive(Clone)]
pub struct ConnectionManager {
    inner: Arc<ConnectionManagerInner>,
}

pub struct SubscriptionLease {
    subscription_id: String,
    command_tx: mpsc::UnboundedSender<ConnectionCommand>,
    released: bool,
}

impl SubscriptionLease {
    pub fn subscription_id(&self) -> &str {
        &self.subscription_id
    }

    pub fn release(mut self) {
        self.release_inner();
    }

    fn release_inner(&mut self) {
        if self.released {
            return;
        }
        self.released = true;
        if let Err(error) = self
            .command_tx
            .send(ConnectionCommand::Release(self.subscription_id.clone()))
        {
            tracing::warn!(
                subscription_id = %self.subscription_id,
                %error,
                "failed to queue protocol v2 unsubscribe"
            );
        }
    }
}

impl Drop for SubscriptionLease {
    fn drop(&mut self) {
        self.release_inner();
    }
}

impl ConnectionManager {
    /// Open a managed connection with exactly the auth in `config`.
    ///
    /// Key fields are checked as in the client builder (a publishable key as
    /// `secret_key`, or both keys set, fails with
    /// [`AreteError::InvalidConfig`]), but `ARETE_API_KEY` is not read: this
    /// low-level constructor leaves credential lookup to its caller. Use the
    /// client builder for the environment fallback.
    pub async fn new(
        url: String,
        config: ConnectionConfig,
        store: SharedStore,
    ) -> Result<Self, AreteError> {
        crate::auth::validate_auth_config(config.auth.as_ref())?;
        let (command_tx, command_rx) = mpsc::unbounded_channel();
        let (initial_connect_tx, initial_connect_rx) = oneshot::channel();
        let state = Arc::new(RwLock::new(ConnectionState::Disconnected));
        let subscriptions = Arc::new(RwLock::new(SubscriptionRegistry::new()));
        let last_error = Arc::new(RwLock::new(None));
        let last_socket_issue = Arc::new(RwLock::new(None));
        let (socket_issue_tx, _) = broadcast::channel(100);

        let mut inner = ConnectionManagerInner {
            url: url.clone(),
            state: state.clone(),
            subscriptions: subscriptions.clone(),
            config: config.clone(),
            command_tx,
            last_error: last_error.clone(),
            last_socket_issue: last_socket_issue.clone(),
            socket_issue_tx: socket_issue_tx.clone(),
            store: store.clone(),
            disabled: false,
            refused: None,
            task: None,
        };

        let task = spawn_connection_loop(
            url,
            state,
            subscriptions,
            config,
            store,
            command_rx,
            last_error,
            last_socket_issue,
            socket_issue_tx,
            initial_connect_tx,
        );
        // A caller that stops waiting for the first connection leaves no
        // manager to stop the task with, so the task is stopped here.
        let mut unclaimed = AbortOnDrop(Some(task.clone()));
        inner.task = Some(task);

        let manager = Self {
            inner: Arc::new(inner),
        };

        let connected = initial_connect_rx.await;
        unclaimed.0 = None;
        match connected {
            Ok(Ok(())) => Ok(manager),
            Ok(Err(error)) => Err(error),
            Err(_) => Err(AreteError::ConnectionFailed(
                "Connection task ended before initial connect completed".to_string(),
            )),
        }
    }

    /// Construct a manager for HTTP-only clients (`Transport::Http`).
    ///
    /// No connection task is spawned and no socket is ever opened. Any
    /// attempt to acquire a subscription fails fast with
    /// [`AreteError::WebSocketDisabled`] (recorded as the manager's last
    /// error), so view streams terminate instead of hanging. This is the
    /// least invasive HTTP-only construction path: the rest of the client
    /// (store, views wiring) is built exactly as in WebSocket mode.
    pub fn new_disabled(config: ConnectionConfig, store: SharedStore) -> Self {
        let (command_tx, _command_rx) = mpsc::unbounded_channel();
        let (socket_issue_tx, _) = broadcast::channel(1);
        Self {
            inner: Arc::new(ConnectionManagerInner {
                url: String::new(),
                state: Arc::new(RwLock::new(ConnectionState::Disconnected)),
                subscriptions: Arc::new(RwLock::new(SubscriptionRegistry::new())),
                config,
                command_tx,
                last_error: Arc::new(RwLock::new(None)),
                last_socket_issue: Arc::new(RwLock::new(None)),
                socket_issue_tx,
                store,
                disabled: true,
                refused: None,
                task: None,
            }),
        }
    }

    /// A manager with no socket because a dev environment refused the
    /// stack: every subscription fails with `refusal`, and the rest of the
    /// client keeps working.
    pub(crate) fn new_refused(
        config: ConnectionConfig,
        store: SharedStore,
        refusal: AreteError,
    ) -> Self {
        let manager = Self::new_disabled(config, store);
        let mut inner = Arc::try_unwrap(manager.inner)
            .unwrap_or_else(|_| unreachable!("a new manager has one owner"));
        inner.refused = Some(refusal);
        Self {
            inner: Arc::new(inner),
        }
    }

    /// Whether this manager was constructed HTTP-only (no socket).
    pub fn is_disabled(&self) -> bool {
        self.inner.disabled
    }

    async fn reject_when_disabled(&self) -> Result<(), AreteError> {
        if !self.inner.disabled {
            return Ok(());
        }
        let error = self
            .inner
            .refused
            .clone()
            .unwrap_or(AreteError::WebSocketDisabled);
        set_last_error(&self.inner.last_error, error.clone()).await;
        Err(error)
    }

    pub async fn state(&self) -> ConnectionState {
        *self.inner.state.read().await
    }

    pub async fn last_error(&self) -> Option<Arc<AreteError>> {
        self.inner.last_error.read().await.clone()
    }

    pub async fn last_socket_issue(&self) -> Option<SocketIssue> {
        self.inner.last_socket_issue.read().await.clone()
    }

    pub fn subscribe_socket_issues(&self) -> broadcast::Receiver<SocketIssue> {
        self.inner.socket_issue_tx.subscribe()
    }

    pub async fn ensure_subscription(
        &self,
        view: &str,
        key: Option<&str>,
    ) -> Result<SubscriptionLease, AreteError> {
        self.ensure_subscription_with_opts(view, key, SubscriptionOptions::default())
            .await
    }

    pub async fn ensure_subscription_with_opts(
        &self,
        view: &str,
        key: Option<&str>,
        opts: SubscriptionOptions,
    ) -> Result<SubscriptionLease, AreteError> {
        let mut query = SubscriptionQuery::new(view);
        query.key = key.map(str::to_string);
        query.partition = opts.partition;
        query.filters = opts.filters;
        query.take = opts.take;
        query.skip = opts.skip;
        query.after = opts.after;
        query.snapshot_limit = opts.snapshot_limit;
        self.acquire_query(
            query,
            SnapshotOptions {
                enabled: opts.with_snapshot.unwrap_or(true),
            },
        )
        .await
    }

    pub async fn acquire_query(
        &self,
        query: SubscriptionQuery,
        snapshot: SnapshotOptions,
    ) -> Result<SubscriptionLease, AreteError> {
        self.reject_when_disabled().await?;
        let (subscription, is_new) = self
            .inner
            .subscriptions
            .write()
            .await
            .acquire(query, snapshot)?;
        self.finish_acquire(subscription, is_new).await
    }

    pub async fn subscribe(
        &self,
        subscription: Subscription,
    ) -> Result<SubscriptionLease, AreteError> {
        self.reject_when_disabled().await?;
        let (subscription, is_new) = self
            .inner
            .subscriptions
            .write()
            .await
            .acquire_explicit(subscription)?;
        self.finish_acquire(subscription, is_new).await
    }

    async fn finish_acquire(
        &self,
        subscription: Subscription,
        is_new: bool,
    ) -> Result<SubscriptionLease, AreteError> {
        if is_new {
            if let Err(error) = self
                .inner
                .store
                .register_subscription(
                    &subscription.subscription_id,
                    subscription.query.clone(),
                    subscription.snapshot.enabled,
                )
                .await
            {
                self.inner
                    .subscriptions
                    .write()
                    .await
                    .remove(&subscription.subscription_id);
                return Err(error);
            }
            if let Err(error) = self
                .inner
                .command_tx
                .send(ConnectionCommand::Subscribe(subscription.clone()))
            {
                self.inner
                    .subscriptions
                    .write()
                    .await
                    .remove(&subscription.subscription_id);
                self.inner
                    .store
                    .unregister_subscription(&subscription.subscription_id)
                    .await;
                return Err(AreteError::ChannelError(error.to_string()));
            }
        }
        Ok(SubscriptionLease {
            subscription_id: subscription.subscription_id,
            command_tx: self.inner.command_tx.clone(),
            released: false,
        })
    }

    pub async fn unsubscribe(&self, unsubscription: Unsubscription) -> Result<(), AreteError> {
        unsubscription.validate()?;
        self.inner
            .command_tx
            .send(ConnectionCommand::Unsubscribe(unsubscription))
            .map_err(|error| AreteError::ChannelError(error.to_string()))
    }

    /// Stop the connection at once, wherever its task is: a token request
    /// or a socket write it is waiting on is dropped with it, and the socket
    /// is closed without a close frame. Unlike [`Self::disconnect`], which
    /// the task acts on the next time it reads its commands, this does not
    /// wait for the task to get there. Leases on the connection get no more
    /// updates.
    pub fn abort(&self) {
        if let Some(task) = &self.inner.task {
            task.abort();
        }
    }

    pub async fn disconnect(&self) {
        let _ = self.inner.command_tx.send(ConnectionCommand::Disconnect);
    }
}

struct RuntimeAuthState {
    websocket_url: String,
    config: Option<AuthConfig>,
    handshake_headers: HashMap<String, String>,
    current_token: Option<String>,
    token_expiry: Option<u64>,
    /// When the current token was obtained, so a short-lived one is
    /// refreshed halfway through its life.
    token_issued_at: Option<u64>,
    http_client: reqwest::Client,
}

impl RuntimeAuthState {
    fn new(
        websocket_url: String,
        config: Option<AuthConfig>,
        handshake_headers: HashMap<String, String>,
    ) -> Self {
        Self {
            websocket_url,
            config,
            handshake_headers,
            current_token: None,
            token_expiry: None,
            token_issued_at: None,
            http_client: reqwest::Client::new(),
        }
    }

    fn token_transport(&self) -> TokenTransport {
        self.config
            .as_ref()
            .map(|config| config.token_transport)
            .unwrap_or_default()
    }

    fn has_refreshable_auth(&self) -> bool {
        self.config
            .as_ref()
            .is_some_and(|config| config.has_refreshable_auth(&self.websocket_url))
    }

    fn clear_cached_token(&mut self) {
        self.current_token = None;
        self.token_expiry = None;
        self.token_issued_at = None;
    }

    fn refresh_timer(&self) -> Option<Pin<Box<Sleep>>> {
        let delay = token_refresh_delay_since(
            self.token_expiry,
            self.token_issued_at,
            current_unix_timestamp(),
        )?;
        Some(Box::pin(sleep(Duration::from_secs(delay))))
    }

    async fn resolve_token(&mut self, force_refresh: bool) -> Result<Option<String>, AreteError> {
        if !force_refresh {
            if let Some(token) = self.current_token.clone() {
                if !token_is_expiring_since(
                    self.token_expiry,
                    self.token_issued_at,
                    current_unix_timestamp(),
                ) {
                    return Ok(Some(token));
                }
            }
        }

        let Some(config) = self.config.as_ref() else {
            if crate::auth::is_hosted_arete_websocket_url(&self.websocket_url) {
                return Err(hosted_auth_required_error());
            }
            return Ok(None);
        };

        let strategy = config.resolve_strategy(&self.websocket_url);
        match strategy {
            ResolvedAuthStrategy::None => {
                if crate::auth::is_hosted_arete_websocket_url(&self.websocket_url) {
                    Err(hosted_auth_required_error())
                } else {
                    Ok(None)
                }
            }
            ResolvedAuthStrategy::StaticToken(token) => {
                self.set_token(AuthToken::new(token)).map(Some)
            }
            ResolvedAuthStrategy::TokenProvider(provider) => {
                let token = provider().await?;
                self.set_token(token).map(Some)
            }
            ResolvedAuthStrategy::TokenEndpoint(endpoint) => {
                let token = self.fetch_token_from_endpoint(&endpoint).await?;
                self.set_token(token).map(Some)
            }
        }
    }

    fn set_token(&mut self, token: AuthToken) -> Result<String, AreteError> {
        let token_value = token.token.trim().to_string();
        if token_value.is_empty() {
            return Err(AreteError::WebSocket {
                message: "Authentication provider returned an empty token".to_string(),
                code: None,
            });
        }

        let expires_at = token.expires_at.or_else(|| parse_jwt_expiry(&token_value));
        let now = current_unix_timestamp();
        if expires_at.is_some() && token_is_expiring_since(expires_at, Some(now), now) {
            return Err(AreteError::WebSocket {
                message: "Authentication token is expired".to_string(),
                code: Some(crate::error::AuthErrorCode::TokenExpired),
            });
        }

        self.current_token = Some(token_value.clone());
        self.token_expiry = expires_at;
        self.token_issued_at = Some(now);
        Ok(token_value)
    }

    async fn fetch_token_from_endpoint(
        &self,
        token_endpoint: &str,
    ) -> Result<AuthToken, AreteError> {
        let release = self
            .config
            .as_ref()
            .and_then(|config| config.stack_release.as_ref());
        let mut request = self.http_client.post(token_endpoint).json(
            &TokenEndpointRequest::new(&self.websocket_url, release).in_environment(
                self.config
                    .as_ref()
                    .and_then(|config| config.dev_environment.as_deref()),
            ),
        );

        if let Some(config) = self.config.as_ref() {
            // Fails, before anything is sent, when an account credential
            // would go to an untrusted origin.
            if let Some(api_key) = config.api_key_for(token_endpoint)? {
                request = request.header("Authorization", format!("Bearer {}", api_key));
            }

            for (key, value) in &config.token_endpoint_headers {
                request = request.header(key, value);
            }
        }

        let response = request.send().await.map_err(|error| {
            AreteError::ConnectionFailed(format!("Token endpoint request failed: {error}"))
        })?;
        let status = response.status();
        let header_code = response
            .headers()
            .get("X-Error-Code")
            .and_then(|value| value.to_str().ok())
            .map(str::to_string);
        let fallback_message = status.canonical_reason().map(str::to_string);
        let retry_after = response
            .headers()
            .get("Retry-After")
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.parse::<u64>().ok());
        let body = response.bytes().await.map_err(|error| {
            AreteError::ConnectionFailed(format!("Failed to read token endpoint response: {error}"))
        })?;

        if !status.is_success() {
            if let Some(refusal) = crate::dev_environment::refusal_error(
                status.as_u16(),
                header_code.as_deref(),
                body.as_ref(),
            ) {
                return Err(refusal);
            }
            return Err(AreteError::from_auth_response(
                status.as_u16(),
                header_code.as_deref(),
                Some(body.as_ref()),
                fallback_message.as_deref(),
                retry_after,
            ));
        }

        let response: TokenEndpointResponse = serde_json::from_slice(body.as_ref())?;
        let token = response.into_auth_token();
        if token.token.trim().is_empty() {
            return Err(AreteError::WebSocket {
                message: "Token endpoint did not return a token".to_string(),
                code: None,
            });
        }

        Ok(token)
    }

    fn build_request(
        &self,
        token: Option<&str>,
    ) -> Result<tokio_tungstenite::tungstenite::http::Request<()>, AreteError> {
        let url = build_websocket_url(&self.websocket_url, token, self.token_transport())?;
        let mut request = url
            .into_client_request()
            .map_err(|error| AreteError::ConnectionFailed(error.to_string()))?;

        // Apply user-supplied handshake headers first. The SDK-managed
        // Authorization header (Bearer transport, below) overwrites any
        // user-provided `authorization` to keep auth state consistent.
        for (key, value) in &self.handshake_headers {
            let header_name = HeaderName::from_bytes(key.as_bytes())
                .map_err(|error| AreteError::ConnectionFailed(error.to_string()))?;
            let header_value = HeaderValue::from_str(value)
                .map_err(|error| AreteError::ConnectionFailed(error.to_string()))?;
            request.headers_mut().insert(header_name, header_value);
        }

        if self.token_transport() == TokenTransport::Bearer {
            if let Some(token) = token {
                let header_value = HeaderValue::from_str(&format!("Bearer {token}"))
                    .map_err(|error| AreteError::ConnectionFailed(error.to_string()))?;
                request.headers_mut().insert("Authorization", header_value);
            }
        }

        // Auto-forward Origin from token_endpoint_headers when no explicit
        // handshake Origin was set. Browsers add Origin automatically; for
        // origin-bound publishable keys, Rust clients otherwise have to set
        // the same Origin twice (mint + upgrade). HTTP header names are
        // case-insensitive on the wire, so match the user's key regardless
        // of its capitalisation.
        if !request.headers().contains_key("origin") {
            if let Some(origin) = self.config.as_ref().and_then(|c| {
                c.token_endpoint_headers
                    .iter()
                    .find(|(k, _)| k.eq_ignore_ascii_case("origin"))
                    .map(|(_, v)| v.as_str())
            }) {
                let header_value = HeaderValue::from_str(origin)
                    .map_err(|error| AreteError::ConnectionFailed(error.to_string()))?;
                request.headers_mut().insert("Origin", header_value);
            }
        }

        Ok(request)
    }
}

#[allow(clippy::too_many_arguments)]
fn spawn_connection_loop(
    url: String,
    state: Arc<RwLock<ConnectionState>>,
    subscriptions: Arc<RwLock<SubscriptionRegistry>>,
    config: ConnectionConfig,
    store: SharedStore,
    mut command_rx: mpsc::UnboundedReceiver<ConnectionCommand>,
    last_error: Arc<RwLock<Option<Arc<AreteError>>>>,
    last_socket_issue: Arc<RwLock<Option<SocketIssue>>>,
    socket_issue_tx: broadcast::Sender<SocketIssue>,
    initial_connect_tx: oneshot::Sender<Result<(), AreteError>>,
) -> tokio::task::AbortHandle {
    let task = tokio::spawn(async move {
        let mut auth_state = RuntimeAuthState::new(
            url.clone(),
            config.auth.clone(),
            config.handshake_headers.clone(),
        );
        let mut reconnect_attempt: u32 = 0;
        let mut should_run = true;
        let mut initial_connect_tx = Some(initial_connect_tx);
        let mut force_token_refresh = false;
        let mut immediate_reconnect = false;

        while should_run {
            *state.write().await = ConnectionState::Connecting;

            // A caller that stops waiting for the first connection (a dropped
            // or timed-out `ConnectionManager::new`) abandons it: nothing can
            // use the manager, so the task stops instead of finishing a
            // stalled token request or handshake.
            let Some(resolved) = until_abandoned(
                &mut initial_connect_tx,
                auth_state.resolve_token(force_token_refresh),
            )
            .await
            else {
                break;
            };
            let token = match resolved {
                Ok(token) => {
                    force_token_refresh = false;
                    token
                }
                Err(error) => {
                    set_last_error(&last_error, error.clone()).await;
                    *state.write().await = ConnectionState::Error;
                    report_initial_failure(&mut initial_connect_tx, error);
                    break;
                }
            };

            let request = match auth_state.build_request(token.as_deref()) {
                Ok(request) => request,
                Err(error) => {
                    set_last_error(&last_error, error.clone()).await;
                    *state.write().await = ConnectionState::Error;
                    report_initial_failure(&mut initial_connect_tx, error);
                    break;
                }
            };

            let Some(connected) =
                until_abandoned(&mut initial_connect_tx, connect_async(request)).await
            else {
                break;
            };
            match connected {
                Ok((ws, _)) => {
                    clear_last_error(&last_error).await;
                    *last_socket_issue.write().await = None;
                    *state.write().await = ConnectionState::Connected;
                    reconnect_attempt = 0;
                    immediate_reconnect = false;
                    report_initial_success(&mut initial_connect_tx);

                    let (mut ws_tx, mut ws_rx) = ws.split();
                    let subs = subscriptions.read().await.all();
                    for mut sub in subs {
                        // Replay from where delivery stopped instead of the
                        // `after` the consumer originally asked for, which
                        // would duplicate everything already seen (or, with no
                        // `after`, silently start at the live tail).
                        //
                        // Only the wire frame carries the cursor: the registry
                        // keeps the requested query, whose canonical identity
                        // is the dedup/refcount key for every stream sharing
                        // this subscription. Moving `after` there would rename
                        // the subscription on every reconnect.
                        if let Some(cursor) = store.resume_cursor(&sub.subscription_id).await {
                            sub.query.after = Some(cursor);
                        }
                        store.begin_refresh(&sub.subscription_id).await;
                        let client_msg = ClientMessage::Subscribe(sub);
                        if let Ok(msg) = serde_json::to_string(&client_msg) {
                            let _ = ws_tx.send(Message::Text(msg.into())).await;
                        }
                    }

                    let ping_interval = config.ping_interval;
                    let mut ping_timer = tokio::time::interval(ping_interval);
                    let mut refresh_timer = auth_state.refresh_timer();

                    loop {
                        tokio::select! {
                            msg = ws_rx.next() => {
                                match msg {
                                    Some(Ok(Message::Binary(bytes))) => {
                                        match process_server_payload(&bytes, &store).await {
                                            Ok(Some(issue)) => {
                                                record_socket_issue(&last_socket_issue, &socket_issue_tx, issue.clone()).await;
                                                let error = AreteError::from_socket_issue(issue);
                                                let is_fatal = error.socket_issue().is_some_and(|issue| issue.fatal);
                                                set_last_error(&last_error, error).await;
                                                if is_fatal {
                                                    break;
                                                }
                                            }
                                            Ok(None) => {}
                                            Err(error) => {
                                                set_last_error(&last_error, error).await;
                                                break;
                                            }
                                        }
                                    }
                                    Some(Ok(Message::Text(text))) => {
                                        if let Some(refresh_response) = parse_refresh_auth_response(&text) {
                                            if refresh_response.success {
                                                if let Some(expires_at) = refresh_response.expires_at {
                                                    auth_state.token_expiry = Some(expires_at);
                                                    auth_state.token_issued_at = Some(current_unix_timestamp());
                                                }
                                                refresh_timer = auth_state.refresh_timer();
                                            } else {
                                                let error = refresh_response_error(refresh_response);
                                                if error.should_refresh_token() && auth_state.has_refreshable_auth() {
                                                    auth_state.clear_cached_token();
                                                    force_token_refresh = true;
                                                }
                                                immediate_reconnect = true;
                                                set_last_error(&last_error, error).await;
                                                break;
                                            }
                                        } else {
                                            match process_server_payload(text.as_bytes(), &store).await {
                                                Ok(Some(issue)) => {
                                                    record_socket_issue(&last_socket_issue, &socket_issue_tx, issue.clone()).await;
                                                    let error = AreteError::from_socket_issue(issue);
                                                    if error.should_refresh_token() && auth_state.has_refreshable_auth() {
                                                        auth_state.clear_cached_token();
                                                        force_token_refresh = true;
                                                        immediate_reconnect = true;
                                                    }
                                                    let is_fatal = error.socket_issue().is_some_and(|issue| issue.fatal);
                                                    set_last_error(&last_error, error).await;
                                                    if is_fatal {
                                                        break;
                                                    }
                                                }
                                                Ok(None) => {}
                                                Err(error) => {
                                                    set_last_error(&last_error, error).await;
                                                    break;
                                                }
                                            }
                                        }
                                    }
                                    Some(Ok(Message::Ping(payload))) => {
                                        let _ = ws_tx.send(Message::Pong(payload)).await;
                                    }
                                    Some(Ok(Message::Close(frame))) => {
                                        if let Some(frame) = frame.as_ref() {
                                            let reason = frame.reason.to_string();
                                            if let Some(error) = AreteError::from_close_reason(&reason) {
                                                if error.should_refresh_token() && auth_state.has_refreshable_auth() {
                                                    auth_state.clear_cached_token();
                                                    force_token_refresh = true;
                                                    immediate_reconnect = true;
                                                }
                                                set_last_error(&last_error, error).await;
                                            }
                                        }
                                        break;
                                    }
                                    Some(Err(error)) => {
                                        let parsed_error = AreteError::from_tungstenite(error);
                                        if parsed_error.should_refresh_token() && auth_state.has_refreshable_auth() {
                                            auth_state.clear_cached_token();
                                            force_token_refresh = true;
                                            immediate_reconnect = true;
                                        }
                                        set_last_error(&last_error, parsed_error).await;
                                        break;
                                    }
                                    None => {
                                        break;
                                    }
                                    _ => {}
                                }
                            }
                            cmd = command_rx.recv() => {
                                match cmd {
                                    Some(ConnectionCommand::Subscribe(sub)) => {
                                        let client_msg = ClientMessage::Subscribe(sub);
                                        if let Ok(msg) = serde_json::to_string(&client_msg) {
                                            let _ = ws_tx.send(Message::Text(msg.into())).await;
                                        }
                                    }
                                    Some(ConnectionCommand::Release(subscription_id)) => {
                                        let unsub = subscriptions.write().await.release(&subscription_id);
                                        if let Some(unsub) = unsub {
                                            store.unregister_subscription(&subscription_id).await;
                                            let client_msg = ClientMessage::Unsubscribe(unsub);
                                            if let Ok(msg) = serde_json::to_string(&client_msg) {
                                                let _ = ws_tx.send(Message::Text(msg.into())).await;
                                            }
                                        }
                                    }
                                    Some(ConnectionCommand::Unsubscribe(unsub)) => {
                                        subscriptions.write().await.remove(&unsub.subscription_id);
                                        store.unregister_subscription(&unsub.subscription_id).await;
                                        let client_msg = ClientMessage::Unsubscribe(unsub);
                                        if let Ok(msg) = serde_json::to_string(&client_msg) {
                                            let _ = ws_tx.send(Message::Text(msg.into())).await;
                                        }
                                    }
                                    Some(ConnectionCommand::Disconnect) => {
                                        let _ = ws_tx.close().await;
                                        *state.write().await = ConnectionState::Disconnected;
                                        should_run = false;
                                        break;
                                    }
                                    None => {
                                        should_run = false;
                                        break;
                                    }
                                }
                            }
                            _ = ping_timer.tick() => {
                                if let Ok(msg) = serde_json::to_string(&ClientMessage::Ping) {
                                    let _ = ws_tx.send(Message::Text(msg.into())).await;
                                }
                            }
                            _ = wait_for_refresh_timer(&mut refresh_timer) => {
                                let previous_token = auth_state.current_token.clone();
                                match auth_state.resolve_token(true).await {
                                    Ok(Some(token)) => {
                                        refresh_timer = auth_state.refresh_timer();
                                        if previous_token.as_deref() != Some(token.as_str()) {
                                            match serde_json::to_string(&ClientMessage::RefreshAuth { token }) {
                                                Ok(message) => {
                                                    if ws_tx.send(Message::Text(message.into())).await.is_err() {
                                                        immediate_reconnect = true;
                                                        break;
                                                    }
                                                }
                                                Err(error) => {
                                                    tracing::warn!("Failed to serialize auth refresh message: {}", error);
                                                    refresh_timer = Some(Box::pin(sleep(Duration::from_secs(MIN_REFRESH_DELAY_SECONDS))));
                                                }
                                            }
                                        }
                                    }
                                    Ok(None) => {
                                        refresh_timer = None;
                                    }
                                    Err(error) if error.is_stack_version_refusal() => {
                                        // Retrying cannot change the answer. Keep this
                                        // session until it ends; the refusal then ends
                                        // the connection instead of a reconnect.
                                        tracing::warn!("Auth refresh refused for this stack version: {}", error);
                                        refresh_timer = None;
                                        set_last_error(&last_error, error).await;
                                    }
                                    Err(error) => {
                                        tracing::warn!("Failed to refresh auth token in background: {}", error);
                                        refresh_timer = Some(Box::pin(sleep(Duration::from_secs(MIN_REFRESH_DELAY_SECONDS))));
                                    }
                                }
                            }
                        }
                    }
                }
                Err(error) => {
                    let parsed_error = AreteError::from_tungstenite(error);
                    if parsed_error.should_refresh_token() && auth_state.has_refreshable_auth() {
                        auth_state.clear_cached_token();
                        force_token_refresh = true;
                        immediate_reconnect = true;
                    }
                    tracing::error!("Connection failed: {}", parsed_error);
                    set_last_error(&last_error, parsed_error).await;
                }
            }

            if !should_run {
                break;
            }

            let latest_error = last_error.read().await.clone();
            if let Some(error) = latest_error.as_deref() {
                if error.is_stack_version_refusal() {
                    *state.write().await = ConnectionState::Error;
                    report_initial_failure(&mut initial_connect_tx, error.clone());
                    break;
                } else if error.should_refresh_token() && auth_state.has_refreshable_auth() {
                    auth_state.clear_cached_token();
                    force_token_refresh = true;
                    immediate_reconnect = true;
                } else if !error.should_retry()
                    && error.socket_issue().is_none_or(|issue| issue.fatal)
                {
                    *state.write().await = ConnectionState::Error;
                    report_initial_failure(&mut initial_connect_tx, error.clone());
                    break;
                }
            }

            if !config.auto_reconnect {
                *state.write().await = ConnectionState::Error;
                let error = latest_error
                    .as_deref()
                    .cloned()
                    .unwrap_or(AreteError::ConnectionClosed);
                report_initial_failure(&mut initial_connect_tx, error);
                break;
            }

            if reconnect_attempt >= config.max_reconnect_attempts {
                *state.write().await = ConnectionState::Error;
                let error =
                    latest_error
                        .as_deref()
                        .cloned()
                        .unwrap_or(AreteError::MaxReconnectAttempts(
                            config.max_reconnect_attempts,
                        ));
                set_last_error(&last_error, error.clone()).await;
                report_initial_failure(&mut initial_connect_tx, error);
                break;
            }

            let delay = if immediate_reconnect {
                Duration::from_millis(0)
            } else {
                config
                    .reconnect_intervals
                    .get(reconnect_attempt as usize)
                    .copied()
                    .unwrap_or_else(|| {
                        config
                            .reconnect_intervals
                            .last()
                            .copied()
                            .unwrap_or(Duration::from_secs(16))
                    })
            };

            *state.write().await = ConnectionState::Reconnecting {
                attempt: reconnect_attempt,
            };
            reconnect_attempt += 1;

            if !delay.is_zero() {
                tracing::info!(
                    "Reconnecting in {:?} (attempt {})",
                    delay,
                    reconnect_attempt
                );
                sleep(delay).await;
            }
        }

        if let Some(tx) = initial_connect_tx.take() {
            let error = last_error
                .read()
                .await
                .as_deref()
                .cloned()
                .unwrap_or(AreteError::ConnectionClosed);
            let _ = tx.send(Err(error));
        }
    });
    task.abort_handle()
}

/// Aborts the task it holds, if any, when dropped.
struct AbortOnDrop(Option<tokio::task::AbortHandle>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        if let Some(task) = self.0.take() {
            task.abort();
        }
    }
}

async fn set_last_error(last_error: &Arc<RwLock<Option<Arc<AreteError>>>>, error: AreteError) {
    *last_error.write().await = Some(Arc::new(error));
}

async fn clear_last_error(last_error: &Arc<RwLock<Option<Arc<AreteError>>>>) {
    *last_error.write().await = None;
}

async fn record_socket_issue(
    last_socket_issue: &Arc<RwLock<Option<SocketIssue>>>,
    socket_issue_tx: &broadcast::Sender<SocketIssue>,
    issue: SocketIssue,
) {
    *last_socket_issue.write().await = Some(issue.clone());
    let _ = socket_issue_tx.send(issue);
}

async fn wait_for_refresh_timer(timer: &mut Option<Pin<Box<Sleep>>>) {
    if let Some(timer) = timer.as_mut() {
        timer.as_mut().await;
    } else {
        futures_util::future::pending::<()>().await;
    }
}

/// `step`'s output, or `None` when the caller of `ConnectionManager::new`
/// stops waiting for the first connection before `step` finishes. After the
/// first connection is reported there is no such caller, and `step` simply
/// runs.
async fn until_abandoned<F: std::future::Future>(
    initial_connect_tx: &mut Option<oneshot::Sender<Result<(), AreteError>>>,
    step: F,
) -> Option<F::Output> {
    match initial_connect_tx {
        Some(tx) => tokio::select! {
            output = step => Some(output),
            () = tx.closed() => None,
        },
        None => Some(step.await),
    }
}

fn report_initial_success(
    initial_connect_tx: &mut Option<oneshot::Sender<Result<(), AreteError>>>,
) {
    if let Some(tx) = initial_connect_tx.take() {
        let _ = tx.send(Ok(()));
    }
}

fn report_initial_failure(
    initial_connect_tx: &mut Option<oneshot::Sender<Result<(), AreteError>>>,
    error: AreteError,
) {
    if let Some(tx) = initial_connect_tx.take() {
        let _ = tx.send(Err(error));
    }
}

fn current_unix_timestamp() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

async fn process_server_payload(
    payload: &[u8],
    store: &SharedStore,
) -> Result<Option<SocketIssue>, AreteError> {
    match parse_server_message(payload)? {
        ServerMessage::Frame(frame) => {
            store.apply_frame(frame).await?;
            Ok(None)
        }
        ServerMessage::Error(error) => {
            // A replay refusal ends delivery for one subscription: it reaches
            // that subscription's stream through the store, keeping its wire
            // code. The socket-issue channel still sees every error for
            // connection-wide observers.
            store.apply_error_frame(&error).await;
            Ok(Some(protocol_error_to_socket_issue(error)))
        }
    }
}

fn protocol_error_to_socket_issue(error: ProtocolErrorFrame) -> SocketIssue {
    let message = if error.message.is_empty() {
        error.code.clone()
    } else {
        error.message
    };
    let error_name = if error.error.is_empty() {
        error.code.clone()
    } else {
        error.error
    };
    SocketIssue {
        protocol_version: error.protocol_version,
        subscription_id: error.subscription_id,
        error: error_name,
        message,
        wire_code: error.code.clone(),
        code: crate::error::AuthErrorCode::from_wire(&error.code),
        retryable: error.retryable,
        retry_after: error.retry_after,
        usage: error.usage,
        action: error.action,
        suggested_action: error.suggested_action,
        docs_url: error.docs_url,
        fatal: error.fatal,
    }
}

fn parse_refresh_auth_response(text: &str) -> Option<RefreshAuthResponseMessage> {
    let payload = serde_json::from_str::<RefreshAuthResponseMessage>(text).ok()?;
    Some(payload)
}

fn refresh_response_error(response: RefreshAuthResponseMessage) -> AreteError {
    let code = response
        .error
        .as_deref()
        .and_then(crate::error::AuthErrorCode::from_wire);
    let message = response
        .error
        .unwrap_or_else(|| "Authentication refresh failed".to_string());

    AreteError::WebSocket { message, code }
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    async fn an_abandoned_first_connection_stops_its_task() {
        // A server that accepts TCP but never answers the WebSocket handshake.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("ws://{}", listener.local_addr().unwrap());

        let connecting = super::ConnectionManager::new(
            url,
            crate::config::ConnectionConfig::default(),
            crate::store::SharedStore::new(),
        );
        let accept = async { listener.accept().await.unwrap().0 };
        let (timed_out, mut socket) = tokio::join!(
            tokio::time::timeout(std::time::Duration::from_millis(200), connecting),
            accept
        );
        assert!(timed_out.is_err(), "the handshake never completes");

        // Giving up on `new` stops the handshake: the client closes its socket.
        use tokio::io::AsyncReadExt;
        let mut buf = [0u8; 1024];
        let closed = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                match socket.read(&mut buf).await {
                    Ok(0) | Err(_) => break,
                    Ok(_) => continue,
                }
            }
        })
        .await;
        assert!(
            closed.is_ok(),
            "the connection task kept the handshake open"
        );
    }

    use super::*;

    fn auth_state_with(
        config: Option<AuthConfig>,
        handshake_headers: HashMap<String, String>,
    ) -> RuntimeAuthState {
        RuntimeAuthState::new(
            "wss://demo.stack.arete.run/socket".to_string(),
            config,
            handshake_headers,
        )
    }

    #[tokio::test]
    async fn new_refuses_invalid_key_fields_before_connecting() {
        // Port 9 is never dialled: validation fails first.
        for auth in [
            AuthConfig::default().with_secret_key("a4_pk_publicvalue"),
            AuthConfig::default()
                .with_secret_key("a4_sk_supersecretvalue")
                .with_publishable_key("a4_pk_publicvalue"),
        ] {
            let config = ConnectionConfig {
                auth: Some(auth),
                ..ConnectionConfig::default()
            };
            let error = match ConnectionManager::new(
                "ws://127.0.0.1:9/socket".to_string(),
                config,
                SharedStore::new(),
            )
            .await
            {
                Ok(_) => panic!("invalid key fields must be refused"),
                Err(error) => error,
            };
            assert!(matches!(error, AreteError::InvalidConfig(_)), "{error}");
            let message = error.to_string();
            assert!(!message.contains("publicvalue"), "{message}");
            assert!(!message.contains("supersecretvalue"), "{message}");
        }
    }

    #[test]
    fn handshake_header_is_applied_to_upgrade_request() {
        let mut headers = HashMap::new();
        headers.insert("Origin".to_string(), "https://example.gg".to_string());
        headers.insert("X-Custom".to_string(), "value".to_string());
        let state = auth_state_with(None, headers);

        let request = state
            .build_request(None)
            .expect("request should build with handshake headers");

        assert_eq!(
            request
                .headers()
                .get("origin")
                .and_then(|v| v.to_str().ok()),
            Some("https://example.gg")
        );
        assert_eq!(
            request
                .headers()
                .get("x-custom")
                .and_then(|v| v.to_str().ok()),
            Some("value")
        );
    }

    #[test]
    fn origin_is_auto_forwarded_from_token_endpoint_header() {
        let auth = AuthConfig::default()
            .with_publishable_key("hspk_test")
            .with_token_endpoint_header("Origin", "https://example.gg");
        let state = auth_state_with(Some(auth), HashMap::new());

        let request = state
            .build_request(None)
            .expect("request should build with auto-forwarded origin");

        assert_eq!(
            request
                .headers()
                .get("origin")
                .and_then(|v| v.to_str().ok()),
            Some("https://example.gg")
        );
    }

    #[test]
    fn explicit_handshake_origin_overrides_auto_forward() {
        let auth = AuthConfig::default()
            .with_token_endpoint_header("Origin", "https://from-token-endpoint.example");
        let mut handshake = HashMap::new();
        handshake.insert("Origin".to_string(), "https://explicit.example".to_string());
        let state = auth_state_with(Some(auth), handshake);

        let request = state
            .build_request(None)
            .expect("request should build with explicit origin");

        assert_eq!(
            request
                .headers()
                .get("origin")
                .and_then(|v| v.to_str().ok()),
            Some("https://explicit.example")
        );
    }

    #[test]
    fn no_origin_set_when_neither_handshake_nor_token_endpoint_provides_one() {
        let state = auth_state_with(Some(AuthConfig::default()), HashMap::new());

        let request = state
            .build_request(None)
            .expect("request should build without origin");

        assert!(request.headers().get("origin").is_none());
    }

    #[test]
    fn origin_auto_forward_is_case_insensitive() {
        // User supplied a lowercase `origin` key to `token_endpoint_header`.
        // HTTP header names are case-insensitive on the wire, so the
        // auto-forward must find this regardless of capitalisation.
        let auth =
            AuthConfig::default().with_token_endpoint_header("origin", "https://lower.example");
        let state = auth_state_with(Some(auth), HashMap::new());

        let request = state
            .build_request(None)
            .expect("request should build with lowercase-origin auto-forward");

        assert_eq!(
            request
                .headers()
                .get("origin")
                .and_then(|v| v.to_str().ok()),
            Some("https://lower.example")
        );
    }

    #[test]
    fn bearer_authorization_overrides_user_handshake_authorization() {
        // The SDK manages the Bearer Authorization header. A user-provided
        // `authorization` handshake header must not silently replace it.
        let auth = AuthConfig::default().with_token_transport(TokenTransport::Bearer);
        let mut handshake = HashMap::new();
        handshake.insert(
            "authorization".to_string(),
            "Bearer user-supplied".to_string(),
        );
        let state = auth_state_with(Some(auth), handshake);

        let request = state
            .build_request(Some("sdk-managed-token"))
            .expect("request should build with SDK-managed Bearer");

        assert_eq!(
            request
                .headers()
                .get("authorization")
                .and_then(|v| v.to_str().ok()),
            Some("Bearer sdk-managed-token")
        );
    }
}
