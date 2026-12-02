//! Instruction files: the `AGENTS.md` managed block, the `CLAUDE.md`
//! import line and the Gemini `context.fileName` setting.

use std::ops::Range;
use std::path::PathBuf;

use serde_json::{json, Value};

use super::jsonc::JsonDoc;
use super::{display_path, read_optional, upsert_file, Env, ItemResult, Outcome};

/// Exact managed block.
pub const BLOCK: &str = include_str!("templates/agents-block.md");
pub const BLOCK_VERSION: &str = "v2";
const BEGIN_PREFIX: &str = "<!-- BEGIN:arete";
const END_MARKER: &str = "<!-- END:arete -->";
pub const CLAUDE_IMPORT: &str = "@AGENTS.md";

/// State of the managed block in an `AGENTS.md`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BlockState {
    Missing,
    /// Present with a different (or no) version token, or with the current
    /// token and lines that differ from the template.
    Stale(String),
    Current,
    /// A begin marker without a matching end marker (or vice versa); never
    /// rewritten automatically because the block boundary is unknown.
    Malformed(String),
}

pub const MALFORMED_FIX: &str =
    "fix the <!-- BEGIN:arete v2 --> / <!-- END:arete --> markers in AGENTS.md by hand, then rerun";

enum Span {
    Missing,
    Found(usize, usize, String),
    Malformed(String),
}

/// Line span (inclusive begin, inclusive end) of the managed block.
fn block_span(lines: &[&str]) -> Span {
    let begin = lines
        .iter()
        .position(|line| line.trim_start().starts_with(BEGIN_PREFIX));
    let end_from = |from: usize| {
        lines[from..]
            .iter()
            .position(|line| line.trim() == END_MARKER)
            .map(|offset| from + offset)
    };
    let Some(begin) = begin else {
        return match end_from(0) {
            Some(_) => Span::Malformed("end marker without a begin marker".to_string()),
            None => Span::Missing,
        };
    };
    let Some(end) = end_from(begin) else {
        return Span::Malformed("begin marker without an end marker".to_string());
    };
    let token = lines[begin]
        .trim()
        .trim_start_matches(BEGIN_PREFIX)
        .trim_end_matches("-->")
        .trim()
        .to_string();
    Span::Found(begin, end, token)
}

/// One line of a file: its text without the line ending, and the byte range
/// of the whole line including the ending.
struct Line<'a> {
    text: &'a str,
    range: Range<usize>,
}

/// Split `text` into lines. This is the one place line endings are handled:
/// `\n` and `\r\n` both end a line and neither is part of a line's text, so
/// a CRLF file or a CRLF copy of the template (a Windows checkout embeds the
/// template with CRLF) compares equal to its LF form.
fn split_lines(text: &str) -> Vec<Line<'_>> {
    let mut start = 0;
    text.split_inclusive('\n')
        .map(|raw| {
            let range = start..start + raw.len();
            start = range.end;
            let text = raw
                .strip_suffix('\n')
                .map(|line| line.strip_suffix('\r').unwrap_or(line))
                .unwrap_or(raw);
            Line { text, range }
        })
        .collect()
}

fn line_texts(text: &str) -> Vec<&str> {
    split_lines(text).iter().map(|line| line.text).collect()
}

/// The line ending `text` already uses: CRLF when its first line ends with
/// CRLF, otherwise LF (also when it has no line break yet).
fn line_ending(text: &str) -> &'static str {
    match text.split_inclusive('\n').next() {
        Some(first) if first.ends_with("\r\n") => "\r\n",
        _ => "\n",
    }
}

/// The block from `template`, every line ended with `eol`.
fn render_block(template: &str, eol: &str) -> String {
    let mut block = line_texts(template).join(eol);
    block.push_str(eol);
    block
}

/// Inspect `content` for the managed block.
pub fn block_state(content: &str) -> BlockState {
    block_state_for(content, BLOCK)
}

fn block_state_for(content: &str, template: &str) -> BlockState {
    let lines = line_texts(content);
    match block_span(&lines) {
        Span::Missing => BlockState::Missing,
        Span::Malformed(reason) => BlockState::Malformed(reason),
        Span::Found(begin, end, token) => {
            if token == BLOCK_VERSION && lines[begin..=end] == line_texts(template)[..] {
                BlockState::Current
            } else {
                BlockState::Stale(token)
            }
        }
    }
}

/// New `AGENTS.md` content: append the block (after a blank line) when the
/// markers are missing, otherwise replace the lines from the begin marker to
/// the end marker. Bytes outside the markers are untouched, and the block uses
/// the line ending the file already uses (LF for a new file). Errors when only
/// one marker is present: appending a second block would leave conflicting
/// instructions.
pub fn upsert_block(existing: Option<&str>) -> anyhow::Result<String> {
    upsert_block_for(existing, BLOCK)
}

fn upsert_block_for(existing: Option<&str>, template: &str) -> anyhow::Result<String> {
    let Some(existing) = existing else {
        return Ok(render_block(template, "\n"));
    };
    let eol = line_ending(existing);
    let block = render_block(template, eol);
    let lines = split_lines(existing);
    let texts: Vec<&str> = lines.iter().map(|line| line.text).collect();
    match block_span(&texts) {
        Span::Found(begin, end, _) => {
            let before = &existing[..lines[begin].range.start];
            let after = &existing[lines[end].range.end..];
            Ok(format!("{before}{block}{after}"))
        }
        Span::Missing => {
            let body = existing.trim_end_matches(['\n', '\r']);
            if body.trim().is_empty() {
                Ok(block)
            } else {
                Ok(format!("{body}{eol}{eol}{block}"))
            }
        }
        Span::Malformed(reason) => {
            anyhow::bail!("AGENTS.md has a malformed Arete block ({reason}); {MALFORMED_FIX}")
        }
    }
}

/// Whether `CLAUDE.md` content imports `AGENTS.md`.
pub fn claude_md_ok(content: &str) -> bool {
    content.lines().any(|line| line.trim() == CLAUDE_IMPORT)
}

/// New `CLAUDE.md` content: exactly `@AGENTS.md\n` when missing, else the
/// import inserted as the first line when absent.
pub fn upsert_claude_md(existing: Option<&str>) -> String {
    match existing {
        None => format!("{CLAUDE_IMPORT}\n"),
        Some(content) if claude_md_ok(content) => content.to_string(),
        Some(content) => format!("{CLAUDE_IMPORT}\n{content}"),
    }
}

/// Desired Gemini `context.fileName` union.
const GEMINI_CONTEXT_FILES: [&str; 2] = ["AGENTS.md", "GEMINI.md"];

fn gemini_file_names(doc: &JsonDoc) -> Vec<String> {
    match doc.get(&["context", "fileName"]) {
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(|item| item.as_str().map(str::to_string))
            .collect(),
        Some(Value::String(single)) => vec![single],
        _ => Vec::new(),
    }
}

/// Whether Gemini settings content lists `AGENTS.md` as a context file.
pub fn gemini_context_ok(content: &str) -> bool {
    JsonDoc::parse(content)
        .map(|doc| {
            gemini_file_names(&doc)
                .iter()
                .any(|name| name == "AGENTS.md")
        })
        .unwrap_or(false)
}

/// New `.gemini/settings.json` content, or `None` when already complete.
pub fn upsert_gemini_context(existing: Option<&str>) -> anyhow::Result<Option<String>> {
    let doc = JsonDoc::parse(existing.unwrap_or(""))?;
    if !doc.root_is_object() {
        anyhow::bail!("root value is not an object");
    }
    let mut names = gemini_file_names(&doc);
    let before = names.len();
    for wanted in GEMINI_CONTEXT_FILES {
        if !names.iter().any(|name| name == wanted) {
            names.push(wanted.to_string());
        }
    }
    if names.len() == before && existing.is_some() {
        return Ok(None);
    }
    doc.set(&["context", "fileName"], &json!(names));
    Ok(Some(doc.render()))
}

pub fn agents_md_path(env: &Env) -> PathBuf {
    env.root.join("AGENTS.md")
}

pub fn claude_md_path(env: &Env) -> PathBuf {
    env.root.join("CLAUDE.md")
}

pub fn gemini_settings_path(env: &Env) -> PathBuf {
    env.root.join(".gemini").join("settings.json")
}

fn write_with(
    env: &Env,
    item: &str,
    path: PathBuf,
    dry_run: bool,
    desired: impl FnOnce(Option<&str>) -> anyhow::Result<Option<String>>,
) -> ItemResult {
    let shown = Some(display_path(env, &path));
    let existing = match read_optional(&path) {
        Ok(existing) => existing,
        Err(error) => {
            return ItemResult::new(item, Outcome::error(format!("{error:#}"), None), shown)
        }
    };
    let outcome = match desired(existing.as_deref()) {
        Ok(Some(content)) => upsert_file(&path, &content, dry_run),
        Ok(None) => Outcome::Unchanged,
        Err(error) => Outcome::error(
            format!("{}: {error:#}", path.display()),
            Some("fix the file by hand, then re-run a4 init".to_string()),
        ),
    };
    ItemResult::new(item, outcome, shown)
}

/// Writer: `AGENTS.md` managed block (`agents-md`).
pub fn write_agents_md(env: &Env, dry_run: bool) -> ItemResult {
    write_with(env, "agents-md", agents_md_path(env), dry_run, |existing| {
        match existing {
            // A current block is left alone, so the outcome is "unchanged".
            Some(content) if block_state(content) == BlockState::Current => Ok(None),
            _ => upsert_block(existing).map(Some),
        }
    })
}

/// Writer: `CLAUDE.md` import (`claude-md`).
pub fn write_claude_md(env: &Env, dry_run: bool) -> ItemResult {
    write_with(env, "claude-md", claude_md_path(env), dry_run, |existing| {
        Ok(Some(upsert_claude_md(existing)))
    })
}

/// Writer: Gemini `context.fileName` (`gemini-context`).
pub fn write_gemini_context(env: &Env, dry_run: bool) -> ItemResult {
    write_with(
        env,
        "gemini-context",
        gemini_settings_path(env),
        dry_run,
        upsert_gemini_context,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The block as a new file gets it: LF, whatever line ending the
    /// checkout gave the template.
    fn lf_block() -> String {
        render_block(BLOCK, "\n")
    }

    fn crlf(text: &str) -> String {
        text.replace("\r\n", "\n").replace('\n', "\r\n")
    }

    #[test]
    fn template_has_markers_and_version() {
        let lines = line_texts(BLOCK);
        assert_eq!(lines.first(), Some(&"<!-- BEGIN:arete v2 -->"));
        assert_eq!(lines.last(), Some(&"<!-- END:arete -->"));
        assert!(BLOCK.ends_with('\n'));
        assert_eq!(block_state(BLOCK), BlockState::Current);
        assert_eq!(block_state(&lf_block()), BlockState::Current);
    }

    #[test]
    fn crlf_template_writes_a_block_that_reads_as_current() {
        // A Windows checkout converts the template to CRLF before
        // `include_str!` embeds it.
        let template = crlf(BLOCK);
        let written = upsert_block_for(None, &template).unwrap();
        assert_eq!(written, lf_block());
        assert_eq!(block_state_for(&written, &template), BlockState::Current);
        assert_eq!(
            upsert_block_for(Some(&written), &template).unwrap(),
            written
        );
        // A file a CRLF build wrote earlier is current too, and a rewrite
        // keeps it CRLF throughout.
        assert_eq!(block_state_for(&template, &template), BlockState::Current);
        assert_eq!(block_state_for(&template, BLOCK), BlockState::Current);
        assert_eq!(
            upsert_block_for(Some(&template), &template).unwrap(),
            template
        );
    }

    #[test]
    fn crlf_file_keeps_crlf() {
        let user = "# Mine\r\n\r\nNotes.\r\n";
        let updated = upsert_block(Some(user)).unwrap();
        assert_eq!(
            updated,
            format!("# Mine\r\n\r\nNotes.\r\n\r\n{}", crlf(BLOCK))
        );
        assert_eq!(
            updated.matches('\n').count(),
            updated.matches("\r\n").count()
        );
        assert_eq!(block_state(&updated), BlockState::Current);
        assert_eq!(upsert_block(Some(&updated)).unwrap(), updated);

        let stale = "above\r\n<!-- BEGIN:arete v0 -->\r\nold\r\n<!-- END:arete -->\r\nbelow\r\n";
        assert_eq!(block_state(stale), BlockState::Stale("v0".into()));
        let updated = upsert_block(Some(stale)).unwrap();
        assert_eq!(updated, format!("above\r\n{}below\r\n", crlf(BLOCK)));
        assert_eq!(block_state(&updated), BlockState::Current);
    }

    #[test]
    fn missing_block_is_appended_after_a_blank_line() {
        let block = lf_block();
        assert_eq!(upsert_block(None).unwrap(), block);
        assert_eq!(upsert_block(Some("")).unwrap(), block);
        let user = "# My project\n\nSome notes.\n";
        let updated = upsert_block(Some(user)).unwrap();
        assert_eq!(updated, format!("# My project\n\nSome notes.\n\n{block}"));
        assert_eq!(block_state(&updated), BlockState::Current);
        // Idempotent.
        assert_eq!(upsert_block(Some(&updated)).unwrap(), updated);
        // Missing trailing newline is normalised to exactly one blank line.
        assert_eq!(upsert_block(Some("x")).unwrap(), format!("x\n\n{block}"));
    }

    #[test]
    fn stale_block_is_replaced_and_surroundings_kept() {
        let block = lf_block();
        let stale = "above\n\n<!-- BEGIN:arete v0 -->\nold stuff\n<!-- END:arete -->\n\nbelow\n";
        assert_eq!(block_state(stale), BlockState::Stale("v0".into()));
        let updated = upsert_block(Some(stale)).unwrap();
        assert_eq!(updated, format!("above\n\n{block}\nbelow\n"));
        assert_eq!(block_state(&updated), BlockState::Current);
        // Same token but edited body counts as stale and is restored.
        let edited = block.replace("## Arete", "## Arete (edited)");
        assert_eq!(block_state(&edited), BlockState::Stale("v2".into()));
        assert_eq!(upsert_block(Some(&edited)).unwrap(), block);
    }

    #[test]
    fn bytes_outside_the_markers_are_untouched() {
        // Mixed line endings and a missing final newline outside the block
        // stay exactly as they were.
        let before = "a\r\nb\n";
        let after = "c\r\nd";
        let stale = format!("{before}<!-- BEGIN:arete v1 -->\nold\n<!-- END:arete -->\n{after}");
        let updated = upsert_block(Some(&stale)).unwrap();
        assert_eq!(updated, format!("{before}{}{after}", crlf(BLOCK)));
    }

    #[test]
    fn claude_md_import_is_first_line() {
        assert_eq!(upsert_claude_md(None), "@AGENTS.md\n");
        assert_eq!(upsert_claude_md(Some("# Notes\n")), "@AGENTS.md\n# Notes\n");
        assert_eq!(
            upsert_claude_md(Some("x\n@AGENTS.md\ny\n")),
            "x\n@AGENTS.md\ny\n"
        );
        assert!(claude_md_ok("  @AGENTS.md  \n"));
        assert!(!claude_md_ok("see @AGENTS.md"));
    }

    #[test]
    fn gemini_context_is_a_union() {
        let created = upsert_gemini_context(None).unwrap().unwrap();
        assert!(gemini_context_ok(&created));
        let parsed: Value = serde_json::from_str(&created).unwrap();
        assert_eq!(
            parsed["context"]["fileName"],
            json!(["AGENTS.md", "GEMINI.md"])
        );

        let existing = r#"{"theme": "x", "context": {"fileName": ["GEMINI.md", "OTHER.md"]}}"#;
        let updated = upsert_gemini_context(Some(existing)).unwrap().unwrap();
        let parsed: Value = serde_json::from_str(&updated).unwrap();
        assert_eq!(
            parsed["context"]["fileName"],
            json!(["GEMINI.md", "OTHER.md", "AGENTS.md"])
        );
        assert_eq!(parsed["theme"], "x");
        assert_eq!(upsert_gemini_context(Some(&updated)).unwrap(), None);

        // A string value is promoted to an array.
        let single = r#"{"context": {"fileName": "GEMINI.md"}}"#;
        let updated = upsert_gemini_context(Some(single)).unwrap().unwrap();
        assert!(gemini_context_ok(&updated));
    }

    #[test]
    fn unterminated_block_is_reported_not_duplicated() {
        let partial = "# Mine\n\n<!-- BEGIN:arete v2 -->\n## Arete\nhalf a block\n";
        assert!(matches!(block_state(partial), BlockState::Malformed(_)));
        let error = upsert_block(Some(partial)).unwrap_err().to_string();
        assert!(error.contains("malformed"), "{error}");
        assert!(error.contains("by hand"), "{error}");

        let orphan_end = "text\n<!-- END:arete -->\n";
        assert!(matches!(block_state(orphan_end), BlockState::Malformed(_)));
        assert!(upsert_block(Some(orphan_end)).is_err());
    }
}
