use crate::collation::{collation_key, locale_compare, CollationKey};
use crate::error::{AreteError, GapCode, StreamGap};
use crate::frame::{
    compare_seq, is_stale_version, Mode, Operation, ProtocolErrorFrame, ReplayWindow, ServerFrame,
    SnapshotEntity, SortConfig, SortOrder,
};
use crate::subscription::{canonical_subscription_identity, SnapshotOptions, SubscriptionQuery};
use serde::de::DeserializeOwned;
use serde_json::Value;
use std::cell::OnceCell;
use std::cmp::Ordering;
use std::collections::{BinaryHeap, HashMap, HashSet, VecDeque};
use std::ops::ControlFlow;
use std::sync::{Arc, RwLock as StdRwLock};
use tokio::sync::{broadcast, watch, RwLock};

pub const DEFAULT_MAX_ENTRIES_PER_VIEW: usize = 10_000;

#[derive(Debug, Clone)]
pub struct StoreConfig {
    /// Entities kept per view; past it, the least recently written that no
    /// subscription's membership references are dropped. `None` keeps all.
    pub max_entries_per_view: Option<usize>,
}

impl Default for StoreConfig {
    fn default() -> Self {
        Self {
            max_entries_per_view: Some(DEFAULT_MAX_ENTRIES_PER_VIEW),
        }
    }
}

#[derive(Debug, Default)]
struct ViewData {
    entities: HashMap<String, Value>,
    /// Last sequence written for each key, used by the duplicate/stale guard in
    /// [`SharedStore::apply_live`].
    ///
    /// TypeScript hangs a non-enumerable `__seq` off the stored entity
    /// (`frame-processor.ts:323`), which is not reproducible here: a
    /// `serde_json::Value` has no hidden fields, so an injected `__seq` key
    /// would surface in `all_raw`/`Value` reads and break typed
    /// `serde_json::from_value` deserialization of user structs. Python solved
    /// it the same way, with a sibling `_seqs[view][key]` map (`store.py:170`).
    /// Keeping the map inside `ViewData` ties its lifecycle to the entity's:
    /// every write goes through [`ViewData::insert`]/[`ViewData::set_seq`] and
    /// every eviction through [`ViewData::remove`].
    seqs: HashMap<String, String>,
    /// Last `_version` written for each key, beside `seqs` for the same
    /// reason: the guard orders by it when the server stamps one.
    versions: HashMap<String, String>,
    access_order: VecDeque<String>,
    /// Keys `max_entries_per_view` dropped, so a later patch for one can be
    /// reported as such. Bounded by the same limit; `evicted_order` may hold
    /// keys already forgotten, and is compacted when it grows past twice it.
    evicted: HashSet<String>,
    evicted_order: VecDeque<String>,
    warned_evicted: bool,
}

impl ViewData {
    fn insert(&mut self, key: String, value: Value, seq: Option<String>, version: Option<String>) {
        self.access_order.retain(|existing| existing != &key);
        self.access_order.push_back(key.clone());
        self.evicted.remove(&key);
        self.set_seq(key.clone(), seq);
        self.set_version(key.clone(), version);
        self.entities.insert(key, value);
    }

    fn remember_evicted(&mut self, key: String, limit: usize) {
        let limit = limit.max(1);
        if self.evicted.insert(key.clone()) {
            self.evicted_order.push_back(key);
        }
        while self.evicted.len() > limit {
            let Some(oldest) = self.evicted_order.pop_front() else {
                break;
            };
            self.evicted.remove(&oldest);
        }
        if self.evicted_order.len() > limit.saturating_mul(2) {
            let evicted = &self.evicted;
            self.evicted_order.retain(|key| evicted.contains(key));
        }
    }

    /// Replace the tracked sequence for `key`, clearing it when `seq` is `None`.
    ///
    /// Clearing matches TypeScript: `attachInternalSeq` (`frame-processor.ts:323`)
    /// is a no-op for an undefined seq and the value it decorates is a freshly
    /// normalized object, so a write without a sequence leaves the stored entity
    /// with no `__seq` at all.
    /// Record a sequence for `key`. An unsequenced write leaves the tracked
    /// sequence in place rather than clearing it: dropping it would disarm the
    /// staleness guard for this key until the next sequenced frame, letting a
    /// later older frame overwrite newer data. Matches Python
    /// (`store.py::_set_entity`); TypeScript clears here as a side effect of
    /// carrying `__seq` on the entity object it replaces — see the divergence
    /// note in `docs/internal/sdk-api-surface.md`.
    fn set_seq(&mut self, key: String, seq: Option<String>) {
        if let Some(seq) = seq {
            self.seqs.insert(key, seq);
        }
    }

    /// Record a version for `key`. An unversioned write keeps the tracked
    /// one, for the same reason [`ViewData::set_seq`] keeps a sequence.
    fn set_version(&mut self, key: String, version: Option<String>) {
        if let Some(version) = version {
            self.versions.insert(key, version);
        }
    }

    fn remove(&mut self, key: &str) -> Option<Value> {
        self.access_order.retain(|existing| existing != key);
        self.seqs.remove(key);
        self.versions.remove(key);
        self.evicted.remove(key);
        self.entities.remove(key)
    }
}

/// Read the `_seq` field off a frame payload.
///
/// Mirrors `extractSeq` (`frame-processor.ts:286`) and `_extract_seq`
/// (`store.py:154`): strings pass through, finite numbers are stringified.
fn extract_seq(data: &Value) -> Option<String> {
    match data.get("_seq") {
        Some(Value::String(seq)) => Some(seq.clone()),
        Some(Value::Number(seq)) => Some(seq.to_string()),
        _ => None,
    }
}

/// Read the `_version` a server stamps into a frame's data.
fn extract_version(data: &Value) -> Option<String> {
    data.get("_version")
        .and_then(Value::as_str)
        .map(str::to_string)
}

#[derive(Debug, Clone)]
struct QueryData {
    requested_identity: String,
    effective_query: SubscriptionQuery,
    snapshot_enabled: bool,
    membership: Vec<String>,
    mode: Option<Mode>,
    sort: Option<SortConfig>,
    /// Epoch of the replayable tape this subscription is reading, taken from
    /// the `subscribed` acknowledgement. `None` on views that issue no
    /// offsets.
    epoch: Option<String>,
    /// Last cursor this store published for the subscription. Read on
    /// reconnect to resume where delivery stopped.
    last_cursor: Option<String>,
    /// Whether the acknowledgement promised whole entities, so a patch for a
    /// key the store does not hold can be dropped. Older servers leave it
    /// off, and such a patch is then stored as the entity.
    whole_entities: bool,
}

#[derive(Debug)]
struct SnapshotStage {
    snapshot_id: String,
    authoritative: bool,
    mode: Mode,
    entity: String,
    key: Option<String>,
    rows: Vec<SnapshotEntity>,
}

impl SnapshotStage {
    fn append(&mut self, rows: Vec<SnapshotEntity>) {
        for row in rows {
            if let Some(existing) = self
                .rows
                .iter_mut()
                .find(|existing| existing.key == row.key)
            {
                existing.data = row.data;
            } else {
                self.rows.push(row);
            }
        }
    }
}

#[derive(Debug, Default)]
struct StoreState {
    views: HashMap<String, ViewData>,
    queries: HashMap<String, QueryData>,
    query_ids: HashMap<String, String>,
    snapshots: HashMap<String, SnapshotStage>,
    ready: HashSet<String>,
}

pub fn deep_merge_with_append(
    target: &mut Value,
    patch: &Value,
    append_paths: &[String],
    current_path: &str,
) {
    match (target, patch) {
        (Value::Object(target_map), Value::Object(patch_map)) => {
            for (key, patch_value) in patch_map {
                let field_path = if current_path.is_empty() {
                    key.clone()
                } else {
                    format!("{current_path}.{key}")
                };
                match target_map.get_mut(key) {
                    Some(target_value) => {
                        deep_merge_with_append(target_value, patch_value, append_paths, &field_path)
                    }
                    None => {
                        target_map.insert(key.clone(), patch_value.clone());
                    }
                }
            }
        }
        (Value::Array(target_array), Value::Array(patch_array))
            if append_paths.iter().any(|path| path == current_path) =>
        {
            target_array.extend(patch_array.iter().cloned());
        }
        (target, patch) => *target = patch.clone(),
    }
}

#[derive(Debug, Clone)]
pub struct StoreUpdate {
    pub subscription_id: String,
    pub view: String,
    pub key: String,
    pub operation: Operation,
    pub data: Option<Value>,
    pub previous: Option<Value>,
    pub patch: Option<Value>,
    /// `{epoch}:{offset}` for a frame from a replayable append view; `None`
    /// for state/list views, which have no per-event identity.
    pub cursor: Option<String>,
}

/// What the store fans out to subscribers: an applied frame, or the end of
/// delivery for one subscription.
#[derive(Debug, Clone)]
pub enum StoreEvent {
    Update(StoreUpdate),
    Gap {
        subscription_id: String,
        view: String,
        gap: StreamGap,
    },
}

impl StoreEvent {
    pub fn subscription_id(&self) -> &str {
        match self {
            Self::Update(update) => &update.subscription_id,
            Self::Gap {
                subscription_id, ..
            } => subscription_id,
        }
    }

    pub fn view(&self) -> &str {
        match self {
            Self::Update(update) => &update.view,
            Self::Gap { view, .. } => view,
        }
    }
}

pub struct SharedStore {
    state: Arc<RwLock<StoreState>>,
    updates_tx: broadcast::Sender<StoreEvent>,
    ready_tx: watch::Sender<HashSet<String>>,
    ready_rx: watch::Receiver<HashSet<String>>,
    config: StoreConfig,
    /// Views the server acknowledged with a replay window, readable without
    /// awaiting the state lock.
    ///
    /// A local overflow is observed inside `poll_next`, where there is no
    /// cursor to consult if the overflow happened before the first record was
    /// delivered — and treating that as a projection is exactly how the head
    /// of a tape goes missing silently. Keyed by view because replayability is
    /// a property of the view, not of one subscription to it.
    replayable: Arc<StdRwLock<HashSet<String>>>,
}

impl SharedStore {
    pub fn new() -> Self {
        Self::with_config(StoreConfig::default())
    }

    pub fn with_config(config: StoreConfig) -> Self {
        let (updates_tx, _) = broadcast::channel(1000);
        let (ready_tx, ready_rx) = watch::channel(HashSet::new());
        Self {
            state: Arc::new(RwLock::new(StoreState::default())),
            updates_tx,
            ready_tx,
            ready_rx,
            config,
            replayable: Arc::new(StdRwLock::new(HashSet::new())),
        }
    }

    pub async fn register_subscription(
        &self,
        subscription_id: &str,
        query: SubscriptionQuery,
        snapshot_enabled: bool,
    ) -> Result<(), AreteError> {
        let identity = canonical_subscription_identity(
            &query,
            &SnapshotOptions {
                enabled: snapshot_enabled,
            },
        )?;
        let mut state = self.state.write().await;
        if let Some(existing) = state.queries.get_mut(subscription_id) {
            if existing.requested_identity != identity {
                return Err(protocol_error(
                    Some(subscription_id),
                    "subscriptionId was reused for a different query",
                ));
            }
            existing.snapshot_enabled = snapshot_enabled;
            return Ok(());
        }
        state
            .query_ids
            .insert(identity.clone(), subscription_id.to_string());
        state.queries.insert(
            subscription_id.to_string(),
            QueryData {
                requested_identity: identity,
                effective_query: query,
                snapshot_enabled,
                membership: Vec::new(),
                mode: None,
                sort: None,
                epoch: None,
                last_cursor: None,
                whole_entities: false,
            },
        );
        Ok(())
    }

    pub async fn begin_refresh(&self, subscription_id: &str) {
        self.state.write().await.snapshots.remove(subscription_id);
    }

    pub async fn unregister_subscription(&self, subscription_id: &str) {
        let mut state = self.state.write().await;
        if let Some(query) = state.queries.remove(subscription_id) {
            state.query_ids.remove(&query.requested_identity);
        }
        state.snapshots.remove(subscription_id);
        if state.ready.remove(subscription_id) {
            let _ = self.ready_tx.send(state.ready.clone());
        }
    }

    fn set_replayable(&self, view: &str, replayable: bool) {
        let mut views = self.replayable.write().unwrap_or_else(|e| e.into_inner());
        if replayable {
            views.insert(view.to_string());
        } else {
            views.remove(view);
        }
    }

    /// Whether the server acknowledged this view with a replay window, i.e.
    /// whether losing an update on it loses an event rather than a superseded
    /// projection row.
    pub fn is_replayable(&self, view: &str) -> bool {
        self.replayable
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .contains(view)
    }

    pub async fn apply_frame(&self, frame: ServerFrame) -> Result<(), AreteError> {
        match frame {
            ServerFrame::Subscribed {
                subscription_id,
                query,
                mode,
                sort,
                replay_window,
                whole_entities,
                ..
            } => {
                self.apply_subscribed(
                    subscription_id,
                    query,
                    mode,
                    sort,
                    replay_window,
                    whole_entities,
                )
                .await
            }
            ServerFrame::Unsubscribed {
                subscription_id, ..
            } => {
                self.unregister_subscription(&subscription_id).await;
                Ok(())
            }
            ServerFrame::Snapshot {
                subscription_id,
                snapshot_id,
                authoritative,
                mode,
                entity,
                key,
                data,
                complete,
                ..
            } => {
                self.apply_snapshot(
                    subscription_id,
                    snapshot_id,
                    authoritative,
                    mode,
                    entity,
                    key,
                    data,
                    complete,
                )
                .await
            }
            ServerFrame::Upsert {
                subscription_id,
                entity,
                key,
                data,
                seq,
                offset,
                ..
            } => {
                self.apply_live(
                    subscription_id,
                    entity,
                    Operation::Upsert,
                    key,
                    data,
                    vec![],
                    seq,
                    offset,
                )
                .await
            }
            ServerFrame::Patch {
                subscription_id,
                entity,
                key,
                data,
                append,
                seq,
                offset,
                ..
            } => {
                self.apply_live(
                    subscription_id,
                    entity,
                    Operation::Patch,
                    key,
                    data,
                    append,
                    seq,
                    offset,
                )
                .await
            }
            // `remove`/`delete` ignore `seq` in every SDK: they carry no payload
            // to keep, so there is nothing for a stale sequence to protect
            // (`frame-processor.ts:747-766`, `store.py:393-402`).
            ServerFrame::Remove {
                subscription_id,
                entity,
                key,
                data,
                offset,
                ..
            } => {
                self.apply_live(
                    subscription_id,
                    entity,
                    Operation::Remove,
                    key,
                    data,
                    vec![],
                    None,
                    offset,
                )
                .await
            }
            ServerFrame::Delete {
                subscription_id,
                entity,
                key,
                data,
                offset,
                ..
            } => {
                self.apply_live(
                    subscription_id,
                    entity,
                    Operation::Delete,
                    key,
                    data,
                    vec![],
                    None,
                    offset,
                )
                .await
            }
        }
    }

    async fn apply_subscribed(
        &self,
        subscription_id: String,
        query: SubscriptionQuery,
        mode: Mode,
        sort: Option<SortConfig>,
        replay_window: Option<ReplayWindow>,
        whole_entities: bool,
    ) -> Result<(), AreteError> {
        let mark_ready = {
            let mut state = self.state.write().await;
            let Some(active) = state.queries.get_mut(&subscription_id) else {
                return Err(protocol_error(
                    Some(&subscription_id),
                    "received subscribed acknowledgement for an unknown subscriptionId",
                ));
            };
            if active.effective_query.view != query.view {
                return Err(protocol_error(
                    Some(&subscription_id),
                    "server acknowledgement changed query.view",
                ));
            }
            active.effective_query = query;
            active.mode = Some(mode);
            active.sort = sort;
            active.whole_entities = whole_entities;
            let epoch = replay_window.map(|window| window.epoch);
            if active.epoch != epoch {
                // Offsets restart whenever a tape is built without restoring
                // one, so a cursor from the previous epoch names nothing.
                active.last_cursor = None;
            }
            // A replayable view is one the server acknowledged with a window.
            // Recorded here because an overflow before the first record is
            // delivered has no cursor to infer it from, and guessing
            // "projection" there drops the head of the tape in silence.
            self.set_replayable(&active.effective_query.view, epoch.is_some());
            active.epoch = epoch;
            !active.snapshot_enabled
        };
        if mark_ready {
            self.mark_subscription_ready(&subscription_id).await;
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    async fn apply_snapshot(
        &self,
        subscription_id: String,
        snapshot_id: String,
        authoritative: bool,
        mode: Mode,
        entity: String,
        key: Option<String>,
        rows: Vec<SnapshotEntity>,
        complete: bool,
    ) -> Result<(), AreteError> {
        let completed = {
            let mut state = self.state.write().await;
            let Some(query) = state.queries.get(&subscription_id) else {
                return Err(protocol_error(
                    Some(&subscription_id),
                    "received snapshot for an unknown subscriptionId",
                ));
            };
            if query.effective_query.view != entity {
                return Err(protocol_error(
                    Some(&subscription_id),
                    "snapshot entity does not match the acknowledged query.view",
                ));
            }

            if let Some(stage) = state.snapshots.get(&subscription_id) {
                if stage.snapshot_id != snapshot_id
                    || stage.authoritative != authoritative
                    || stage.mode != mode
                    || stage.entity != entity
                    || stage.key != key
                {
                    return Err(protocol_error(
                        Some(&subscription_id),
                        "snapshot batches changed identity or metadata before completion",
                    ));
                }
            } else {
                state.snapshots.insert(
                    subscription_id.clone(),
                    SnapshotStage {
                        snapshot_id,
                        authoritative,
                        mode,
                        entity,
                        key,
                        rows: Vec::new(),
                    },
                );
            }
            state
                .snapshots
                .get_mut(&subscription_id)
                .expect("snapshot stage inserted")
                .append(rows);
            complete.then(|| {
                state
                    .snapshots
                    .remove(&subscription_id)
                    .expect("completed snapshot stage exists")
            })
        };

        if let Some(stage) = completed {
            self.commit_snapshot(&subscription_id, stage).await?;
        }
        Ok(())
    }

    async fn commit_snapshot(
        &self,
        subscription_id: &str,
        stage: SnapshotStage,
    ) -> Result<(), AreteError> {
        let mut updates = Vec::new();
        {
            let mut state = self.state.write().await;
            let old_membership = state
                .queries
                .get(subscription_id)
                .ok_or_else(|| {
                    protocol_error(
                        Some(subscription_id),
                        "subscription ended before its snapshot completed",
                    )
                })?
                .membership
                .clone();

            let mut snapshot_keys = Vec::with_capacity(stage.rows.len());
            for row in stage.rows {
                snapshot_keys.push(row.key.clone());
                let view = state.views.entry(stage.entity.clone()).or_default();
                let previous = view.entities.get(&row.key).cloned();
                // Snapshot rows deliberately bypass the stale-sequence guard and
                // replace whatever is cached — `handleSnapshotFrameWithoutEnforce`
                // (`frame-processor.ts:588`) and `_handle_snapshot`
                // (`store.py:282`) both write unconditionally — but they still
                // publish their `_seq` so later live frames can be ordered.
                let seq = extract_seq(&row.data);
                let version = extract_version(&row.data);
                view.insert(row.key.clone(), row.data.clone(), seq, version);
                updates.push(StoreUpdate {
                    subscription_id: subscription_id.to_string(),
                    view: stage.entity.clone(),
                    key: row.key,
                    operation: Operation::Upsert,
                    data: Some(row.data),
                    previous,
                    patch: None,
                    cursor: None,
                });
            }

            let query = state
                .queries
                .get_mut(subscription_id)
                .expect("query checked above");
            if stage.authoritative {
                query.membership = snapshot_keys.clone();
            } else {
                for key in snapshot_keys {
                    if !query.membership.contains(&key) {
                        query.membership.push(key);
                    }
                }
            }

            if stage.authoritative {
                let retained: HashSet<&str> = query.membership.iter().map(String::as_str).collect();
                let removed: Vec<String> = old_membership
                    .into_iter()
                    .filter(|key| !retained.contains(key.as_str()))
                    .collect();
                for key in &removed {
                    updates.push(StoreUpdate {
                        subscription_id: subscription_id.to_string(),
                        view: stage.entity.clone(),
                        key: key.clone(),
                        operation: Operation::Remove,
                        data: None,
                        previous: state
                            .views
                            .get(&stage.entity)
                            .and_then(|view| view.entities.get(key).cloned()),
                        patch: None,
                        cursor: None,
                    });
                }
                prune_unreferenced(&mut state, &stage.entity, &removed);
            }
            enforce_max_entries(&mut state, &stage.entity, self.config.max_entries_per_view);
        }

        for update in updates {
            let _ = self.updates_tx.send(StoreEvent::Update(update));
        }
        self.mark_subscription_ready(subscription_id).await;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    async fn apply_live(
        &self,
        subscription_id: String,
        entity: String,
        operation: Operation,
        key: String,
        data: Value,
        append: Vec<String>,
        seq: Option<String>,
        offset: Option<u64>,
    ) -> Result<(), AreteError> {
        let mut updates = Vec::new();
        {
            let mut state = self.state.write().await;
            let Some(query) = state.queries.get(&subscription_id) else {
                return Err(protocol_error(
                    Some(&subscription_id),
                    "received live frame for an unknown subscriptionId",
                ));
            };
            if query.effective_query.view != entity {
                return Err(protocol_error(
                    Some(&subscription_id),
                    "live frame entity does not match the acknowledged query.view",
                ));
            }
            let whole_entities = query.whole_entities;
            // The cursor a consumer stores and replays from. Needs both halves:
            // an offset without an acknowledged epoch names nothing.
            let cursor = offset.and_then(|offset| {
                query
                    .epoch
                    .as_ref()
                    .map(|epoch| format!("{epoch}:{offset}"))
            });

            // `handleEntityFrameWithoutEnforce` (`frame-processor.ts`): a frame
            // at or behind the one already stored must not overwrite the newer
            // cached entity, and an exact replay is a duplicate.
            //
            // A server that stamps `_version` orders one key's frames by it.
            // `seq` cannot: every update decoded from one transaction shares
            // one, and within a slot account updates and instructions number
            // themselves differently, so a later frame can carry a lower seq.
            // Without a version (an older server) the seq rule applies, and a
            // frame with no `seq` is never stale.
            //
            // On a tape the offset is the identity: two events decoded from one
            // transaction share a seq, so the guard would discard the second and
            // re-emit the first under the second's cursor — a payload the server
            // never sent, checkpointed as though it had.
            let previous_seq = state
                .views
                .get(&entity)
                .and_then(|view| view.seqs.get(&key).cloned());
            let frame_version = extract_version(&data);
            let duplicate_or_stale = if offset.is_some() {
                false
            } else if let Some(version) = frame_version.as_deref() {
                let held = state
                    .views
                    .get(&entity)
                    .and_then(|view| view.versions.get(&key))
                    .map(String::as_str);
                is_stale_version(version, held)
            } else {
                match (seq.as_deref(), previous_seq.as_deref()) {
                    (Some(incoming), Some(previous)) => {
                        compare_seq(incoming, previous) != Ordering::Greater
                    }
                    _ => false,
                }
            };

            match operation {
                Operation::Upsert => {
                    let view = state.views.entry(entity.clone()).or_default();
                    let previous = view.entities.get(&key).cloned();
                    let stale_cached = if duplicate_or_stale {
                        previous.clone()
                    } else {
                        None
                    };
                    let update = if let Some(cached) = stale_cached {
                        // Storage is left untouched; the update still fires so a
                        // subscription that lacks the key gains membership and
                        // converges on the newer value we already hold. TS emits
                        // `{type:'upsert', data: previousValue}` with
                        // `createRichUpdate(key, null, previousValue)` — a
                        // `created` rich update, hence `previous: None`.
                        StoreUpdate {
                            subscription_id: subscription_id.clone(),
                            view: entity.clone(),
                            key: key.clone(),
                            operation,
                            data: Some(cached),
                            previous: None,
                            patch: None,
                            cursor: None,
                        }
                    } else {
                        // `frame.seq ?? extractSeq(frame.data)` (`frame-processor.ts:662`).
                        let next_seq = seq.clone().or_else(|| extract_seq(&data));
                        view.insert(key.clone(), data.clone(), next_seq, frame_version.clone());
                        StoreUpdate {
                            subscription_id: subscription_id.clone(),
                            view: entity.clone(),
                            key: key.clone(),
                            operation,
                            data: Some(data),
                            previous,
                            patch: None,
                            cursor: None,
                        }
                    };
                    let query = state
                        .queries
                        .get_mut(&subscription_id)
                        .expect("query checked above");
                    if !query.membership.contains(&key) {
                        query.membership.insert(0, key.clone());
                    }
                    updates.push(update);
                }
                Operation::Patch => {
                    // A patch for a key this store holds no copy of — never
                    // received, or evicted since — is not an entity: merging
                    // it into an empty object would hand consumers a partial
                    // value typed as complete. Drop it without touching
                    // storage, sequence or membership; a server that
                    // acknowledged `wholeEntities` sends a full `upsert`
                    // whenever a key becomes a member, and that is where the
                    // entity appears. An older server may send a key's first
                    // change as a patch, which is then all there is, so it is
                    // kept. Tape records (`offset`) are events, not entity
                    // state, and are always applied: a consumer resuming from
                    // a cursor holds what came before it.
                    let view = state.views.get_mut(&entity);
                    let held = view
                        .as_ref()
                        .is_some_and(|view| view.entities.contains_key(&key));
                    if !held && offset.is_none() && whole_entities {
                        match view {
                            Some(view) if view.evicted.contains(&key) => {
                                if !std::mem::replace(&mut view.warned_evicted, true) {
                                    tracing::warn!(
                                        subscription_id = %subscription_id,
                                        view = %entity,
                                        key = %key,
                                        "discarding a patch for a key this store evicted to stay \
                                         within max_entries_per_view; the server still counts it \
                                         as held and sends no upsert until it re-enters the query \
                                         or the subscription is re-established"
                                    );
                                } else {
                                    tracing::debug!(
                                        subscription_id = %subscription_id,
                                        view = %entity,
                                        key = %key,
                                        "discarding a patch for a key this store evicted"
                                    );
                                }
                            }
                            _ => tracing::debug!(
                                subscription_id = %subscription_id,
                                view = %entity,
                                key = %key,
                                "discarding a patch for a key the store does not hold"
                            ),
                        }
                        return Ok(());
                    }
                    let view = state.views.entry(entity.clone()).or_default();
                    let previous = view.entities.get(&key).cloned();
                    let stale_existing = if duplicate_or_stale {
                        previous.clone()
                    } else {
                        None
                    };
                    let update = if let Some(existing) = stale_existing {
                        // Nothing is merged — re-merging a replayed patch would
                        // double-apply every `append` path. TS emits
                        // `{type:'patch', data: normalizedPatch}` with
                        // `createRichUpdate(key, existing, existing, patch)`:
                        // before and after are both the cached value.
                        StoreUpdate {
                            subscription_id: subscription_id.clone(),
                            view: entity.clone(),
                            key: key.clone(),
                            operation,
                            data: Some(existing.clone()),
                            previous: Some(existing),
                            patch: Some(data),
                            cursor: None,
                        }
                    } else {
                        let entry = view
                            .entities
                            .entry(key.clone())
                            .or_insert_with(|| Value::Object(Default::default()));
                        deep_merge_with_append(entry, &data, &append, "");
                        let merged = entry.clone();
                        view.access_order.retain(|existing| existing != &key);
                        view.access_order.push_back(key.clone());
                        // `frame.seq ?? extractSeq(frame.data) ?? getInternalSeq(existing)`
                        // (`frame-processor.ts:721`): a patch that carries no
                        // sequence keeps the one the entity already had.
                        let next_seq = seq
                            .clone()
                            .or_else(|| extract_seq(&data))
                            .or_else(|| previous_seq.clone());
                        view.set_seq(key.clone(), next_seq);
                        view.set_version(key.clone(), frame_version.clone());
                        StoreUpdate {
                            subscription_id: subscription_id.clone(),
                            view: entity.clone(),
                            key: key.clone(),
                            operation,
                            data: Some(merged),
                            previous,
                            patch: Some(data),
                            cursor: None,
                        }
                    };
                    let query = state
                        .queries
                        .get_mut(&subscription_id)
                        .expect("query checked above");
                    if !query.membership.contains(&key) {
                        query.membership.insert(0, key.clone());
                    }
                    updates.push(update);
                }
                Operation::Remove => {
                    let query = state
                        .queries
                        .get_mut(&subscription_id)
                        .expect("query checked above");
                    query.membership.retain(|member| member != &key);
                    updates.push(StoreUpdate {
                        subscription_id: subscription_id.clone(),
                        view: entity.clone(),
                        key: key.clone(),
                        operation,
                        data: None,
                        previous: state
                            .views
                            .get(&entity)
                            .and_then(|view| view.entities.get(&key).cloned()),
                        patch: None,
                        cursor: None,
                    });
                }
                Operation::Delete => {
                    let previous = state
                        .views
                        .get_mut(&entity)
                        .and_then(|view| view.remove(&key));
                    let mut affected = Vec::new();
                    for (id, query) in &mut state.queries {
                        if query.effective_query.view == entity && query.membership.contains(&key) {
                            query.membership.retain(|member| member != &key);
                            affected.push(id.clone());
                        }
                    }
                    if affected.is_empty() && previous.is_some() {
                        affected.push(subscription_id.clone());
                    }
                    for id in affected {
                        updates.push(StoreUpdate {
                            subscription_id: id,
                            view: entity.clone(),
                            key: key.clone(),
                            operation,
                            data: None,
                            previous: previous.clone(),
                            patch: None,
                            cursor: None,
                        });
                    }
                }
            }
            if let Some(cursor) = cursor {
                // A `delete` fans out to every subscription holding the key;
                // only the one the frame arrived on owns the offset.
                for update in &mut updates {
                    if update.subscription_id == subscription_id {
                        update.cursor = Some(cursor.clone());
                    }
                }
                if let Some(query) = state.queries.get_mut(&subscription_id) {
                    query.last_cursor = Some(cursor);
                }
            }
            state.ready.insert(subscription_id.clone());
            enforce_max_entries(&mut state, &entity, self.config.max_entries_per_view);
            let _ = self.ready_tx.send(state.ready.clone());
        }
        for update in updates {
            let _ = self.updates_tx.send(StoreEvent::Update(update));
        }
        Ok(())
    }

    async fn mark_subscription_ready(&self, subscription_id: &str) {
        let mut state = self.state.write().await;
        if state.ready.insert(subscription_id.to_string()) {
            let _ = self.ready_tx.send(state.ready.clone());
        }
    }

    /// Wait until `subscription_id` is ready (its snapshot arrived, or it was
    /// acknowledged without one), for at most `timeout`. `false` when it is
    /// still not ready at the deadline.
    pub async fn wait_for_subscription_ready(
        &self,
        subscription_id: &str,
        timeout: std::time::Duration,
    ) -> bool {
        self.wait_for_ready(subscription_id, timeout, async {})
            .await
    }

    /// [`Self::wait_for_subscription_ready`], running `before_wait` once,
    /// after the first readiness check and before the first wait: the window
    /// in which a snapshot that lands must still wake the wait.
    async fn wait_for_ready(
        &self,
        subscription_id: &str,
        timeout: std::time::Duration,
        before_wait: impl std::future::Future<Output = ()>,
    ) -> bool {
        let deadline = tokio::time::Instant::now() + timeout;
        // Subscribe before checking: a subscription marked ready after the
        // check is marked with a send after this point, which `changed()`
        // then reports, so the wait cannot miss it.
        let mut ready = self.ready_rx.clone();
        ready.borrow_and_update();
        let mut before_wait = Some(before_wait);
        loop {
            if self.state.read().await.ready.contains(subscription_id) {
                return true;
            }
            if let Some(before_wait) = before_wait.take() {
                before_wait.await;
            }
            let woke = tokio::time::timeout_at(deadline, ready.changed()).await;
            if !matches!(woke, Ok(Ok(()))) {
                // At the deadline, check a last time rather than report a
                // subscription that became ready meanwhile as timed out.
                return self.state.read().await.ready.contains(subscription_id);
            }
        }
    }

    pub async fn get_for_subscription<T: DeserializeOwned>(
        &self,
        subscription_id: &str,
        key: &str,
    ) -> Option<T> {
        let state = self.state.read().await;
        let query = state.queries.get(subscription_id)?;
        if !query.membership.iter().any(|member| member == key) {
            return None;
        }
        state
            .views
            .get(&query.effective_query.view)?
            .entities
            .get(key)
            .cloned()
            .and_then(|value| serde_json::from_value(value).ok())
    }

    pub async fn list_for_subscription<T: DeserializeOwned>(
        &self,
        subscription_id: &str,
    ) -> Vec<T> {
        let state = self.state.read().await;
        list_query_raw(&state, subscription_id)
            .into_iter()
            .filter_map(|value| serde_json::from_value(value).ok())
            .collect()
    }

    pub async fn keys_for_subscription(&self, subscription_id: &str) -> Vec<String> {
        self.state
            .read()
            .await
            .queries
            .get(subscription_id)
            .map(|query| query.membership.clone())
            .unwrap_or_default()
    }

    /// Read the first `limit` entities of a subscription that `keep`
    /// accepts, where they are stored: `visit` is called with each of them,
    /// in the order [`Self::list_for_subscription`] returns them, until it
    /// breaks. Returns how many entities the subscription holds, visited or
    /// not; a `limit` of 0 visits nothing and still counts them.
    ///
    /// No entity is cloned, and the membership is walked to its end. An
    /// unsorted subscription is read in place: `keep` runs on each entity in
    /// turn until `limit` are kept, and a kept entity is visited at once.
    ///
    /// A sorted subscription whose sort values are all of one kind (numbers,
    /// strings, booleans, or arrays and objects; a missing or `null` value
    /// goes with any) is not sorted for this. The walk holds references to
    /// the kept entities that sort first among those it has passed, never
    /// more than `limit` of them whatever the size of the membership, and
    /// visits them in order when it ends. There `keep` runs in membership
    /// order, on each entity while fewer than `limit` are held and after
    /// that only on one that sorts before the last of those held, so it can
    /// be asked about entities that are not visited.
    ///
    /// Sort values of more than one kind are not in an order a selection can
    /// follow. At the first entity of a second kind the walk is given up and
    /// the read is answered from the full sort of the membership, the one
    /// [`Self::list_for_subscription`] makes: `keep` then runs on the sorted
    /// entities in turn until `limit` are kept, so it is asked a second time
    /// about entities it was asked about during the walk. Either way the
    /// entities visited are the first `limit` of that list that `keep`
    /// accepts.
    ///
    /// `keep` and `visit` run under the store's read lock, so they must be
    /// quick and must not call back into the store; frames wait to be
    /// applied until the read returns. An unknown subscription has no
    /// entities.
    pub async fn visit_subscription_first(
        &self,
        subscription_id: &str,
        limit: usize,
        keep: impl FnMut(&Value) -> bool,
        visit: impl FnMut(&str, &Value) -> ControlFlow<()>,
    ) -> usize {
        let state = self.state.read().await;
        visit_first_raw(&state, subscription_id, limit, keep, visit)
    }

    /// Visit a subscription's membership in the order
    /// [`Self::keys_for_subscription`] returns it, with each member's entity
    /// if the view holds one, until `visit` breaks. Returns the size of the
    /// membership. Unlike [`Self::visit_subscription_first`] this never
    /// consults the sort, so it is the cheap way to read keys or look one
    /// member up.
    ///
    /// `visit` runs under the store's read lock, as there.
    pub async fn visit_subscription_members(
        &self,
        subscription_id: &str,
        mut visit: impl FnMut(&str, Option<&Value>) -> ControlFlow<()>,
    ) -> usize {
        let state = self.state.read().await;
        let Some(query) = state.queries.get(subscription_id) else {
            return 0;
        };
        let view = state.views.get(&query.effective_query.view);
        for key in &query.membership {
            if visit(key, view.and_then(|view| view.entities.get(key))).is_break() {
                break;
            }
        }
        query.membership.len()
    }

    pub fn get_for_query_sync<T: DeserializeOwned>(
        &self,
        query: &SubscriptionQuery,
        key: &str,
    ) -> Option<T> {
        let identity = canonical_subscription_identity(query, &SnapshotOptions::default()).ok()?;
        let state = self.state.try_read().ok()?;
        let subscription_id = state.query_ids.get(&identity)?;
        let query = state.queries.get(subscription_id)?;
        if !query.membership.iter().any(|member| member == key) {
            return None;
        }
        state
            .views
            .get(&query.effective_query.view)?
            .entities
            .get(key)
            .cloned()
            .and_then(|value| serde_json::from_value(value).ok())
    }

    pub fn list_for_query_sync<T: DeserializeOwned>(&self, query: &SubscriptionQuery) -> Vec<T> {
        let Ok(identity) = canonical_subscription_identity(query, &SnapshotOptions::default())
        else {
            return Vec::new();
        };
        let Ok(state) = self.state.try_read() else {
            return Vec::new();
        };
        let Some(subscription_id) = state.query_ids.get(&identity) else {
            return Vec::new();
        };
        list_query_raw(&state, subscription_id)
            .into_iter()
            .filter_map(|value| serde_json::from_value(value).ok())
            .collect()
    }

    pub async fn get<T: DeserializeOwned>(&self, view: &str, key: &str) -> Option<T> {
        self.state
            .read()
            .await
            .views
            .get(view)?
            .entities
            .get(key)
            .cloned()
            .and_then(|value| serde_json::from_value(value).ok())
    }

    pub async fn list<T: DeserializeOwned>(&self, view: &str) -> Vec<T> {
        self.state
            .read()
            .await
            .views
            .get(view)
            .map(|view| {
                view.entities
                    .values()
                    .cloned()
                    .filter_map(|value| serde_json::from_value(value).ok())
                    .collect()
            })
            .unwrap_or_default()
    }

    pub async fn all_raw(&self, view: &str) -> HashMap<String, Value> {
        self.state
            .read()
            .await
            .views
            .get(view)
            .map(|view| view.entities.clone())
            .unwrap_or_default()
    }

    pub fn subscribe(&self) -> broadcast::Receiver<StoreEvent> {
        self.updates_tx.subscribe()
    }

    /// Route a protocol error frame that refuses or interrupts a replay to the
    /// subscription that owns it, ending its delivery.
    ///
    /// Errors with any other code are not delivery boundaries and are left to
    /// the connection-wide socket-issue channel.
    ///
    /// `replay-lagged` is the only refusal that names a position to resume
    /// from, so it becomes the resume point. Every other refusal rejects the
    /// cursor we were holding, which must not come back on the next reconnect.
    pub async fn apply_error_frame(&self, error: &ProtocolErrorFrame) {
        let (Some(code), Some(subscription_id)) = (
            GapCode::from_wire(&error.code),
            error.subscription_id.as_deref(),
        ) else {
            return;
        };
        let view = {
            let mut state = self.state.write().await;
            let Some(query) = state.queries.get_mut(subscription_id) else {
                return;
            };
            query.last_cursor = error.recover_from.clone();
            query.effective_query.view.clone()
        };
        let _ = self.updates_tx.send(StoreEvent::Gap {
            subscription_id: subscription_id.to_string(),
            view,
            gap: StreamGap {
                code,
                recover_from: error.recover_from.clone(),
                replay_window: error.replay_window.clone(),
            },
        });
    }

    /// The cursor to resume `subscription_id` from after a reconnect, or
    /// `None` when the view has delivered no cursor.
    pub async fn resume_cursor(&self, subscription_id: &str) -> Option<String> {
        self.state
            .read()
            .await
            .queries
            .get(subscription_id)?
            .last_cursor
            .clone()
    }
}

/// The entities of a subscription where its view stores them, in membership
/// order, and the sort the server gave the subscription, if any. `None` for
/// an unknown subscription.
fn query_members<'a>(
    state: &'a StoreState,
    subscription_id: &str,
) -> Option<(
    impl Iterator<Item = (&'a str, &'a Value)> + Clone + 'a,
    Option<&'a SortConfig>,
)> {
    let query = state.queries.get(subscription_id)?;
    let view = state.views.get(&query.effective_query.view)?;
    let members = query
        .membership
        .iter()
        .filter_map(move |key| view.entities.get(key).map(|value| (key.as_str(), value)));
    Some((members, query.sort.as_ref()))
}

fn list_query_raw(state: &StoreState, subscription_id: &str) -> Vec<Value> {
    let Some((members, sort)) = query_members(state, subscription_id) else {
        return Vec::new();
    };
    let Some(sort) = sort else {
        return members.map(|(_, value)| value.clone()).collect();
    };
    // A full list needs the whole order. It is sorted through references,
    // so each entity is copied once, into its place.
    sorted_members(members, sort)
        .iter()
        .map(|member| member.value.clone())
        .collect()
}

/// The members of a sorted subscription in its order: the stable sort of the
/// membership by [`compare_members`].
fn sorted_members<'a>(
    members: impl Iterator<Item = (&'a str, &'a Value)>,
    sort: &SortConfig,
) -> Vec<Member<'a>> {
    let mut rows: Vec<Member<'a>> = members
        .map(|(key, value)| Member::new(key, value))
        .collect();
    rows.sort_by(|left, right| compare_members(sort, left, right));
    rows
}

#[cfg(test)]
thread_local! {
    /// The most members a sorted read held at once on this thread: those in
    /// its selection, or all of them when it fell back to the full sort.
    static SELECTION_HELD: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Call `visit` with the first `limit` of `rows` that `keep` accepts, in
/// their order, until it breaks; returns how many rows there are. Past the
/// last row wanted, the rows are only counted.
fn visit_first_in_order<'a>(
    rows: impl Iterator<Item = (&'a str, &'a Value)>,
    limit: usize,
    mut keep: impl FnMut(&'a Value) -> bool,
    mut visit: impl FnMut(&'a str, &'a Value) -> ControlFlow<()>,
) -> usize {
    let mut total = 0;
    let mut wanted = limit;
    for (key, value) in rows {
        total += 1;
        if wanted > 0 && keep(value) {
            wanted -= 1;
            if visit(key, value).is_break() {
                wanted = 0;
            }
        }
    }
    total
}

/// Call `visit` with the first `limit` entities of a subscription that
/// `keep` accepts, in the subscription's order, until it breaks; returns how
/// many entities there are. What [`SharedStore::visit_subscription_first`]
/// does under the read lock.
fn visit_first_raw<'a>(
    state: &'a StoreState,
    subscription_id: &str,
    limit: usize,
    mut keep: impl FnMut(&'a Value) -> bool,
    mut visit: impl FnMut(&'a str, &'a Value) -> ControlFlow<()>,
) -> usize {
    let Some((members, sort)) = query_members(state, subscription_id) else {
        return 0;
    };
    let Some(sort) = sort else {
        // The membership is the order: read it in place.
        return visit_first_in_order(members, limit, keep, visit);
    };
    if limit == 0 {
        // No row is wanted, so there is nothing to order.
        return members.count();
    }
    // The rows wanted are the `limit` kept members the full sort would put
    // first. `first` holds those of the members walked so far, the one the
    // sort would put last of them on top. Once it is full, a member that
    // does not sort before the top cannot be one of the rows wanted, so it
    // is not even offered to `keep`; one that does, and is kept, takes the
    // top's place. Nothing is ever held past `limit`.
    let mut first: BinaryHeap<Ranked<'a>> = BinaryHeap::new();
    let mut kind = None;
    let mut total = 0;
    for (position, (key, value)) in members.clone().enumerate() {
        let found = sort_kind(value, &sort.field);
        if found.is_some_and(|found| *kind.get_or_insert(found) != found) {
            // A second kind of sort value: the order may not be total from
            // here on (see `SortKind`), and a heap cannot select by an order
            // with a cycle in it. Give the selection up and read the first
            // rows off the full sort, which is the order asked for whatever
            // the comparator does.
            let rows = sorted_members(members, sort);
            #[cfg(test)]
            SELECTION_HELD.with(|held| held.set(held.get().max(rows.len())));
            return visit_first_in_order(
                rows.iter().map(|row| (row.key, row.value)),
                limit,
                keep,
                visit,
            );
        }
        total += 1;
        let candidate = Ranked {
            sort,
            member: Member::new(key, value),
            position,
        };
        if first.len() < limit {
            if keep(value) {
                first.push(candidate);
                #[cfg(test)]
                SELECTION_HELD.with(|held| held.set(held.get().max(first.len())));
            }
        } else if let Some(mut last) = first.peek_mut() {
            if candidate < *last && keep(value) {
                *last = candidate;
            }
        }
    }
    for row in first.into_sorted_vec() {
        if visit(row.member.key, row.member.value).is_break() {
            break;
        }
    }
    total
}

/// An entity of a sorted subscription, as the sort compares it.
struct Member<'a> {
    key: &'a str,
    value: &'a Value,
    /// The entity key's collation key, built the first time a tie on the
    /// sort value asks for it and kept from then on: a comparison that ties
    /// would build it again otherwise, and one that does not tie never
    /// needs it.
    collation: OnceCell<CollationKey>,
}

impl<'a> Member<'a> {
    fn new(key: &'a str, value: &'a Value) -> Self {
        Self {
            key,
            value,
            collation: OnceCell::new(),
        }
    }

    fn collation(&self) -> &CollationKey {
        self.collation.get_or_init(|| collation_key(self.key))
    }
}

/// The order of a sorted subscription: `Less` when `left` comes before
/// `right`. The one comparator of the full sort in [`list_query_raw`] and of
/// the selection in [`visit_first_raw`].
fn compare_members(sort: &SortConfig, left: &Member<'_>, right: &Member<'_>) -> Ordering {
    let left_value = ranked_value(left.value, &sort.field);
    let right_value = ranked_value(right.value, &sort.field);
    let order = match (left_value, right_value) {
        // No sort value: after every ranked entity in both
        // directions (canonical §5); `desc` does not flip it.
        (None, None) => Ordering::Equal,
        (None, Some(_)) => Ordering::Greater,
        (Some(_), None) => Ordering::Less,
        (Some(_), Some(_)) => {
            let order = compare_at_path(left.value, right.value, &sort.field);
            match sort.order {
                SortOrder::Asc => order,
                SortOrder::Desc => order.reverse(),
            }
        }
    };
    // query-store.ts:387 breaks ties on the entity key with
    // `localeCompare`, ascending, *after* the desc negation.
    order.then_with(|| left.collation().cmp(right.collation()))
}

/// A member in a sorted read's selection, ordered as the full sort places
/// it: by [`compare_members`], and where that calls two members equal, by
/// their place in the membership, which is how the stable sort leaves them.
/// So the greatest of a set is the one the full sort puts last.
struct Ranked<'a> {
    sort: &'a SortConfig,
    member: Member<'a>,
    /// Where the member comes in the membership.
    position: usize,
}

impl Ord for Ranked<'_> {
    fn cmp(&self, other: &Self) -> Ordering {
        compare_members(self.sort, &self.member, &other.member)
            .then(self.position.cmp(&other.position))
    }
}

impl PartialOrd for Ranked<'_> {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl PartialEq for Ranked<'_> {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}

impl Eq for Ranked<'_> {}

fn compare_at_path(left: &Value, right: &Value, path: &[String]) -> Ordering {
    let left = value_at_path(left, path);
    let right = value_at_path(right, path);
    match (left, right) {
        (Some(Value::Null) | None, Some(Value::Null) | None) => Ordering::Equal,
        (Some(Value::Null) | None, _) => Ordering::Less,
        (_, Some(Value::Null) | None) => Ordering::Greater,
        (Some(Value::Bool(left)), Some(Value::Bool(right))) => left.cmp(right),
        (Some(Value::Number(left)), Some(Value::Number(right))) => left
            .as_f64()
            .partial_cmp(&right.as_f64())
            .unwrap_or(Ordering::Equal),
        // query-store.ts:64 falls through to `String(left).localeCompare(...)`,
        // so both string branches collate rather than compare bytes.
        (Some(Value::String(left)), Some(Value::String(right))) => locale_compare(left, right),
        (Some(left), Some(right)) => locale_compare(&left.to_string(), &right.to_string()),
    }
}

fn value_at_path<'a>(value: &'a Value, path: &[String]) -> Option<&'a Value> {
    path.iter()
        .try_fold(value, |current, segment| current.get(segment))
}

/// The sort value at `path`, or `None` when it is missing or `null`.
fn ranked_value<'a>(value: &'a Value, path: &[String]) -> Option<&'a Value> {
    value_at_path(value, path).filter(|value| !value.is_null())
}

/// The kind of a ranked sort value, as [`compare_at_path`] tells kinds
/// apart. Among values of one kind its rule is a total preorder, because it
/// compares them through something that is totally ordered:
///
/// - two numbers through `as_f64`, which never gives NaN, so numbers that
///   convert to the same `f64` tie (`0` and `-0.0` among them) and the rest
///   are in numeric order;
/// - two strings through their collation keys;
/// - two booleans as `false < true`;
/// - any two arrays or objects through the collation keys of their JSON
///   text.
///
/// Ties are then transitive as well, and behind them come the entity key's
/// collation key and the place in the membership, so [`Ranked`] is a total
/// order while every sort value is of one kind. A missing or `null` sort
/// value has no kind: it ranks after every other by a rule of its own.
///
/// Between two kinds the rule is the collation of the values' JSON text,
/// which need not agree with the order inside a kind: `-0.0 < "x"` and
/// `"x" < 0` by their text, while `-0.0` and `0` tie as numbers. Once the
/// entity keys put `0` before `-0.0` that is a cycle, and a heap cannot
/// select by an order with a cycle in it.
#[derive(Clone, Copy, PartialEq, Eq)]
enum SortKind {
    Number,
    String,
    Bool,
    /// An array or an object.
    Other,
}

/// The kind of the sort value at `path`, or `None` when it is missing or
/// `null`.
fn sort_kind(value: &Value, path: &[String]) -> Option<SortKind> {
    Some(match value_at_path(value, path)? {
        Value::Null => return None,
        Value::Number(_) => SortKind::Number,
        Value::String(_) => SortKind::String,
        Value::Bool(_) => SortKind::Bool,
        Value::Array(_) | Value::Object(_) => SortKind::Other,
    })
}

fn prune_unreferenced(state: &mut StoreState, view: &str, candidates: &[String]) {
    let referenced: HashSet<&str> = state
        .queries
        .values()
        .filter(|query| query.effective_query.view == view)
        .flat_map(|query| query.membership.iter().map(String::as_str))
        .collect();
    if let Some(view_data) = state.views.get_mut(view) {
        for key in candidates {
            if !referenced.contains(key.as_str()) {
                view_data.remove(key);
            }
        }
    }
}

fn enforce_max_entries(state: &mut StoreState, view: &str, max: Option<usize>) {
    let Some(max) = max else {
        return;
    };
    let referenced: HashSet<String> = state
        .queries
        .values()
        .filter(|query| query.effective_query.view == view)
        .flat_map(|query| query.membership.iter().cloned())
        .collect();
    let Some(view_data) = state.views.get_mut(view) else {
        return;
    };
    while view_data.entities.len() > max {
        let Some(index) = view_data
            .access_order
            .iter()
            .position(|key| !referenced.contains(key))
        else {
            break;
        };
        let key = view_data
            .access_order
            .remove(index)
            .expect("access order index exists");
        view_data.entities.remove(&key);
        view_data.seqs.remove(&key);
        view_data.versions.remove(&key);
        view_data.remember_evicted(key, max);
    }
}

fn protocol_error(subscription_id: Option<&str>, message: &str) -> AreteError {
    AreteError::Protocol {
        message: message.to_string(),
        subscription_id: subscription_id.map(str::to_string),
    }
}

impl Default for SharedStore {
    fn default() -> Self {
        Self::new()
    }
}

impl Clone for SharedStore {
    fn clone(&self) -> Self {
        Self {
            state: self.state.clone(),
            updates_tx: self.updates_tx.clone(),
            ready_tx: self.ready_tx.clone(),
            ready_rx: self.ready_rx.clone(),
            config: self.config.clone(),
            replayable: self.replayable.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::subscription::PROTOCOL_VERSION;
    use serde_json::json;

    async fn store_with_sorted_list(keys: &[&str], sort: SortConfig) -> (SharedStore, String) {
        // Every row ties on `rank`, so ordering is decided purely by the
        // entity-key tie-break — the common no-`_seq` case.
        let rows = keys
            .iter()
            .map(|key| ((*key).to_string(), json!({"owner": *key, "rank": 1})))
            .collect();
        store_with_list(rows, Some(sort)).await
    }

    /// A store whose list subscription holds `rows`, in that order of
    /// arrival, ordered by the server's `sort` if there is one.
    async fn store_with_list(
        rows: Vec<(String, Value)>,
        sort: Option<SortConfig>,
    ) -> (SharedStore, String) {
        let store = SharedStore::new();
        let subscription_id = "sub-1";
        store
            .register_subscription(
                subscription_id,
                SubscriptionQuery::new("Account/list"),
                true,
            )
            .await
            .unwrap();
        store
            .apply_frame(ServerFrame::Subscribed {
                protocol_version: PROTOCOL_VERSION,
                subscription_id: subscription_id.to_string(),
                query: SubscriptionQuery::new("Account/list"),
                mode: Mode::List,
                sort,
                replay_window: None,
                whole_entities: true,
            })
            .await
            .unwrap();
        store
            .apply_frame(ServerFrame::Snapshot {
                protocol_version: PROTOCOL_VERSION,
                subscription_id: subscription_id.to_string(),
                snapshot_id: "snap-1".to_string(),
                authoritative: true,
                mode: Mode::List,
                entity: "Account/list".to_string(),
                key: None,
                data: rows
                    .into_iter()
                    .map(|(key, data)| SnapshotEntity { key, data })
                    .collect(),
                complete: true,
            })
            .await
            .unwrap();
        (store, subscription_id.to_string())
    }

    async fn owners(store: &SharedStore, subscription_id: &str) -> Vec<String> {
        store
            .list_for_subscription::<Value>(subscription_id)
            .await
            .into_iter()
            .map(|row| row["owner"].as_str().unwrap().to_string())
            .collect()
    }

    /// Regression: the entity-key tie-break must use `localeCompare`, not bytes.
    ///
    /// Byte order yields `["Bqq", "Zap1", "aBc1", "apple"]` (all uppercase
    /// first); TypeScript's `leftKey.localeCompare(rightKey)` yields
    /// `["aBc1", "apple", "Bqq", "Zap1"]`. Mixed-case base58 addresses hit this
    /// constantly.
    #[tokio::test]
    async fn list_key_tie_break_uses_collation_not_byte_order() {
        let (store, subscription_id) = store_with_sorted_list(
            &["Zap1", "aBc1", "Bqq", "apple"],
            SortConfig {
                field: vec!["rank".to_string()],
                order: SortOrder::Asc,
            },
        )
        .await;

        assert_eq!(
            owners(&store, &subscription_id).await,
            ["aBc1", "apple", "Bqq", "Zap1"]
        );
    }

    /// The tie-break stays ascending under `order: desc`, matching
    /// `query-store.ts:387` where it is applied after the desc negation.
    #[tokio::test]
    async fn list_key_tie_break_is_ascending_even_when_sort_is_desc() {
        let (store, subscription_id) = store_with_sorted_list(
            &["Zap1", "aBc1", "Bqq", "apple"],
            SortConfig {
                field: vec!["rank".to_string()],
                order: SortOrder::Desc,
            },
        )
        .await;

        assert_eq!(
            owners(&store, &subscription_id).await,
            ["aBc1", "apple", "Bqq", "Zap1"]
        );
    }

    /// A registered (not yet acknowledged) subscription, which is all
    /// `apply_live` requires — the Python `Harness` registers the same way.
    async fn register(store: &SharedStore, subscription_id: &str, query: SubscriptionQuery) {
        store
            .register_subscription(subscription_id, query, true)
            .await
            .unwrap();
    }

    /// Acknowledge a `Thing/state` subscription, as a server that does or
    /// does not promise whole entities.
    async fn acknowledge(store: &SharedStore, subscription_id: &str, whole_entities: bool) {
        store
            .apply_frame(ServerFrame::Subscribed {
                protocol_version: PROTOCOL_VERSION,
                subscription_id: subscription_id.to_string(),
                query: SubscriptionQuery::new("Thing/state"),
                mode: Mode::State,
                sort: None,
                replay_window: None,
                whole_entities,
            })
            .await
            .unwrap();
    }

    fn live_frame(
        subscription_id: &str,
        operation: Operation,
        key: &str,
        data: Value,
        append: Vec<String>,
        seq: Option<&str>,
    ) -> ServerFrame {
        let subscription_id = subscription_id.to_string();
        let entity = "Thing/state".to_string();
        let key = key.to_string();
        let seq = seq.map(str::to_string);
        match operation {
            Operation::Upsert => ServerFrame::Upsert {
                protocol_version: PROTOCOL_VERSION,
                subscription_id,
                mode: Mode::State,
                entity,
                key,
                data,
                append,
                seq,
                offset: None,
            },
            Operation::Patch => ServerFrame::Patch {
                protocol_version: PROTOCOL_VERSION,
                subscription_id,
                mode: Mode::State,
                entity,
                key,
                data,
                append,
                seq,
                offset: None,
            },
            other => panic!("unsupported live frame operation {other:?}"),
        }
    }

    fn upsert(subscription_id: &str, key: &str, data: Value, seq: Option<&str>) -> ServerFrame {
        live_frame(subscription_id, Operation::Upsert, key, data, vec![], seq)
    }

    fn patch(
        subscription_id: &str,
        key: &str,
        data: Value,
        append: Vec<String>,
        seq: Option<&str>,
    ) -> ServerFrame {
        live_frame(subscription_id, Operation::Patch, key, data, append, seq)
    }

    async fn entity(store: &SharedStore, key: &str) -> Option<Value> {
        store.get::<Value>("Thing/state", key).await
    }

    /// Mirrors `test_stale_sequence_upsert_keeps_newer_entity`
    /// (`python/arete-sdk/tests/test_store.py:420`).
    #[tokio::test]
    async fn stale_sequence_upsert_keeps_newer_entity() {
        let store = SharedStore::new();
        register(&store, "s", SubscriptionQuery::new("Thing/state")).await;

        store
            .apply_frame(upsert(
                "s",
                "k",
                json!({"v": "new"}),
                Some("50:000000000002"),
            ))
            .await
            .unwrap();
        store
            .apply_frame(upsert(
                "s",
                "k",
                json!({"v": "old"}),
                Some("50:000000000001"),
            ))
            .await
            .unwrap();

        assert_eq!(entity(&store, "k").await, Some(json!({"v": "new"})));
    }

    /// Mirrors `test_stale_sequence_patch_does_not_remerge`
    /// (`python/arete-sdk/tests/test_store.py:397`). The append path is the
    /// reason a re-merge is not merely redundant: it would duplicate elements.
    #[tokio::test]
    async fn stale_sequence_patch_does_not_remerge() {
        let store = SharedStore::new();
        register(&store, "s", SubscriptionQuery::new("Thing/state")).await;

        store
            .apply_frame(upsert(
                "s",
                "k",
                json!({"values": ["a"]}),
                Some("50:000000000001"),
            ))
            .await
            .unwrap();
        store
            .apply_frame(patch(
                "s",
                "k",
                json!({"values": ["b"]}),
                vec!["values".to_string()],
                Some("49:000000000001"),
            ))
            .await
            .unwrap();

        assert_eq!(entity(&store, "k").await, Some(json!({"values": ["a"]})));
    }

    /// A stale upsert still grants membership to a subscription that did not
    /// have the key, and the update it emits carries the newer cached value —
    /// late subscribers converge on the authoritative entity instead of the
    /// replayed one (`frame-processor.ts:635-649`).
    #[tokio::test]
    async fn stale_sequence_upsert_adds_membership_with_cached_value() {
        let store = SharedStore::new();
        register(&store, "first", SubscriptionQuery::new("Thing/state")).await;
        register(
            &store,
            "second",
            SubscriptionQuery::new("Thing/state").with_filter("status", "open"),
        )
        .await;

        store
            .apply_frame(upsert(
                "first",
                "k",
                json!({"v": "new"}),
                Some("50:000000000002"),
            ))
            .await
            .unwrap();
        assert!(store.keys_for_subscription("second").await.is_empty());

        let mut updates = store.subscribe();
        store
            .apply_frame(upsert(
                "second",
                "k",
                json!({"v": "old"}),
                Some("50:000000000001"),
            ))
            .await
            .unwrap();

        assert_eq!(store.keys_for_subscription("second").await, ["k"]);
        assert_eq!(entity(&store, "k").await, Some(json!({"v": "new"})));
        let StoreEvent::Update(update) = updates.try_recv().unwrap() else {
            panic!("expected an update")
        };
        assert_eq!(update.subscription_id, "second");
        assert_eq!(update.data, Some(json!({"v": "new"})));
        // `createRichUpdate(key, null, previousValue)` — a `created` update.
        assert_eq!(update.previous, None);
    }

    /// The comparison is `<= 0`, so an exact replay of the stored sequence is a
    /// duplicate and is dropped just like an older one.
    #[tokio::test]
    async fn equal_sequence_is_treated_as_duplicate() {
        let store = SharedStore::new();
        register(&store, "s", SubscriptionQuery::new("Thing/state")).await;

        store
            .apply_frame(upsert("s", "k", json!({"v": "first"}), Some("50:0001")))
            .await
            .unwrap();
        store
            .apply_frame(upsert("s", "k", json!({"v": "replay"}), Some("50:0001")))
            .await
            .unwrap();

        assert_eq!(entity(&store, "k").await, Some(json!({"v": "first"})));
    }

    /// A frame without `seq` is never stale: with no sequence to compare, the
    /// newest frame always wins.
    #[tokio::test]
    async fn frame_without_seq_is_never_stale() {
        let store = SharedStore::new();
        register(&store, "s", SubscriptionQuery::new("Thing/state")).await;

        store
            .apply_frame(upsert("s", "k", json!({"v": "first"}), Some("50:0009")))
            .await
            .unwrap();
        store
            .apply_frame(upsert("s", "k", json!({"v": "second"}), None))
            .await
            .unwrap();
        assert_eq!(entity(&store, "k").await, Some(json!({"v": "second"})));

        // The unsequenced write leaves the tracked sequence intact, so the
        // guard stays armed and a later older frame is still rejected.
        store
            .apply_frame(upsert("s", "k", json!({"v": "third"}), Some("50:0001")))
            .await
            .unwrap();
        assert_eq!(entity(&store, "k").await, Some(json!({"v": "second"})));
    }

    /// An unversioned frame falls back to the `seq` rule and keeps the
    /// version the entity already had, so a later frame from before it is
    /// still caught. Mirrors `test_an_unversioned_frame_keeps_the_tracked_version`.
    #[tokio::test]
    async fn an_unversioned_frame_keeps_the_tracked_version() {
        let store = SharedStore::new();
        register(&store, "s", SubscriptionQuery::new("Thing/state")).await;

        store
            .apply_frame(upsert(
                "s",
                "k",
                json!({"v": "first", "_version": "3f9a2c1d:5"}),
                Some("50:000000000009"),
            ))
            .await
            .unwrap();
        store
            .apply_frame(patch(
                "s",
                "k",
                json!({"w": "second"}),
                vec![],
                Some("51:000000000001"),
            ))
            .await
            .unwrap();
        store
            .apply_frame(patch(
                "s",
                "k",
                json!({"v": "stale", "_version": "3f9a2c1d:4"}),
                vec![],
                Some("52:000000000001"),
            ))
            .await
            .unwrap();

        let stored = entity(&store, "k").await.unwrap();
        assert_eq!(
            (&stored["v"], &stored["w"]),
            (&json!("first"), &json!("second"))
        );
    }

    /// A version that does not parse cannot be ordered, so it never makes a
    /// frame stale.
    #[tokio::test]
    async fn a_version_that_does_not_parse_is_never_stale() {
        let store = SharedStore::new();
        register(&store, "s", SubscriptionQuery::new("Thing/state")).await;

        store
            .apply_frame(upsert(
                "s",
                "k",
                json!({"v": 1, "_version": "3f9a2c1d:5"}),
                Some("50:000000000001"),
            ))
            .await
            .unwrap();
        store
            .apply_frame(patch(
                "s",
                "k",
                json!({"v": 2, "_version": "not-a-version"}),
                vec![],
                Some("50:000000000001"),
            ))
            .await
            .unwrap();

        assert_eq!(entity(&store, "k").await.unwrap()["v"], 2);
    }

    /// `_seq` inside the payload is the fallback sequence source
    /// (`extractSeq`), and a patch with no sequence of its own inherits the
    /// entity's (`frame-processor.ts:721`) — so a later stale frame is still
    /// caught.
    #[tokio::test]
    async fn payload_seq_is_tracked_and_patch_inherits_it() {
        let store = SharedStore::new();
        register(&store, "s", SubscriptionQuery::new("Thing/state")).await;

        store
            .apply_frame(upsert(
                "s",
                "k",
                json!({"v": "new", "_seq": "50:0005"}),
                None,
            ))
            .await
            .unwrap();
        store
            .apply_frame(patch("s", "k", json!({"extra": true}), vec![], None))
            .await
            .unwrap();
        store
            .apply_frame(upsert("s", "k", json!({"v": "old"}), Some("50:0004")))
            .await
            .unwrap();

        assert_eq!(
            entity(&store, "k").await,
            Some(json!({"v": "new", "_seq": "50:0005", "extra": true})),
        );
    }

    /// Snapshot rows keep bypassing the guard: they are authoritative
    /// replacements (`handleSnapshotFrameWithoutEnforce`, `frame-processor.ts:588`).
    #[tokio::test]
    async fn snapshot_rows_replace_regardless_of_sequence() {
        let store = SharedStore::new();
        register(&store, "s", SubscriptionQuery::new("Thing/state")).await;
        store
            .apply_frame(upsert("s", "k", json!({"v": "live"}), Some("50:0009")))
            .await
            .unwrap();

        store
            .apply_frame(ServerFrame::Snapshot {
                protocol_version: PROTOCOL_VERSION,
                subscription_id: "s".to_string(),
                snapshot_id: "snap-1".to_string(),
                authoritative: true,
                mode: Mode::State,
                entity: "Thing/state".to_string(),
                key: None,
                data: vec![SnapshotEntity {
                    key: "k".to_string(),
                    data: json!({"v": "snapshot", "_seq": "50:0001"}),
                }],
                complete: true,
            })
            .await
            .unwrap();

        assert_eq!(
            entity(&store, "k").await,
            Some(json!({"v": "snapshot", "_seq": "50:0001"})),
        );
    }

    /// A patch for a key the store never received is not an entity: nothing
    /// is stored, no sequence is tracked, no membership or update appears,
    /// and the next full `upsert` is accepted as the entity.
    #[tokio::test]
    async fn a_patch_for_an_unknown_key_is_discarded() {
        let store = SharedStore::new();
        register(&store, "s", SubscriptionQuery::new("Thing/state")).await;
        acknowledge(&store, "s", true).await;
        let mut updates = store.subscribe();

        store
            .apply_frame(patch(
                "s",
                "k",
                json!({"count": 2}),
                vec![],
                Some("50:0009"),
            ))
            .await
            .unwrap();

        assert_eq!(entity(&store, "k").await, None);
        assert!(store.keys_for_subscription("s").await.is_empty());
        assert!(updates.try_recv().is_err(), "no update for a fragment");

        // The discarded patch left no sequence behind to reject this with.
        store
            .apply_frame(upsert(
                "s",
                "k",
                json!({"name": "k", "count": 1}),
                Some("50:0001"),
            ))
            .await
            .unwrap();
        assert_eq!(
            entity(&store, "k").await,
            Some(json!({"name": "k", "count": 1}))
        );
        assert_eq!(store.keys_for_subscription("s").await, ["k"]);

        // Once held, patches merge again.
        store
            .apply_frame(patch(
                "s",
                "k",
                json!({"count": 2}),
                vec![],
                Some("50:0002"),
            ))
            .await
            .unwrap();
        assert_eq!(
            entity(&store, "k").await,
            Some(json!({"name": "k", "count": 2}))
        );
    }

    /// A key evicted to stay under `max_entries_per_view` is no longer held,
    /// so a patch for it is discarded rather than rebuilding a fragment.
    #[tokio::test]
    async fn a_patch_for_an_evicted_key_is_discarded() {
        let store = SharedStore::with_config(StoreConfig {
            max_entries_per_view: Some(1),
        });
        register(&store, "s", SubscriptionQuery::new("Thing/state")).await;
        acknowledge(&store, "s", true).await;
        store
            .apply_frame(upsert("s", "a", json!({"name": "a"}), Some("50:0001")))
            .await
            .unwrap();
        store
            .apply_frame(ServerFrame::Remove {
                protocol_version: PROTOCOL_VERSION,
                subscription_id: "s".to_string(),
                mode: Mode::State,
                entity: "Thing/state".to_string(),
                key: "a".to_string(),
                data: Value::Null,
                seq: None,
                offset: None,
            })
            .await
            .unwrap();
        // "b" pushes the unreferenced "a" out.
        store
            .apply_frame(upsert("s", "b", json!({"name": "b"}), Some("50:0002")))
            .await
            .unwrap();
        assert_eq!(entity(&store, "a").await, None);

        store
            .apply_frame(patch(
                "s",
                "a",
                json!({"count": 9}),
                vec![],
                Some("50:0003"),
            ))
            .await
            .unwrap();
        assert_eq!(entity(&store, "a").await, None);
        assert_eq!(store.keys_for_subscription("s").await, ["b"]);
        assert!(
            store.state.read().await.views["Thing/state"]
                .evicted
                .contains("a"),
            "remembered as evicted, so the drop is reported as such"
        );
    }

    /// An older server may send a key's first change as a patch (after a
    /// truncated or disabled snapshot); without the whole-entity promise that
    /// patch is all there is, so it is stored.
    #[tokio::test]
    async fn a_server_without_the_guarantee_keeps_the_patch() {
        let store = SharedStore::new();
        register(&store, "s", SubscriptionQuery::new("Thing/state")).await;
        acknowledge(&store, "s", false).await;
        store
            .apply_frame(patch(
                "s",
                "k",
                json!({"count": 2}),
                vec![],
                Some("50:0009"),
            ))
            .await
            .unwrap();
        assert_eq!(entity(&store, "k").await, Some(json!({"count": 2})));
        assert_eq!(store.keys_for_subscription("s").await, ["k"]);
    }

    #[test]
    fn the_evicted_key_memory_is_bounded() {
        let mut view = ViewData::default();
        for key in ["a", "b", "c"] {
            view.remember_evicted(key.to_string(), 2);
        }
        assert!(!view.evicted.contains("a"));
        assert!(view.evicted.contains("b") && view.evicted.contains("c"));
        view.insert("b".to_string(), json!({}), None, None);
        assert!(!view.evicted.contains("b"), "held again");
    }

    /// Tape records are events, not entity state: a consumer resuming from a
    /// cursor holds what came before it, so they are applied even for a key
    /// this store has not seen.
    #[tokio::test]
    async fn a_tape_record_for_an_unknown_key_is_still_delivered() {
        let store = SharedStore::new();
        register(&store, "s", SubscriptionQuery::new("Thing/state")).await;
        let mut updates = store.subscribe();
        store
            .apply_frame(ServerFrame::Patch {
                protocol_version: PROTOCOL_VERSION,
                subscription_id: "s".to_string(),
                mode: Mode::Append,
                entity: "Thing/state".to_string(),
                key: "pool1".to_string(),
                data: json!({"amount": 100}),
                append: vec![],
                seq: Some("381471241:000000000007".to_string()),
                offset: Some(4209),
            })
            .await
            .unwrap();

        let StoreEvent::Update(update) = updates.try_recv().unwrap() else {
            panic!("expected an update")
        };
        assert_eq!(update.key, "pool1");
        assert_eq!(update.patch, Some(json!({"amount": 100})));
    }

    /// An entity without a sort value never outranks one that has it, in
    /// either direction (canonical §5).
    #[tokio::test]
    async fn entities_without_a_sort_value_sort_last_in_both_directions() {
        for (order, ranked) in [(SortOrder::Desc, ["b", "a"]), (SortOrder::Asc, ["a", "b"])] {
            let store = SharedStore::new();
            let subscription_id = "sub-1";
            store
                .register_subscription(
                    subscription_id,
                    SubscriptionQuery::new("Account/list"),
                    true,
                )
                .await
                .unwrap();
            store
                .apply_frame(ServerFrame::Subscribed {
                    protocol_version: PROTOCOL_VERSION,
                    subscription_id: subscription_id.to_string(),
                    query: SubscriptionQuery::new("Account/list"),
                    mode: Mode::List,
                    sort: Some(SortConfig {
                        field: vec!["rank".to_string()],
                        order,
                    }),
                    replay_window: None,
                    whole_entities: true,
                })
                .await
                .unwrap();
            let rows = [
                ("nil", json!({"owner": "nil", "rank": null})),
                ("a", json!({"owner": "a", "rank": 1})),
                ("none", json!({"owner": "none"})),
                ("b", json!({"owner": "b", "rank": 2})),
            ];
            store
                .apply_frame(ServerFrame::Snapshot {
                    protocol_version: PROTOCOL_VERSION,
                    subscription_id: subscription_id.to_string(),
                    snapshot_id: "snap-1".to_string(),
                    authoritative: true,
                    mode: Mode::List,
                    entity: "Account/list".to_string(),
                    key: None,
                    data: rows
                        .iter()
                        .map(|(key, data)| SnapshotEntity {
                            key: (*key).to_string(),
                            data: data.clone(),
                        })
                        .collect(),
                    complete: true,
                })
                .await
                .unwrap();

            assert_eq!(
                owners(&store, subscription_id).await,
                [ranked[0], ranked[1], "nil", "none"],
                "{order:?}"
            );
        }
    }

    /// Regression: string sort-field values collate too (`query-store.ts:64`).
    #[tokio::test]
    async fn string_sort_field_uses_collation_not_byte_order() {
        assert_eq!(
            compare_at_path(
                &json!({"label": "état"}),
                &json!({"label": "zone"}),
                &["label".to_string()],
            ),
            Ordering::Less,
        );
        // The `to_string()` fallback (non-scalar values) collates as well.
        assert_eq!(
            compare_at_path(
                &json!({"label": ["état"]}),
                &json!({"label": ["zone"]}),
                &["label".to_string()],
            ),
            Ordering::Less,
        );
    }

    /// `visit_subscription_first` reads the entities `list_for_subscription`
    /// copies, in the same order, stops when told to, and still reports how
    /// many there are. For a sorted subscription and an unsorted one.
    #[tokio::test]
    async fn visiting_a_subscription_follows_its_order_and_stops_when_told() {
        let (sorted, sorted_id) = store_with_sorted_list(
            &["Zap1", "aBc1", "Bqq", "apple"],
            SortConfig {
                field: vec!["rank".to_string()],
                order: SortOrder::Asc,
            },
        )
        .await;
        let unsorted = SharedStore::new();
        register(&unsorted, "s", SubscriptionQuery::new("Thing/state")).await;
        for key in ["Zap1", "aBc1", "Bqq", "apple"] {
            unsorted
                .apply_frame(upsert("s", key, json!({"owner": key}), None))
                .await
                .unwrap();
        }

        for (store, subscription_id, order) in [
            (
                &sorted,
                sorted_id.as_str(),
                ["aBc1", "apple", "Bqq", "Zap1"],
            ),
            // A live upsert puts its key at the head of the membership.
            (&unsorted, "s", ["apple", "Bqq", "aBc1", "Zap1"]),
        ] {
            assert_eq!(owners(store, subscription_id).await, order);
            for stop_after in [1, 2, 4, 9] {
                let mut seen = Vec::new();
                let total = store
                    .visit_subscription_first(
                        subscription_id,
                        usize::MAX,
                        |_| true,
                        |key, value| {
                            assert_eq!(value["owner"], key);
                            seen.push(key.to_string());
                            if seen.len() == stop_after {
                                ControlFlow::Break(())
                            } else {
                                ControlFlow::Continue(())
                            }
                        },
                    )
                    .await;
                assert_eq!(total, 4, "the count does not depend on where it stopped");
                assert_eq!(seen, order[..stop_after.min(4)], "{stop_after}");
            }

            let total = store
                .visit_subscription_first(
                    "unknown",
                    usize::MAX,
                    |_| panic!("nothing to keep"),
                    |_, _| panic!("nothing to visit"),
                )
                .await;
            assert_eq!(total, 0);
        }
    }

    /// Rows for the bounded reads: keys in mixed case, a numeric sort value
    /// `num` and a string one `label`, each repeated across rows and missing
    /// from some (`num` is also `null` on some), and `n` to pick rows by.
    fn mixed_rows() -> Vec<(String, Value)> {
        const NAMES: [&str; 5] = ["Zap", "aBc", "Bqq", "apple", "état"];
        const LABELS: [&str; 5] = ["zone", "état", "Alpha", "alpha", "beta"];
        let mut rows: Vec<(String, Value)> = (0..36usize)
            .map(|n| {
                let key = format!("{}{}", NAMES[n % 5], (n * 7) % 36);
                let mut data = json!({"owner": key, "n": n});
                match n % 9 {
                    4 => {}
                    7 => data["num"] = Value::Null,
                    _ => data["num"] = json!((n * 7) % 10),
                }
                if n % 4 != 3 {
                    data["label"] = json!(LABELS[(n * 3) % 5]);
                }
                (key, data)
            })
            .collect();
        // Two pairs of keys that differ by a zero-width space, which
        // collation ignores, with the same sort values: the comparator calls
        // the two of a pair equal, so only their place in the membership
        // orders them.
        for (at, key, n) in [
            (5, "t\u{200b}ie", 36),
            (20, "tie", 39),
            (11, "same", 40),
            (30, "sa\u{200b}me", 41),
        ] {
            let data = json!({"owner": key, "n": n, "num": 3, "label": "beta"});
            rows.insert(at, (key.to_string(), data));
        }
        rows
    }

    /// `visit_subscription_first` visits exactly the first `limit` rows its
    /// `keep` accepts of the order `list_for_subscription` returns, each
    /// where the view stores it, and counts the whole subscription. For
    /// unsorted and sorted subscriptions (numeric and string sort values,
    /// both directions, and a sort field no row has), limits from 0 to past
    /// the membership, and a `keep` of everything, nothing and a third.
    #[tokio::test]
    async fn a_bounded_read_visits_the_first_kept_rows_of_the_full_order() {
        assert_eq!(collation_key("tie"), collation_key("t\u{200b}ie"));
        assert_eq!(collation_key("same"), collation_key("sa\u{200b}me"));
        let rows = mixed_rows();
        type Keep = fn(&Value) -> bool;
        let keeps: [(&str, Keep); 3] = [
            ("all", |_| true),
            ("none", |_| false),
            ("every third", |row| row["n"].as_u64().unwrap() % 3 == 0),
        ];

        for sort in [
            None,
            Some(("num", SortOrder::Asc)),
            Some(("num", SortOrder::Desc)),
            Some(("label", SortOrder::Asc)),
            Some(("label", SortOrder::Desc)),
            Some(("absent", SortOrder::Asc)),
        ] {
            let sort = sort.map(|(field, order)| SortConfig {
                field: vec![field.to_string()],
                order,
            });
            let (store, subscription_id) = store_with_list(rows.clone(), sort.clone()).await;
            let listed: Vec<Value> = store.list_for_subscription(&subscription_id).await;
            assert_eq!(listed.len(), rows.len());

            for (name, keep) in keeps {
                for limit in [0, 1, 3, 7, rows.len(), rows.len() + 1, usize::MAX] {
                    let expected: Vec<&str> = listed
                        .iter()
                        .filter(|row| keep(row))
                        .take(limit)
                        .map(|row| row["owner"].as_str().unwrap())
                        .collect();
                    let mut seen = Vec::new();
                    let mut places = Vec::new();
                    let total = store
                        .visit_subscription_first(&subscription_id, limit, keep, |key, value| {
                            assert_eq!(value["owner"], key);
                            seen.push(key.to_string());
                            places.push(std::ptr::from_ref(value));
                            ControlFlow::Continue(())
                        })
                        .await;
                    assert_eq!(total, rows.len(), "{sort:?}, {name}, limit {limit}");
                    assert_eq!(seen, expected, "{sort:?}, {name}, limit {limit}");

                    let state = store.state.read().await;
                    let stored = &state.views["Account/list"].entities;
                    for (key, place) in seen.iter().zip(places) {
                        assert!(std::ptr::eq(place, &stored[key]), "{key} was copied");
                    }
                }
            }
        }
    }

    /// The most members a sorted read held since the last call: its
    /// selection, or the whole membership when it read the full sort.
    fn selection_held() -> usize {
        SELECTION_HELD.with(|held| held.replace(0))
    }

    /// A sorted read does not index its membership: over 5,000 members it
    /// holds `limit` of them at most, and offers `keep` only the members
    /// that sort before the last one it holds, as it reaches them.
    #[tokio::test]
    async fn a_sorted_read_holds_no_more_than_its_limit() {
        /// The ranks `keep` was asked about, in the order it was asked, and
        /// the keys visited.
        async fn read(
            store: &SharedStore,
            subscription_id: &str,
            limit: usize,
            keep: fn(u64) -> bool,
        ) -> (Vec<u64>, Vec<String>) {
            let mut asked = Vec::new();
            let mut seen = Vec::new();
            let total = store
                .visit_subscription_first(
                    subscription_id,
                    limit,
                    |value| {
                        let rank = value["rank"].as_u64().unwrap();
                        asked.push(rank);
                        keep(rank)
                    },
                    |key, _| {
                        seen.push(key.to_string());
                        ControlFlow::Continue(())
                    },
                )
                .await;
            assert_eq!(total, 5000);
            (asked, seen)
        }

        // `rank` rises as the members arrive, but for two late ones that
        // rank first.
        let rows: Vec<(String, Value)> = (0..5000usize)
            .map(|at| {
                let rank = match at {
                    1000 => 5,
                    3000 => 1,
                    _ => at + 10,
                };
                let key = format!("k{at:04}");
                let data = json!({"owner": key, "rank": rank});
                (key, data)
            })
            .collect();
        let by_rank = |order| {
            Some(SortConfig {
                field: vec!["rank".to_string()],
                order,
            })
        };
        let (rising, rising_id) = store_with_list(rows.clone(), by_rank(SortOrder::Asc)).await;
        let (falling, falling_id) = store_with_list(rows, by_rank(SortOrder::Desc)).await;
        selection_held();

        // The members arrive nearly in the order asked for. The first three
        // fill the selection; of the 4,997 after them `keep` is offered the
        // two that sort before its last row, and in the order they arrive.
        // A read that sorted the membership would offer rank 1 first.
        let (asked, seen) = read(&rising, &rising_id, 3, |_| true).await;
        assert_eq!(seen, ["k3000", "k1000", "k0000"]);
        assert_eq!(asked, [10, 11, 12, 5, 1]);
        assert_eq!(selection_held(), 3, "never more than the limit is held");

        // A member `keep` turns down takes no place in the selection.
        let (asked, seen) = read(&rising, &rising_id, 3, |rank| rank % 2 == 0).await;
        assert_eq!(seen, ["k0000", "k0002", "k0004"]);
        assert_eq!(asked, [10, 11, 12, 13, 14, 5, 1]);
        assert_eq!(selection_held(), 3);

        // The worst order: every member but the two low ones sorts before
        // the last row held when it is reached, so `keep` is offered each of
        // them, and the selection is still three.
        let (asked, seen) = read(&falling, &falling_id, 3, |_| true).await;
        assert_eq!(seen, ["k4999", "k4998", "k4997"]);
        assert_eq!(asked.len(), 4998);
        assert_eq!(selection_held(), 3);

        // A `limit` of 0 holds nothing and asks nothing.
        let (asked, seen) = read(&rising, &rising_id, 0, |_| true).await;
        assert!(asked.is_empty() && seen.is_empty());
        assert_eq!(selection_held(), 0);

        // The mark does count: a read of every row holds every row.
        let (_, seen) = read(&rising, &rising_id, usize::MAX, |_| true).await;
        assert_eq!(seen.len(), 5000);
        assert_eq!(selection_held(), 5000);
    }

    /// The owners a bounded read of `limit` rows visits, `keep` deciding.
    async fn bounded_owners(
        store: &SharedStore,
        subscription_id: &str,
        limit: usize,
        keep: fn(&Value) -> bool,
    ) -> Vec<String> {
        let mut seen = Vec::new();
        store
            .visit_subscription_first(subscription_id, limit, keep, |key, value| {
                assert_eq!(value["owner"], key);
                seen.push(key.to_string());
                ControlFlow::Continue(())
            })
            .await;
        seen
    }

    /// Every order of `items`.
    fn permutations<T: Clone>(items: &[T]) -> Vec<Vec<T>> {
        if items.len() <= 1 {
            return vec![items.to_vec()];
        }
        let mut all = Vec::new();
        for at in 0..items.len() {
            let mut rest = items.to_vec();
            let head = rest.remove(at);
            for mut tail in permutations(&rest) {
                tail.insert(0, head.clone());
                all.push(tail);
            }
        }
        all
    }

    /// Sort values of more than one kind are compared by a rule that can
    /// cycle, and no heap selects by a cycle. A bounded read of them still
    /// visits the first rows of `list_for_subscription`, because it reads
    /// them off the same full sort: in every order of arrival, in both
    /// directions, for every limit.
    #[tokio::test]
    async fn a_bounded_read_of_mixed_sort_values_is_read_off_the_full_sort() {
        // The cycle of the second set below: `-0.0 < "x" < 0` by their JSON
        // text, `0` and `-0.0` tie as numbers, and the keys put `0` first.
        let rank = ["rank".to_string()];
        let compare = |left: Value, right: Value| {
            compare_at_path(&json!({"rank": left}), &json!({"rank": right}), &rank)
        };
        assert_eq!(compare(json!(-0.0), json!("x")), Ordering::Less);
        assert_eq!(compare(json!("x"), json!(0)), Ordering::Less);
        assert_eq!(compare(json!(0), json!(-0.0)), Ordering::Equal);

        for set in [
            // The values of the review that asked for this test.
            [
                ("two", json!(2)),
                ("ten", json!(10)),
                ("eleven", json!("11")),
            ],
            [
                ("b-negative-zero", json!(-0.0)),
                ("c-text", json!("x")),
                ("a-zero", json!(0)),
            ],
        ] {
            for arrival in permutations(&set) {
                let rows: Vec<(String, Value)> = arrival
                    .iter()
                    .map(|(key, rank)| (key.to_string(), json!({"owner": key, "rank": rank})))
                    .collect();
                for order in [SortOrder::Asc, SortOrder::Desc] {
                    let sort = SortConfig {
                        field: vec!["rank".to_string()],
                        order,
                    };
                    let (store, subscription_id) = store_with_list(rows.clone(), Some(sort)).await;
                    let listed = owners(&store, &subscription_id).await;
                    for limit in 1..=rows.len() {
                        selection_held();
                        assert_eq!(
                            bounded_owners(&store, &subscription_id, limit, |_| true).await,
                            listed[..limit],
                            "{arrival:?}, {order:?}, limit {limit}"
                        );
                        assert_eq!(selection_held(), rows.len(), "read off the full sort");
                    }
                }
            }
        }
    }

    /// A bounded read selects, holding `limit` members, while the sort
    /// values it passes are of one kind, whichever kind and with missing
    /// and `null` values among them. One value of another kind and it reads
    /// the full sort instead, to the same rows as the list.
    #[tokio::test]
    async fn a_bounded_read_selects_only_while_its_sort_values_are_of_one_kind() {
        type Rank = fn(usize) -> Value;
        let kinds: [(&str, Rank, Value); 4] = [
            ("numbers", |n| json!((n * 7) % 5), json!("text")),
            ("strings", |n| json!(format!("s{}", (n * 7) % 5)), json!(1)),
            ("booleans", |n| json!(n % 2 == 0), json!(1)),
            (
                "arrays and objects",
                |n| {
                    if n % 2 == 0 {
                        json!([n % 3])
                    } else {
                        json!({"n": n % 3})
                    }
                },
                json!(1),
            ),
        ];
        type Keep = fn(&Value) -> bool;
        let all: Keep = |_| true;
        let even: Keep = |row| row["n"].as_u64().unwrap() % 2 == 0;

        for (name, rank, another) in kinds {
            let one_kind: Vec<(String, Value)> = (0..12usize)
                .map(|n| {
                    let key = format!("k{n:02}");
                    let mut data = json!({"owner": key, "n": n});
                    match n % 6 {
                        4 => {}
                        5 => data["rank"] = Value::Null,
                        _ => data["rank"] = rank(n),
                    }
                    (key, data)
                })
                .collect();
            // The same members and one more, the last to arrive, whose sort
            // value is of another kind.
            let mut mixed = one_kind.clone();
            let data = json!({"owner": "other", "n": 12, "rank": another});
            mixed.push(("other".to_string(), data));

            for order in [SortOrder::Asc, SortOrder::Desc] {
                let sort = Some(SortConfig {
                    field: vec!["rank".to_string()],
                    order,
                });
                for (rows, held_by_a_read_of_two) in [(&one_kind, 2), (&mixed, mixed.len())] {
                    let (store, subscription_id) =
                        store_with_list(rows.clone(), sort.clone()).await;
                    let listed: Vec<Value> = store.list_for_subscription(&subscription_id).await;
                    for (limit, keep) in [(1, even), (2, all), (2, even), (5, even)] {
                        let expected: Vec<&str> = listed
                            .iter()
                            .filter(|row| keep(row))
                            .take(limit)
                            .map(|row| row["owner"].as_str().unwrap())
                            .collect();
                        assert_eq!(
                            bounded_owners(&store, &subscription_id, limit, keep).await,
                            expected,
                            "{name}, {order:?}, limit {limit}"
                        );
                    }
                    selection_held();
                    bounded_owners(&store, &subscription_id, 2, |_| true).await;
                    assert_eq!(selection_held(), held_by_a_read_of_two, "{name}, {order:?}");
                }
            }
        }
    }

    /// `visit_subscription_members` follows the membership as
    /// `keys_for_subscription` returns it, never the sort, and hands over
    /// each member's entity.
    #[tokio::test]
    async fn visiting_members_follows_the_membership_and_stops_when_told() {
        let keys = ["Zap1", "aBc1", "Bqq", "apple"];
        let (store, subscription_id) = store_with_sorted_list(
            &keys,
            SortConfig {
                field: vec!["rank".to_string()],
                order: SortOrder::Asc,
            },
        )
        .await;
        assert_eq!(store.keys_for_subscription(&subscription_id).await, keys);

        for stop_after in [1, 3, 9] {
            let mut seen = Vec::new();
            let total = store
                .visit_subscription_members(&subscription_id, |key, value| {
                    assert_eq!(value.unwrap()["owner"], key);
                    seen.push(key.to_string());
                    if seen.len() == stop_after {
                        ControlFlow::Break(())
                    } else {
                        ControlFlow::Continue(())
                    }
                })
                .await;
            assert_eq!(total, 4);
            assert_eq!(seen, keys[..stop_after.min(4)], "{stop_after}");
        }

        let total = store
            .visit_subscription_members("unknown", |_, _| panic!("nothing to visit"))
            .await;
        assert_eq!(total, 0);
    }

    /// A view read's wait sees a snapshot that lands after its readiness
    /// check and before it waits: the snapshot wakes the wait, so the read
    /// resolves at once instead of waiting out its timeout and reporting an
    /// initial-data timeout. For a list read and a keyed read; the released
    /// `get()` shares the wait.
    #[tokio::test]
    async fn view_read_sees_a_snapshot_landing_between_its_ready_check_and_its_wait() {
        let store = SharedStore::new();
        for (subscription_id, query, mode) in [
            ("list", SubscriptionQuery::new("Thing/list"), Mode::List),
            (
                "keyed",
                SubscriptionQuery::new("Thing/state").with_key("7"),
                Mode::State,
            ),
        ] {
            register(&store, subscription_id, query.clone()).await;
            store
                .apply_frame(ServerFrame::Subscribed {
                    protocol_version: PROTOCOL_VERSION,
                    subscription_id: subscription_id.to_string(),
                    query: query.clone(),
                    mode,
                    sort: None,
                    replay_window: None,
                    whole_entities: true,
                })
                .await
                .unwrap();
            let snapshot = ServerFrame::Snapshot {
                protocol_version: PROTOCOL_VERSION,
                subscription_id: subscription_id.to_string(),
                snapshot_id: "snap-1".to_string(),
                authoritative: true,
                mode,
                entity: query.view.clone(),
                key: query.key.clone(),
                data: vec![SnapshotEntity {
                    key: "7".to_string(),
                    data: json!({"id": "7"}),
                }],
                complete: true,
            };

            let ready = tokio::time::timeout(
                std::time::Duration::from_secs(5),
                store.wait_for_ready(
                    subscription_id,
                    std::time::Duration::from_secs(3600),
                    async {
                        store.apply_frame(snapshot).await.unwrap();
                    },
                ),
            )
            .await
            .unwrap_or_else(|_| {
                panic!("{subscription_id}: the snapshot did not wake the wait, which ran out its timeout")
            });
            assert!(ready, "{subscription_id}: ready");
        }
        assert_eq!(
            store.list_for_subscription::<Value>("list").await,
            [json!({"id": "7"})]
        );
        assert_eq!(
            store.get_for_subscription::<Value>("keyed", "7").await,
            Some(json!({"id": "7"}))
        );
    }
}
