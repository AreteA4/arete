//! Client-side shaping of catalog and knowledge responses.
//!
//! Catalog entries carry identity hashes, program id lists and release notes
//! that an agent rarely needs while choosing what to install. These helpers
//! trim a response to a compact form or to an explicit field list. They work
//! on the decoded JSON, so they apply to any server version: unknown keys are
//! passed through by [`compact`] and skipped by [`project`]. A field list a
//! caller chose is checked first by [`check_fields`]: a name no result can
//! carry is an error, and `coverage_via` selects `coverageVia`
//! ([`FIELD_ALIASES`]).
//!
//! Shared by the MCP tools (`search_catalog`, `get_catalog_entry`,
//! `list_catalog_vocabulary`, `list_concepts`, `explore_programs`) and the
//! CLI (`a4 explore catalog`, `a4 explore programs`, `a4 know search`).
//!
//! List, search and vocabulary responses are brief by default; callers opt
//! out with `full` / `--full` or choose keys with `fields` / `--fields`, and a
//! top-level `hint` string says how.
//!
//! Program, stack and protocol slugs often differ for the same protocol. The
//! server links them: a stack carries `programs` (`[{slug, programId}]`, the
//! programs it composes), a program carries `stacks` (`[{slug, live}]`, the
//! stacks composing it) and, when its install name differs from its slug,
//! `installName`, and a search page carries `protocols` (every stack and
//! program of each result's protocol, including ones on other pages; on a
//! narrowed search each says whether the search `matched` it).
//!
//! Shaped (non-`full`) output also gains two derived keys, computed only from
//! fields the server already sends:
//!
//! - `live` on stack entries: whether the stack has a hosted stream to
//!   subscribe to now (see [`is_live_stack`]). A stack with `live: false` is
//!   definition-only.
//! - `related` on search results the server sent no links for: the other
//!   results of the same page that share the entry's `protocol`, as
//!   `kind:slug`.

use serde_json::{Map, Value};

/// Fields kept by the CLI `--brief` preset. Paths missing from an entry are
/// skipped, so the same list serves catalog entries (`kind`, `modes`,
/// `delivery`) and knowledge results (`type`, `coverage`).
pub const BRIEF_FIELDS: &[&str] = &[
    "kind",
    "type",
    "slug",
    "name",
    "version",
    "protocol",
    "summary",
    "modes",
    "live",
    "installName",
    "programs",
    "stacks",
    "related",
    "sdkTargets",
    "coverage",
    "delivery.status",
    "delivery.health",
];

/// The catalog access mode a hosted stream is published under.
const SUBSCRIBE_MODE: &str = "subscribe";

/// The delivery kind of a stack whose stream is hosted.
const DEPLOYED_STACK_DELIVERY: &str = "deployed-stack";

/// What `live` and the link keys mean, for hints and help text.
pub const LIVE_HINT: &str = "`live` (a stack property): true = a hosted stream to subscribe to \
     now; false = definition-only (install its SDK to build and read, or deploy it to stream). \
     `programs` on a stack / `stacks` on a program link the two by `slug`; `protocols` lists \
     every stack and program of each result's protocol, with `matched: false` on those this \
     search did not match: judge a protocol live for the query by its matched stacks only.";

/// Said when a page continued from a cursor was served after the catalog
/// changed.
pub const CATALOG_CHANGED_HINT: &str = "The catalog changed since the first page, so results \
     may be skipped or repeated; search again without a cursor for an exact listing.";

/// Said whenever discovery ran without an API key. Without one the registry
/// lists only public entries; any account, free, also reads the entries
/// every account can read. The wording is the same whatever came back, so
/// it never hints at which entries exist.
pub const SIGNED_OUT_HINT: &str = "Signed out: without an API key, discovery lists only \
     public entries. Keys are free and list everything an account can read: `a4 auth signup` \
     creates an agent key, or create one at https://arete.run/keys and save it with \
     `a4 auth login`, or set ARETE_API_KEY.";

/// Leads [`SIGNED_OUT_HINT`] when a signed-out listing came back empty, so
/// an empty result is never mistaken for an empty catalog.
pub const SIGNED_OUT_EMPTY: &str = "No public entries matched.";

/// The signed-out note for a listing: [`SIGNED_OUT_HINT`], led by
/// [`SIGNED_OUT_EMPTY`] when `empty`.
pub fn signed_out_note(empty: bool) -> String {
    if empty {
        format!("{SIGNED_OUT_EMPTY} {SIGNED_OUT_HINT}")
    } else {
        SIGNED_OUT_HINT.to_string()
    }
}

/// The `access` object a signed-out JSON listing carries: the scope it read
/// and [`signed_out_note`].
pub fn signed_out_access(empty: bool) -> Value {
    serde_json::json!({
        "scope": "public",
        "signedIn": false,
        "hint": signed_out_note(empty),
    })
}

/// Whether a registry listing has no entries: an empty array, or a page
/// whose `results` is empty or missing.
pub fn is_empty_listing(value: &Value) -> bool {
    match value {
        Value::Array(items) => items.is_empty(),
        Value::Object(map) => map
            .get("results")
            .and_then(Value::as_array)
            .is_none_or(Vec::is_empty),
        _ => false,
    }
}

/// Whether the server marked a page as continued across a catalog change.
pub fn catalog_changed(value: &Value) -> bool {
    value.get("catalogChanged").and_then(Value::as_bool) == Some(true)
}

/// Page size used for catalog searches when the caller passes no limit. The
/// server's own default is larger; a smaller first page keeps discovery
/// output short, and `nextCursor` continues it.
pub const DEFAULT_SEARCH_LIMIT: usize = 10;

/// Entries per kind in the overview a catalog search without filters
/// returns (the server itself requires a filter).
pub const OVERVIEW_LIMIT: usize = 5;

/// Kinds listed by the unfiltered catalog overview, in order.
pub const OVERVIEW_KINDS: [&str; 2] = ["program", "stack"];

/// Merge one search page per kind into an overview: the pages' results in
/// order, their `protocols` rollups (first per protocol), and `nextCursors`
/// keyed by kind for the kinds that have another page (omitted when none do).
pub fn merge_overview(pages: &[(&str, Value)]) -> Value {
    let mut results = Vec::new();
    let mut protocols: Vec<Value> = Vec::new();
    let mut cursors = Map::new();
    for (kind, page) in pages {
        if let Some(Value::Array(items)) = page.get("results") {
            results.extend(items.iter().cloned());
        }
        if let Some(Value::Array(rollups)) = page.get("protocols") {
            for rollup in rollups {
                let name = rollup.get("protocol");
                if !protocols.iter().any(|seen| seen.get("protocol") == name) {
                    protocols.push(rollup.clone());
                }
            }
        }
        if let Some(cursor) = next_cursor(page) {
            cursors.insert(kind.to_string(), Value::String(cursor.to_string()));
        }
    }
    let mut out = Map::new();
    out.insert("results".to_string(), Value::Array(results));
    if !protocols.is_empty() {
        out.insert("protocols".to_string(), Value::Array(protocols));
    }
    if !cursors.is_empty() {
        out.insert("nextCursors".to_string(), Value::Object(cursors));
    }
    Value::Object(out)
}

/// Whether a catalog entry is a stack with a hosted stream. `None` for
/// anything that is not a stack (programs have no stream).
///
/// A stack is live when its evidenced `modes` include `subscribe`, the mode
/// `--mode subscribe` / `mode: "subscribe"` filters on. An entry that carries
/// no `modes` falls back to its delivery: `delivery.kind` `deployed-stack`
/// is a hosted deployment. A stack with neither is definition-only.
pub fn is_live_stack(entry: &Value) -> Option<bool> {
    if entry.get("kind").and_then(Value::as_str) != Some("stack") {
        return None;
    }
    if let Some(modes) = entry.get("modes").and_then(Value::as_array) {
        return Some(
            modes
                .iter()
                .any(|mode| mode.as_str() == Some(SUBSCRIBE_MODE)),
        );
    }
    Some(
        entry
            .pointer("/delivery/kind")
            .and_then(Value::as_str)
            .is_some_and(|kind| kind == DEPLOYED_STACK_DELIVERY),
    )
}

/// Add the derived `live` key to a stack entry (see [`is_live_stack`]). A key
/// the server already sends is kept.
pub fn annotate_entry(entry: &Value) -> Value {
    let mut out = entry.clone();
    if let (Some(live), Value::Object(map)) = (is_live_stack(entry), &mut out) {
        map.entry("live").or_insert(Value::Bool(live));
    }
    out
}

/// Whether a search page (or a bare result list) holds a stack entry, so
/// its hint should say what `live` means.
pub fn has_stacks(value: &Value) -> bool {
    let results = match value {
        Value::Array(items) => items.as_slice(),
        _ => value
            .get("results")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or(&[]),
    };
    results.iter().any(|entry| is_live_stack(entry).is_some())
}

/// `kind:slug` (or `type:slug` for knowledge results) of one result.
fn result_ref(entry: &Value) -> Option<String> {
    let kind = entry
        .get("kind")
        .or_else(|| entry.get("type"))
        .and_then(Value::as_str)?;
    let slug = entry.get("slug").and_then(Value::as_str)?;
    Some(format!("{kind}:{slug}"))
}

/// Whether the server linked this entry to its stacks or programs.
fn has_server_links(entry: &Value) -> bool {
    entry.get("programs").is_some_and(Value::is_array)
        || entry.get("stacks").is_some_and(Value::is_array)
}

/// Annotate every result of a page with `live` and, where the server sent no
/// `programs`/`stacks` links and other results of the page share its
/// `protocol`, `related` (their `kind:slug`, in page order). That fallback
/// uses only the page: a related package outside it is not looked up.
pub fn annotate_results(results: &[Value]) -> Vec<Value> {
    let refs: Vec<(Option<&str>, Option<String>)> = results
        .iter()
        .map(|entry| {
            (
                entry
                    .get("protocol")
                    .and_then(Value::as_str)
                    .filter(|protocol| !protocol.is_empty()),
                result_ref(entry),
            )
        })
        .collect();
    results
        .iter()
        .enumerate()
        .map(|(index, entry)| {
            let mut out = annotate_entry(entry);
            let (protocol, own) = &refs[index];
            let Some(protocol) = protocol.filter(|_| !has_server_links(entry)) else {
                return out;
            };
            let mut related: Vec<Value> = Vec::new();
            for (other_index, (other_protocol, other_ref)) in refs.iter().enumerate() {
                let Some(other_ref) = other_ref else { continue };
                if other_index == index || *other_protocol != Some(protocol) {
                    continue;
                }
                if own.as_ref() == Some(other_ref)
                    || related.iter().any(|seen| seen.as_str() == Some(other_ref))
                {
                    continue;
                }
                related.push(Value::String(other_ref.clone()));
            }
            if let (false, Value::Object(map)) = (related.is_empty(), &mut out) {
                map.entry("related").or_insert(Value::Array(related));
            }
            out
        })
        .collect()
}

/// The problem code the registry answers a stack install with when the stack
/// is a catalog package with no hosted deployment.
pub const DEFINITION_ONLY_CODE: &str = "stack-definition-only";

/// The catalog facts a definition-only answer repeats: slug, version,
/// protocol, summary and modes. A single catalog entry carries its summary
/// and protocols under `knowledge`, a search result at the top level.
fn entry_brief(entry: &Value) -> Value {
    let knowledge = entry.get("knowledge").unwrap_or(&Value::Null);
    let text = |value: Option<&Value>| value.and_then(Value::as_str).map(str::to_string);
    let mut out = Map::new();
    for key in ["slug", "version"] {
        if let Some(value) = text(entry.get(key)) {
            out.insert(key.into(), Value::String(value));
        }
    }
    let protocol = text(entry.get("protocol"))
        .or_else(|| text(knowledge.get("protocol")))
        .or_else(|| text(knowledge.pointer("/protocols/0")));
    if let Some(protocol) = protocol {
        out.insert("protocol".into(), Value::String(protocol));
    }
    if let Some(summary) = text(entry.get("summary")).or_else(|| text(knowledge.get("summary"))) {
        out.insert("summary".into(), Value::String(summary));
    }
    if let Some(modes) = entry.get("modes") {
        out.insert("modes".into(), modes.clone());
    }
    Value::Object(out)
}

/// The structured answer to exploring a stack that has no hosted stream,
/// instead of an error: the registry refused its install descriptor with
/// [`DEFINITION_ONLY_CODE`] (`registry_says`), or the catalog lists a stack
/// under `reference` that is not live (`catalog_entry`, the stack's catalog
/// entry when it could be read). `None` when neither holds, so the original
/// error stands.
///
/// `detail` is the registry's message; `find_live` says how to search for a
/// live stack in the caller's interface (CLI flags or MCP arguments).
/// `can_install` is whether the account has the `install` command group:
/// without it the answer points at the sandbox path instead of `a4 install`.
pub fn definition_only_stack(
    reference: &str,
    registry_says: bool,
    detail: Option<&str>,
    catalog_entry: Option<&Value>,
    find_live: &str,
    can_install: bool,
) -> Option<Value> {
    let catalog_live = catalog_entry.and_then(is_live_stack);
    if !registry_says && catalog_live != Some(false) {
        return None;
    }
    let slug = catalog_entry
        .and_then(|entry| entry.get("slug"))
        .and_then(Value::as_str)
        .unwrap_or(reference);
    let mut out = Map::new();
    out.insert("kind".into(), Value::String("stack-definition-only".into()));
    out.insert("stack".into(), Value::String(slug.to_string()));
    out.insert("live".into(), Value::Bool(false));
    if let Some(detail) = detail.filter(|detail| !detail.is_empty()) {
        out.insert("detail".into(), Value::String(detail.to_string()));
    }
    if let Some(entry) = catalog_entry {
        out.insert("catalog".into(), entry_brief(entry));
    }
    let next = if can_install {
        serde_json::json!([
            format!(
                "`a4 install stack {slug} --ts` installs its typed SDK and program SDKs: build \
                 transactions and read accounts now; its views have no endpoint until it is deployed"
            ),
            "`a4 up <alias>` (the dependency alias `a4 install` printed) deploys it yourself so \
             its views stream"
                .to_string(),
            find_live.to_string(),
        ])
    } else {
        serde_json::json!([
            crate::entitlements::WITHOUT_INSTALL_HINT.to_string(),
            find_live.to_string(),
        ])
    };
    out.insert("next".into(), next);
    Some(Value::Object(out))
}

/// How a catalog response should be shaped before it is returned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Shape {
    /// The server response, untouched.
    Full,
    /// Drop identity hashes, release notes, program id lists and empty
    /// deprecation markers.
    Compact,
    /// Keep only these top-level keys or dotted paths (e.g. `delivery.status`),
    /// as the caller chose them. Checked by [`check_fields`].
    Fields(Vec<String>),
    /// Keep only the paths of a preset the tool chose (the brief set), the
    /// same way as [`Shape::Fields`], without checking them: a preset spans
    /// several kinds of result and lists keys a given kind lacks.
    Preset(Vec<String>),
}

impl Shape {
    /// Resolve the MCP arguments: an explicit field list wins, then
    /// `full: true`, otherwise compact.
    pub fn from_args(fields: Vec<String>, full: bool) -> Self {
        if !fields.is_empty() {
            Shape::Fields(fields)
        } else if full {
            Shape::Full
        } else {
            Shape::Compact
        }
    }
}

/// Spellings a field list accepts for a key the server returns under
/// another name: (accepted, returned). Each segment of a path is resolved.
pub const FIELD_ALIASES: &[(&str, &str)] = &[("coverage_via", "coverageVia")];

/// What a known field holds, which decides whether a path may go inside it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FieldKind {
    /// An object: a path may select any member of it.
    Object,
    /// A scalar or an array: nothing inside it can be selected.
    Value,
}

/// The fields a kind of result can carry, with what each holds: the
/// schema [`check_fields`] falls back to for a key no result on the page
/// carries. A dotted entry (`delivery.status`) makes its parents objects.
pub type FieldSchema = [(&'static str, FieldKind)];

/// The keys a knowledge search result can carry. `full` adds `score` and
/// `coverageVia` to the brief set.
pub const KNOWLEDGE_RESULT_FIELDS: &FieldSchema = &[
    ("type", FieldKind::Value),
    ("slug", FieldKind::Value),
    ("name", FieldKind::Value),
    ("protocol", FieldKind::Value),
    ("summary", FieldKind::Value),
    ("coverage", FieldKind::Object),
    ("coverageVia", FieldKind::Value),
    ("score", FieldKind::Value),
    ("related", FieldKind::Value),
];

/// The keys a catalog entry or search result of either kind can carry:
/// the brief set, what `full` adds, and the identity hashes of each kind
/// (`programId` and `programReleaseHash` on a program, `stackManifestHash`
/// on a stack).
pub const CATALOG_FIELDS: &FieldSchema = &[
    ("kind", FieldKind::Value),
    ("type", FieldKind::Value),
    ("slug", FieldKind::Value),
    ("name", FieldKind::Value),
    ("version", FieldKind::Value),
    ("protocol", FieldKind::Value),
    ("summary", FieldKind::Value),
    ("status", FieldKind::Value),
    ("channel", FieldKind::Value),
    ("packageStatus", FieldKind::Value),
    ("modes", FieldKind::Value),
    ("live", FieldKind::Value),
    ("installName", FieldKind::Value),
    ("programs", FieldKind::Value),
    ("stacks", FieldKind::Value),
    ("related", FieldKind::Value),
    ("sdkTargets", FieldKind::Value),
    ("concepts", FieldKind::Value),
    ("matchedConcepts", FieldKind::Value),
    ("score", FieldKind::Value),
    ("capabilities", FieldKind::Value),
    ("surfaces", FieldKind::Value),
    ("servedVersions", FieldKind::Value),
    ("programIds", FieldKind::Value),
    ("programId", FieldKind::Value),
    ("programReleaseHash", FieldKind::Value),
    ("programSpecHash", FieldKind::Value),
    ("stackManifestHash", FieldKind::Value),
    ("packageReleaseHash", FieldKind::Value),
    ("bundleHash", FieldKind::Value),
    ("setHash", FieldKind::Value),
    ("knowledgeSnapshotHash", FieldKind::Value),
    ("coverage", FieldKind::Object),
    ("delivery", FieldKind::Object),
    ("delivery.status", FieldKind::Value),
    ("delivery.health", FieldKind::Value),
    ("knowledge", FieldKind::Object),
    // An `arete.package-release-notes/v1` object.
    ("releaseNotes", FieldKind::Object),
    ("deprecation", FieldKind::Object),
];

/// The keys an installable program of the program list carries.
pub const PROGRAM_LIST_FIELDS: &FieldSchema = &[
    ("installName", FieldKind::Value),
    ("displayName", FieldKind::Value),
    ("programId", FieldKind::Value),
    ("programReleaseHash", FieldKind::Value),
    ("programSpecHash", FieldKind::Value),
    ("sdkTargets", FieldKind::Value),
];

/// `key` of `value`, or the same key under a spelling [`FIELD_ALIASES`]
/// accepts for it, for a server that sends that spelling.
fn field_value<'a>(value: &'a Value, key: &str) -> Option<&'a Value> {
    value.get(key).or_else(|| {
        FIELD_ALIASES
            .iter()
            .filter(|(_, returned)| *returned == key)
            .find_map(|(accepted, _)| value.get(*accepted))
    })
}

/// Split comma-separated field lists into trimmed, de-duplicated paths,
/// each segment in the spelling the server returns ([`FIELD_ALIASES`]).
pub fn parse_fields<S: AsRef<str>>(values: &[S]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for field in crate::descriptor::split_list(values) {
        let field = field
            .split('.')
            .map(|segment| {
                FIELD_ALIASES
                    .iter()
                    .find(|(accepted, _)| *accepted == segment)
                    .map_or(segment, |(_, returned)| returned)
            })
            .collect::<Vec<_>>()
            .join(".");
        if !out.contains(&field) {
            out.push(field);
        }
    }
    out
}

/// Field names no result can carry, and the names that are valid.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnknownFields {
    pub unknown: Vec<String>,
    pub valid: Vec<String>,
}

impl std::fmt::Display for UnknownFields {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let quoted = |names: &[String]| {
            names
                .iter()
                .map(|name| format!("`{name}`"))
                .collect::<Vec<_>>()
                .join(", ")
        };
        let noun = if self.unknown.len() == 1 {
            "field"
        } else {
            "fields"
        };
        write!(
            f,
            "unknown {noun} {}; valid fields: {}.",
            quoted(&self.unknown),
            quoted(&self.valid)
        )?;
        for (accepted, returned) in FIELD_ALIASES {
            if self.valid.iter().any(|name| name == returned) {
                write!(f, " `{accepted}` selects `{returned}`.")?;
            }
        }
        Ok(())
    }
}

impl std::error::Error for UnknownFields {}

/// The results of a response as [`shape_search`] or [`shape_entry`] sees
/// them, with the derived keys added.
fn shaped_rows(value: &Value, search: bool) -> Vec<Value> {
    if !search {
        return vec![annotate_entry(value)];
    }
    match value {
        Value::Object(map) => match map.get("results") {
            Some(Value::Array(results)) => annotate_results(results),
            _ => Vec::new(),
        },
        Value::Array(items) => annotate_results(items),
        _ => Vec::new(),
    }
}

/// How a path fares on one result, walked the way [`project`] walks it:
/// through objects only.
#[derive(Debug, PartialEq, Eq)]
enum Walk {
    /// The path selects a value.
    Reaches,
    /// The result lacks the path's first key.
    Missing,
    /// An object on the way lacks the next key, or an optional object on
    /// the way is null: the member may be there on another result.
    Absent,
    /// A scalar or array on the way: nothing inside it can be selected.
    Blocked,
}

/// `segments` walked through `row`. A null on the way is an optional
/// object unless `schema` says the field there holds a scalar or an array
/// (a null `description` is still a string field).
fn walk(row: &Value, segments: &[&str], schema: &FieldSchema) -> Walk {
    let mut current = row;
    for (index, segment) in segments.iter().enumerate() {
        match current {
            Value::Object(_) => match field_value(current, segment) {
                Some(next) => current = next,
                None if index == 0 => return Walk::Missing,
                None => return Walk::Absent,
            },
            Value::Null if schema_kind(&segments[..index], schema) == Some(FieldKind::Value) => {
                return Walk::Blocked
            }
            Value::Null => return Walk::Absent,
            _ => return Walk::Blocked,
        }
    }
    Walk::Reaches
}

/// What `schema` says the field at `prefix` holds: its own entry's kind,
/// or an object when it is the parent of a listed path.
fn schema_kind(prefix: &[&str], schema: &FieldSchema) -> Option<FieldKind> {
    let mut parent = false;
    for (path, kind) in schema {
        let listed: Vec<&str> = path.split('.').collect();
        if listed == prefix {
            return Some(*kind);
        }
        parent |= listed.len() > prefix.len() && listed[..prefix.len()] == *prefix;
    }
    parent.then_some(FieldKind::Object)
}

/// Whether `schema` says `segments` can select something: it lists the
/// path, a parent of it, or an object the path goes inside.
fn in_schema(segments: &[&str], schema: &FieldSchema) -> bool {
    let mut kind_at_prefix = None;
    for (path, kind) in schema {
        let listed: Vec<&str> = path.split('.').collect();
        if listed.len() >= segments.len() && listed[..segments.len()] == *segments {
            // The path itself, or a parent of a listed path.
            return true;
        }
        if listed.len() < segments.len() && segments[..listed.len()] == *listed {
            let longest = kind_at_prefix.is_none_or(|(length, _)| listed.len() > length);
            if longest {
                kind_at_prefix = Some((listed.len(), *kind));
            }
        }
    }
    matches!(kind_at_prefix, Some((_, FieldKind::Object)))
}

/// Whether `field` can select anything from results like `rows`, as
/// [`project`] selects. The results decide when one of them carries the
/// path's first key: the path selects when it reaches a value on some
/// result or stops at an optional member of an object, and cannot when it
/// only ever runs into a scalar or an array (`modes.0`,
/// `coverage.read.enabled`). When no result carries the key, `schema`
/// decides, so a field this page happens to lack is still valid.
fn selectable(field: &str, rows: &[Value], schema: &FieldSchema) -> bool {
    let segments: Vec<&str> = field.split('.').collect();
    if segments.iter().any(|segment| segment.is_empty()) {
        return false;
    }
    let walks: Vec<Walk> = rows
        .iter()
        .map(|row| walk(row, &segments, schema))
        .collect();
    if walks
        .iter()
        .any(|walk| matches!(walk, Walk::Reaches | Walk::Absent))
    {
        return true;
    }
    if walks.contains(&Walk::Blocked) {
        return false;
    }
    in_schema(&segments, schema)
}

/// Check a field list the caller chose ([`Shape::Fields`]) against
/// `value`: a name is unknown when no result can carry it (see
/// [`selectable`]). A field `schema` lists but no result carries is not an
/// error, and neither is a key the server added: every key of every result
/// counts. Presets and the other shapes are not checked. `search` says
/// whether `value` is a page of results (or a bare list) rather than one
/// entry.
pub fn check_fields(
    value: &Value,
    shape: &Shape,
    schema: &FieldSchema,
    search: bool,
) -> Result<(), UnknownFields> {
    let Shape::Fields(fields) = shape else {
        return Ok(());
    };
    let rows = shaped_rows(value, search);
    let unknown: Vec<String> = fields
        .iter()
        .filter(|field| !selectable(field, &rows, schema))
        .cloned()
        .collect();
    if unknown.is_empty() {
        return Ok(());
    }
    let mut valid: Vec<String> = schema.iter().map(|(name, _)| name.to_string()).collect();
    for row in &rows {
        if let Value::Object(map) = row {
            valid.extend(map.keys().cloned());
        }
    }
    valid.sort();
    valid.dedup();
    Err(UnknownFields { unknown, valid })
}

/// Whether `shape` is a field list the caller chose, not a preset.
pub fn chosen_fields(shape: &Shape) -> bool {
    matches!(shape, Shape::Fields(_))
}

/// The brief preset as owned paths.
pub fn brief_fields() -> Vec<String> {
    BRIEF_FIELDS.iter().map(|field| field.to_string()).collect()
}

/// Whether a key is dropped from compact output.
fn is_bulky_key(key: &str, value: &Value) -> bool {
    key.ends_with("Hash")
        || key.ends_with("Hashes")
        || key == "releaseNotes"
        || key == "programIds"
        || (key == "deprecation" && value.is_null())
}

/// Recursively drop bulky keys from objects (including objects inside arrays).
pub fn compact(value: &Value) -> Value {
    match value {
        Value::Object(map) => Value::Object(
            map.iter()
                .filter(|(key, value)| !is_bulky_key(key, value))
                .map(|(key, value)| (key.clone(), compact(value)))
                .collect(),
        ),
        Value::Array(items) => Value::Array(items.iter().map(compact).collect()),
        other => other.clone(),
    }
}

/// Keep only `fields` from one entry. Dotted paths keep the nested value
/// under the same nesting (`delivery.status` -> `{"delivery":{"status":..}}`).
/// Non-object entries are returned unchanged.
pub fn project(value: &Value, fields: &[String]) -> Value {
    if !value.is_object() {
        return value.clone();
    }
    let mut out = Map::new();
    for field in fields {
        let segments: Vec<&str> = field.split('.').filter(|s| !s.is_empty()).collect();
        if segments.is_empty() {
            continue;
        }
        let mut current = value;
        let mut found = None;
        for (index, segment) in segments.iter().enumerate() {
            match field_value(current, segment) {
                Some(next @ Value::Object(_)) if index + 1 < segments.len() => current = next,
                Some(leaf) if index + 1 == segments.len() => found = Some(leaf.clone()),
                _ => break,
            }
        }
        if let Some(leaf) = found {
            insert_path(&mut out, &segments, leaf);
        }
    }
    Value::Object(out)
}

fn insert_path(out: &mut Map<String, Value>, segments: &[&str], leaf: Value) {
    let (last, parents) = segments.split_last().expect("non-empty path");
    let mut target = out;
    for segment in parents {
        let slot = target
            .entry(segment.to_string())
            .or_insert_with(|| Value::Object(Map::new()));
        if !slot.is_object() {
            *slot = Value::Object(Map::new());
        }
        target = slot.as_object_mut().expect("object slot");
    }
    target.insert(last.to_string(), leaf);
}

fn shape_one(value: &Value, shape: &Shape) -> Value {
    match shape {
        Shape::Full => value.clone(),
        Shape::Compact => compact(value),
        Shape::Fields(fields) | Shape::Preset(fields) => project(value, fields),
    }
}

/// Shape a search response: each item of its `results` array is shaped and
/// the envelope (`matchedConcepts`, `nextCursor`, ...) is kept. A bare array
/// is treated as the result list.
pub fn shape_search(value: &Value, shape: &Shape) -> Value {
    if *shape == Shape::Full {
        return value.clone();
    }
    match value {
        Value::Object(map) => {
            let mut out = map.clone();
            if let Some(Value::Array(results)) = map.get("results") {
                out.insert(
                    "results".to_string(),
                    Value::Array(
                        annotate_results(results)
                            .iter()
                            .map(|item| shape_one(item, shape))
                            .collect(),
                    ),
                );
            }
            Value::Object(out)
        }
        Value::Array(items) => Value::Array(
            annotate_results(items)
                .iter()
                .map(|item| shape_one(item, shape))
                .collect(),
        ),
        other => other.clone(),
    }
}

/// Shape a single catalog entry response. Shaped (non-`full`) stack entries
/// gain `live`.
pub fn shape_entry(value: &Value, shape: &Shape) -> Value {
    match shape {
        Shape::Full => value.clone(),
        _ => shape_one(&annotate_entry(value), shape),
    }
}

/// The brief preset as a [`Shape`].
pub fn brief() -> Shape {
    Shape::Preset(brief_fields())
}

/// Attach a top-level `hint` string to an object response. Other values are
/// returned unchanged. Readers that ignore unknown keys are unaffected.
pub fn with_hint(value: Value, hint: impl Into<String>) -> Value {
    match value {
        Value::Object(mut map) => {
            map.insert("hint".to_string(), Value::String(hint.into()));
            Value::Object(map)
        }
        other => other,
    }
}

/// The `nextCursor` of a search page, when there is another page.
pub fn next_cursor(value: &Value) -> Option<&str> {
    value
        .get("nextCursor")
        .and_then(Value::as_str)
        .filter(|cursor| !cursor.is_empty())
}

/// Whether a search page that has no cursor (knowledge search) may have been
/// cut at `limit`: it returned at least that many results.
pub fn may_have_more(value: &Value, limit: usize) -> bool {
    value
        .get("results")
        .and_then(Value::as_array)
        .is_some_and(|results| results.len() >= limit)
}

/// Keep only `slug` and `name` of each concept and category of a vocabulary
/// response; descriptions, synonyms, related slugs and snapshot hashes are
/// dropped. Lists other than `concepts` and `categories` are dropped too.
pub fn compact_vocabulary(value: &Value) -> Value {
    let Value::Object(source) = value else {
        return value.clone();
    };
    let keep = ["slug".to_string(), "name".to_string()];
    let mut out = Map::new();
    for key in ["concepts", "categories"] {
        if let Some(Value::Array(items)) = source.get(key) {
            out.insert(
                key.to_string(),
                Value::Array(items.iter().map(|item| project(item, &keep)).collect()),
            );
        }
    }
    Value::Object(out)
}

/// Shape a raw JSON body. Bodies that are not JSON are returned unchanged.
pub fn shape_body(body: String, shape: &Shape, search: bool) -> String {
    if *shape == Shape::Full {
        return body;
    }
    match serde_json::from_str::<Value>(&body) {
        Ok(value) => {
            let shaped = if search {
                shape_search(&value, shape)
            } else {
                shape_entry(&value, shape)
            };
            serde_json::to_string(&shaped).unwrap_or(body)
        }
        Err(_) => body,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signed_out_notes_name_the_free_sign_in_and_flag_an_empty_listing() {
        let empty = signed_out_note(true);
        assert!(empty.starts_with(SIGNED_OUT_EMPTY), "{empty}");
        assert!(empty.contains("`a4 auth login`"), "{empty}");
        assert!(empty.contains("`a4 auth signup`"), "{empty}");
        assert!(empty.contains("ARETE_API_KEY"), "{empty}");
        assert_eq!(signed_out_note(false), SIGNED_OUT_HINT);
        let access = signed_out_access(true);
        assert_eq!(access["scope"], "public");
        assert_eq!(access["signedIn"], false);
        assert_eq!(access["hint"], empty);
    }

    #[test]
    fn empty_listings_are_empty_arrays_or_pages_without_results() {
        assert!(is_empty_listing(&serde_json::json!([])));
        assert!(is_empty_listing(&serde_json::json!({"results": []})));
        assert!(is_empty_listing(
            &serde_json::json!({"matchedConcepts": []})
        ));
        assert!(!is_empty_listing(&serde_json::json!([{"name": "ore"}])));
        assert!(!is_empty_listing(
            &serde_json::json!({"results": [{"slug": "ore"}]})
        ));
    }
    use serde_json::json;

    fn entry() -> Value {
        json!({
            "kind": "program",
            "slug": "ore",
            "name": "ORE",
            "version": "1.0.0",
            "summary": "ORE mining.",
            "modes": ["build", "read"],
            "packageReleaseHash": "sha256:aa",
            "bundleHash": "sha256:bb",
            "setHash": "sha256:cc",
            "programIds": ["oreV3"],
            "releaseNotes": "long text",
            "deprecation": null,
            "delivery": {"kind": "program-read", "status": "active", "health": "ready", "identityHash": "x"},
            "capabilities": [{"mode": "build", "operationId": "op", "specHash": "y"}]
        })
    }

    #[test]
    fn compact_drops_hashes_release_notes_and_null_deprecation() {
        let out = compact(&entry());
        for key in [
            "packageReleaseHash",
            "bundleHash",
            "setHash",
            "programIds",
            "releaseNotes",
            "deprecation",
        ] {
            assert!(out.get(key).is_none(), "{key} should be dropped");
        }
        assert_eq!(out["slug"], "ore");
        assert_eq!(out["delivery"]["status"], "active");
        assert!(out["delivery"].get("identityHash").is_none());
        assert!(out["capabilities"][0].get("specHash").is_none());
        assert_eq!(out["capabilities"][0]["operationId"], "op");
    }

    #[test]
    fn compact_keeps_an_actual_deprecation() {
        let mut value = entry();
        value["deprecation"] = json!({"message": "use ore-v2"});
        assert_eq!(compact(&value)["deprecation"]["message"], "use ore-v2");
    }

    #[test]
    fn project_keeps_top_level_and_dotted_paths_and_skips_missing() {
        let fields = parse_fields(&["slug, name", "delivery.status,missing,modes.0"]);
        let out = project(&entry(), &fields);
        assert_eq!(
            out,
            json!({"slug": "ore", "name": "ORE", "delivery": {"status": "active"}})
        );
    }

    #[test]
    fn search_shaping_keeps_envelope() {
        let body = json!({
            "matchedConcepts": ["swap"],
            "nextCursor": "c1",
            "results": [entry()]
        });
        let out = shape_search(&body, &Shape::Fields(brief_fields()));
        assert_eq!(out["nextCursor"], "c1");
        assert_eq!(out["matchedConcepts"][0], "swap");
        let first = out["results"][0].as_object().unwrap();
        assert_eq!(first["kind"], "program");
        assert_eq!(
            first["delivery"],
            json!({"status": "active", "health": "ready"})
        );
        assert!(!first.contains_key("packageReleaseHash"));
        assert!(!first.contains_key("capabilities"));

        assert_eq!(shape_search(&body, &Shape::Full), body);
    }

    #[test]
    fn coverage_via_selects_coverage_via_in_either_spelling() {
        assert_eq!(
            parse_fields(&["slug,coverage_via", "coverageVia"]),
            vec!["slug", "coverageVia"]
        );
        let via = json!([{ "kind": "stack", "slug": "meteora-damm" }]);
        let want = json!({ "slug": "m", "coverageVia": via.clone() });
        let fields = parse_fields(&["slug,coverage_via"]);
        // Whichever spelling the server sends, the camelCase key comes back.
        for key in ["coverageVia", "coverage_via"] {
            let mut row = json!({ "slug": "m", "score": 1.0 });
            row[key] = via.clone();
            assert_eq!(project(&row, &fields), want, "{key}");
            let page = json!({ "results": [row] });
            let shape = Shape::Fields(fields.clone());
            assert_eq!(
                check_fields(&page, &shape, KNOWLEDGE_RESULT_FIELDS, true),
                Ok(())
            );
        }
    }

    #[test]
    fn a_field_no_result_can_carry_is_refused_with_the_valid_names() {
        let page = json!({ "results": [
            { "type": "protocol", "slug": "a", "coverage": { "read": true },
              "coverageVia": [], "modes": ["read"], "serverAdded": 1 },
            { "type": "program", "slug": "b" },
        ] });
        let check = |fields: &[&str]| {
            check_fields(
                &page,
                &Shape::Fields(parse_fields(fields)),
                KNOWLEDGE_RESULT_FIELDS,
                true,
            )
        };
        // On one result only, listed but on none, added by the server, a
        // path into an object (present or not): all selectable.
        for ok in [
            "coverage",
            "score",
            "serverAdded",
            "coverage.read",
            "coverage.later",
        ] {
            assert_eq!(check(&[ok]), Ok(()), "{ok}");
        }
        let error = check(&["slug,typo,modes.0"]).unwrap_err();
        assert_eq!(error.unknown, vec!["typo", "modes.0"]);
        assert!(error.valid.contains(&"coverageVia".to_string()));
        assert!(error.valid.contains(&"serverAdded".to_string()));
        assert!(error.valid.contains(&"score".to_string()));
        let message = error.to_string();
        assert!(
            message.starts_with("unknown fields `typo`, `modes.0`; valid fields: "),
            "{message}"
        );
        assert!(
            message.ends_with("`coverage_via` selects `coverageVia`."),
            "{message}"
        );
        // An empty page checks against the listed names alone.
        let empty = json!({ "results": [] });
        let shape = Shape::Fields(parse_fields(&["typo"]));
        assert!(check_fields(&empty, &shape, KNOWLEDGE_RESULT_FIELDS, true).is_err());
        let shape = Shape::Fields(parse_fields(&["coverage_via"]));
        assert_eq!(
            check_fields(&empty, &shape, KNOWLEDGE_RESULT_FIELDS, true),
            Ok(())
        );
        // Presets and the other shapes are never checked.
        for shape in [brief(), Shape::Full, Shape::Compact] {
            assert_eq!(check_fields(&empty, &shape, &[], true), Ok(()));
        }
        // One entry is checked against its own keys.
        let entry = json!({ "kind": "stack", "slug": "ore", "knowledge": { "summary": "x" } });
        let shape = Shape::Fields(parse_fields(&["knowledge.summary,slug"]));
        assert_eq!(check_fields(&entry, &shape, CATALOG_FIELDS, false), Ok(()));
        let shape = Shape::Fields(parse_fields(&["slugg"]));
        assert!(check_fields(&entry, &shape, CATALOG_FIELDS, false).is_err());
    }

    #[test]
    fn a_null_scalar_field_is_still_a_scalar_and_a_null_object_still_an_object() {
        const SCHEMA: &FieldSchema = &[
            ("description", FieldKind::Value),
            ("websocket_auth", FieldKind::Object),
        ];
        let check = |rows: Value, field: &str| {
            check_fields(&rows, &Shape::Fields(parse_fields(&[field])), SCHEMA, true).is_ok()
        };
        // Populated, null and missing: the schema's kind decides the same way.
        for rows in [
            json!([{ "description": "ORE.", "websocket_auth": { "required": true } }]),
            json!([{ "description": null, "websocket_auth": null }]),
            json!([]),
        ] {
            assert!(!check(rows.clone(), "description.extra"), "{rows}");
            assert!(check(rows.clone(), "websocket_auth.mode"), "{rows}");
            assert!(check(rows, "description"));
        }
        // A null of a field the schema does not list may be an object.
        assert!(check(json!([{ "added": null }]), "added.inner"));
    }

    #[test]
    fn release_notes_are_an_object_whether_populated_null_or_missing() {
        let notes = json!({ "schema": "arete.package-release-notes/v1",
            "classification": "rebuild", "previousVersion": "1.0.2" });
        let check = |rows: Value, field: &str| {
            check_fields(
                &json!({ "results": rows }),
                &Shape::Fields(parse_fields(&[field])),
                CATALOG_FIELDS,
                true,
            )
            .is_ok()
        };
        for rows in [
            json!([{ "slug": "ore", "releaseNotes": notes }]),
            json!([{ "slug": "ore", "releaseNotes": null }]),
            json!([]),
        ] {
            assert!(check(rows.clone(), "releaseNotes.classification"), "{rows}");
        }
        let page = json!({ "results": [{ "slug": "ore", "releaseNotes": notes }] });
        let shape = Shape::Fields(parse_fields(&["releaseNotes.classification"]));
        assert_eq!(
            shape_search(&page, &shape)["results"][0],
            json!({ "releaseNotes": { "classification": "rebuild" } })
        );
        // A server that sends a string there: nothing inside it to select.
        assert!(!check(
            json!([{ "slug": "ore", "releaseNotes": "text" }]),
            "releaseNotes.classification"
        ));
    }

    #[test]
    fn a_path_through_a_scalar_or_array_is_refused_as_projection_drops_it() {
        let page = json!({ "results": [
            { "slug": "a", "coverage": { "read": true }, "modes": ["read"],
              "deprecation": null },
        ] });
        let empty = json!({ "results": [] });
        let check = |value: &Value, field: &str| {
            check_fields(
                value,
                &Shape::Fields(parse_fields(&[field])),
                CATALOG_FIELDS,
                true,
            )
        };
        for (field, selected) in [
            // A scalar below an object.
            ("coverage.read.enabled", false),
            // Inside an array.
            ("modes.0", false),
            // Inside a scalar at the top.
            ("slug.x", false),
            // An optional member of an object, or of a null optional object.
            ("coverage.subscribe", true),
            ("deprecation.message", true),
            ("coverage.read", true),
        ] {
            assert_eq!(check(&page, field).is_ok(), selected, "{field}");
            // Whatever validation accepts, projection selects or the member is
            // merely absent; whatever it refuses, projection drops.
            let projected = project(&page["results"][0], &parse_fields(&[field]));
            if !selected {
                assert_eq!(projected, json!({}), "{field}");
            }
        }
        // On an empty page the schema's container types decide the same way.
        for (field, selected) in [
            ("modes.0", false),
            ("slug.x", false),
            ("delivery.status", true),
            ("delivery.kind", true),
            ("knowledge.summary", true),
            ("delivery", true),
        ] {
            assert_eq!(check(&empty, field).is_ok(), selected, "{field}");
        }
    }

    #[test]
    fn a_catalog_field_of_one_kind_is_valid_on_the_other_kind_and_an_empty_page() {
        let program = json!({ "kind": "program", "slug": "ore", "programId": "Ore1",
            "programReleaseHash": "h1" });
        let stack = json!({ "kind": "stack", "slug": "ore-stack", "stackManifestHash": "h2" });
        let fields = parse_fields(&["slug,programId,programReleaseHash,stackManifestHash"]);
        let shape = Shape::Fields(fields.clone());
        for entry in [&program, &stack] {
            assert_eq!(check_fields(entry, &shape, CATALOG_FIELDS, false), Ok(()));
        }
        assert_eq!(
            shape_entry(&stack, &shape),
            json!({ "slug": "ore-stack", "stackManifestHash": "h2" })
        );
        for page in [json!({ "results": [] }), json!({ "results": [stack] })] {
            assert_eq!(check_fields(&page, &shape, CATALOG_FIELDS, true), Ok(()));
        }
    }

    #[test]
    fn an_explicit_list_is_checked_whatever_its_order() {
        // The brief field list given explicitly is a caller's choice: on a
        // program list it names keys no program carries, in either order.
        let programs = json!([{ "installName": "ore", "programId": "Ore1" }]);
        let mut reversed = brief_fields();
        reversed.reverse();
        for fields in [brief_fields(), reversed] {
            let error = check_fields(&programs, &Shape::Fields(fields), PROGRAM_LIST_FIELDS, true)
                .unwrap_err();
            assert!(error.unknown.contains(&"kind".to_string()), "{error}");
            assert!(
                error.unknown.contains(&"delivery.status".to_string()),
                "{error}"
            );
        }
        // The preset itself is the tool's choice and is not checked.
        assert_eq!(
            check_fields(&programs, &brief(), PROGRAM_LIST_FIELDS, true),
            Ok(())
        );
        assert!(!chosen_fields(&brief()));
        assert!(chosen_fields(&Shape::Fields(brief_fields())));
    }

    #[test]
    fn shape_from_args_prefers_fields_then_full() {
        assert_eq!(Shape::from_args(vec![], false), Shape::Compact);
        assert_eq!(Shape::from_args(vec![], true), Shape::Full);
        assert_eq!(
            Shape::from_args(vec!["slug".into()], true),
            Shape::Fields(vec!["slug".into()])
        );
    }

    #[test]
    fn vocabulary_compacts_to_slugs_and_names() {
        let vocabulary = json!({
            "concepts": [{"slug": "swap", "name": "Swap", "description": "d", "synonyms": ["trade"], "related": ["dex"]}],
            "categories": [{"slug": "dex", "name": "DEX", "description": "d"}],
            "sets": ["arete:h1:catalog-publication-set:sha256:aa"]
        });
        assert_eq!(
            compact_vocabulary(&vocabulary),
            json!({
                "concepts": [{"slug": "swap", "name": "Swap"}],
                "categories": [{"slug": "dex", "name": "DEX"}]
            })
        );
    }

    #[test]
    fn overview_merges_pages_and_keys_cursors_by_kind() {
        let programs = json!({"results": [{"slug": "a"}], "nextCursor": "p1", "sets": []});
        let stacks = json!({"results": [{"slug": "b"}]});
        assert_eq!(
            merge_overview(&[("program", programs), ("stack", stacks.clone())]),
            json!({"results": [{"slug": "a"}, {"slug": "b"}], "nextCursors": {"program": "p1"}})
        );
        assert_eq!(
            merge_overview(&[("stack", stacks)]),
            json!({"results": [{"slug": "b"}]})
        );
    }

    #[test]
    fn full_pages_may_have_more() {
        let page = json!({"results": [{}, {}]});
        assert!(may_have_more(&page, 2));
        assert!(!may_have_more(&page, 3));
        assert!(!may_have_more(&json!({}), 1));
    }

    #[test]
    fn hints_attach_to_objects_and_cursors_are_read() {
        let page = json!({"results": [], "nextCursor": "c1"});
        assert_eq!(next_cursor(&page), Some("c1"));
        assert_eq!(next_cursor(&json!({"nextCursor": ""})), None);
        assert_eq!(with_hint(page, "more")["hint"], "more");
        assert_eq!(with_hint(json!([1]), "more"), json!([1]));
    }

    #[test]
    fn shape_body_passes_non_json_through() {
        assert_eq!(
            shape_body("not json".to_string(), &Shape::Compact, true),
            "not json"
        );
        let shaped = shape_body(entry().to_string(), &Shape::Compact, false);
        assert!(!shaped.contains("bundleHash"));
    }

    fn launchpad_page() -> Value {
        json!({
            "results": [
                {"kind": "program", "slug": "jurassic-fi-token-sale", "protocol": "jurassic",
                 "modes": ["build", "read"],
                 "delivery": {"kind": "program-read", "status": "active", "health": "ready"}},
                {"kind": "stack", "slug": "jurassic-launchpad", "protocol": "jurassic",
                 "modes": ["build", "read", "subscribe"],
                 "delivery": {"kind": "deployed-stack", "status": "active", "health": "ready"}},
                {"kind": "stack", "slug": "pumpfun", "protocol": "pump-fun", "modes": ["build", "read"]},
                {"kind": "program", "slug": "pumpfun", "protocol": "pump-fun", "modes": ["build", "read"]},
                {"kind": "stack", "slug": "solo", "protocol": "solo", "modes": ["build", "read"]}
            ]
        })
    }

    #[test]
    fn stacks_are_live_only_with_a_hosted_stream() {
        let page = launchpad_page();
        let results = page["results"].as_array().unwrap();
        assert_eq!(is_live_stack(&results[0]), None, "programs have no stream");
        assert_eq!(is_live_stack(&results[1]), Some(true));
        assert_eq!(is_live_stack(&results[2]), Some(false));
        // Without `modes`, a hosted delivery decides.
        assert_eq!(
            is_live_stack(&json!({"kind": "stack", "delivery": {"kind": "deployed-stack"}})),
            Some(true)
        );
        assert_eq!(is_live_stack(&json!({"kind": "stack"})), Some(false));
        // `modes` wins over delivery when both are present.
        assert_eq!(
            is_live_stack(
                &json!({"kind": "stack", "modes": ["read"], "delivery": {"kind": "deployed-stack"}})
            ),
            Some(false)
        );
    }

    #[test]
    fn brief_search_marks_live_stacks_and_links_results_by_protocol() {
        let out = shape_search(&launchpad_page(), &brief());
        let results = out["results"].as_array().unwrap();
        assert!(results[0].get("live").is_none());
        assert_eq!(results[0]["related"], json!(["stack:jurassic-launchpad"]));
        assert_eq!(results[1]["live"], true);
        assert_eq!(
            results[1]["related"],
            json!(["program:jurassic-fi-token-sale"])
        );
        assert_eq!(results[2]["live"], false);
        assert_eq!(results[2]["related"], json!(["program:pumpfun"]));
        assert_eq!(results[3]["related"], json!(["stack:pumpfun"]));
        assert_eq!(results[4]["live"], false);
        assert!(
            results[4].get("related").is_none(),
            "nothing shares its protocol"
        );

        // An explicit field list keeps only what it names; `full` is untouched.
        let fields = shape_search(&launchpad_page(), &Shape::Fields(vec!["slug".into()]));
        assert_eq!(fields["results"][1], json!({"slug": "jurassic-launchpad"}));
        let live = shape_search(
            &launchpad_page(),
            &Shape::Fields(vec!["slug".into(), "live".into()]),
        );
        assert_eq!(
            live["results"][1],
            json!({"slug": "jurassic-launchpad", "live": true})
        );
        assert_eq!(
            shape_search(&launchpad_page(), &Shape::Full),
            launchpad_page()
        );
    }

    #[test]
    fn server_links_replace_page_local_related_and_survive_brief() {
        let page = json!({
            "results": [
                {"kind": "program", "slug": "jurassic-fi-token-sale", "protocol": "jurassic",
                 "installName": "jurassic-launchpad", "modes": ["build", "read"],
                 "stacks": [{"slug": "jurassic-launchpad", "live": true}]},
                {"kind": "stack", "slug": "jurassic-launchpad", "protocol": "jurassic",
                 "modes": ["build", "read", "subscribe"], "programIds": ["Jur1"],
                 "programs": [{"slug": "jurassic-fi-token-sale", "programId": "Jur1"}]}
            ],
            "protocols": [{"protocol": "jurassic",
                "stacks": [{"slug": "jurassic-launchpad", "live": true}],
                "programs": [{"slug": "jurassic-fi-token-sale"}]}],
            "catalogChanged": true
        });
        let out = shape_search(&page, &brief());
        let results = out["results"].as_array().unwrap();
        assert!(results.iter().all(|result| result.get("related").is_none()));
        assert_eq!(results[0]["installName"], "jurassic-launchpad");
        assert_eq!(results[0]["stacks"][0]["live"], true);
        assert_eq!(results[1]["programs"][0]["slug"], "jurassic-fi-token-sale");
        assert!(results[1].get("programIds").is_none());
        assert_eq!(out["protocols"], page["protocols"]);
        assert!(catalog_changed(&out));
        assert!(!catalog_changed(&launchpad_page()));

        let overview = merge_overview(&[("program", page.clone()), ("stack", page.clone())]);
        assert_eq!(overview["protocols"], page["protocols"]);
        assert!(merge_overview(&[("stack", launchpad_page())])
            .get("protocols")
            .is_none());
    }

    #[test]
    fn shaped_entries_gain_live_but_full_entries_do_not() {
        let stack = launchpad_page()["results"][2].clone();
        assert_eq!(shape_entry(&stack, &Shape::Compact)["live"], false);
        assert!(shape_entry(&stack, &Shape::Full).get("live").is_none());
        let program = launchpad_page()["results"][0].clone();
        assert!(shape_entry(&program, &Shape::Compact).get("live").is_none());
    }

    #[test]
    fn definition_only_answers_come_from_the_registry_code_or_the_catalog() {
        let entry = json!({"kind": "stack", "slug": "pumpfun", "version": "1.1.4",
            "protocol": "pump-fun", "summary": "Pump.", "modes": ["build", "read"],
            "packageReleaseHash": "sha256:aa"});
        let answer =
            definition_only_stack("pumpfun", false, None, Some(&entry), "find", true).unwrap();
        assert_eq!(answer["kind"], "stack-definition-only");
        assert_eq!(answer["live"], false);
        assert_eq!(answer["catalog"]["protocol"], "pump-fun");
        assert!(answer["catalog"].get("packageReleaseHash").is_none());
        assert!(answer["next"][0]
            .as_str()
            .unwrap()
            .contains("a4 install stack pumpfun --ts"));
        assert_eq!(answer["next"][2], "find");

        let registry =
            definition_only_stack("pumpfun", true, Some("no hosted stream"), None, "f", true)
                .unwrap();
        assert_eq!(registry["detail"], "no hosted stream");
        assert!(registry.get("catalog").is_none());

        // A live catalog stack, a program, or nothing at all keeps the error.
        // A single entry: summary and protocols under `knowledge`, no modes.
        let single = json!({"kind": "stack", "slug": "pumpfun", "version": "1.1.4",
            "knowledge": {"summary": "Pump.", "protocols": ["pump-fun"]}});
        let answer =
            definition_only_stack("pumpfun", false, None, Some(&single), "f", true).unwrap();
        assert_eq!(
            answer["catalog"],
            json!({"slug": "pumpfun", "version": "1.1.4", "protocol": "pump-fun", "summary": "Pump."})
        );

        let mut live = entry.clone();
        live["modes"] = json!(["subscribe"]);
        assert!(definition_only_stack("pumpfun", false, None, Some(&live), "f", true).is_none());
        // Without the `install` group: the sandbox path, not `a4 install`.
        let answer =
            definition_only_stack("pumpfun", false, None, Some(&single), "f", false).unwrap();
        let next = answer["next"].to_string();
        assert!(!next.contains("a4 install stack"), "{next}");
        assert!(next.contains("sandbox_invoke"), "{next}");
        let program = json!({"kind": "program", "slug": "pumpfun"});
        assert!(definition_only_stack("pumpfun", false, None, Some(&program), "f", true).is_none());
        assert!(definition_only_stack("pumpfun", false, None, None, "f", true).is_none());
    }
}
