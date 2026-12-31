//! Right-sidebar panel that shows the connection status of the MCP servers
//! configured for OpenCode (`opencode mcp list`).
//!
//! Both OpenCode CLI generations are supported: `opencode --version` decides
//! between v2 service probes (`opencode api GET ...`) and the v1 fallback that
//! derives readiness from the `mcp list` result itself.
//!
//! The web page lives in `web/index.html` and talks to this component through
//! `window.openidea.postMessage` / `onMessage`.

use std::cell::Cell;
use std::collections::BTreeMap;
use std::time::{SystemTime, UNIX_EPOCH};

use openidea_plugin::views::{View, ViewEvent, Viewport, Views};
use openidea_plugin::{
    Context, Error, Invocation, LogLevel, Plugin, ProcessOutput, ProgramState, host, register_plugin,
};
use serde::Serialize;
use serde_json::{Map, Value};

// ---------- UI language (Chinese / English / Japanese) ----------

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Lang {
    Zh,
    En,
    Ja,
}

impl Lang {
    fn parse(value: &str) -> Option<Self> {
        let lower = value.trim().to_ascii_lowercase();
        if lower.starts_with("ja") {
            Some(Lang::Ja)
        } else if lower.starts_with("zh") {
            Some(Lang::Zh)
        } else if lower.starts_with("en") {
            Some(Lang::En)
        } else {
            None
        }
    }

    fn code(self) -> &'static str {
        match self {
            Lang::Zh => "zh",
            Lang::En => "en",
            Lang::Ja => "ja",
        }
    }
}

thread_local! {
    static LANG: Cell<Lang> = Cell::new(Lang::Zh);
}

fn lang() -> Lang {
    LANG.with(|cell| cell.get())
}

fn set_lang(next: Lang) {
    LANG.with(|cell| cell.set(next));
}

/// One text in the three supported panel languages.
fn tr(zh: &'static str, en: &'static str, ja: &'static str) -> &'static str {
    match lang() {
        Lang::Zh => zh,
        Lang::En => en,
        Lang::Ja => ja,
    }
}

/// A formatted text in the three supported panel languages.
macro_rules! tf {
    ($zh:literal, $en:literal, $ja:literal $(, $arg:expr)* $(,)?) => {
        match lang() {
            Lang::Zh => format!($zh $(, $arg)*),
            Lang::En => format!($en $(, $arg)*),
            Lang::Ja => format!($ja $(, $arg)*),
        }
    };
}

const LANG_STORAGE_KEY: &str = "lang";

/// Separator for lists of names inside a sentence.
fn list_sep() -> &'static str {
    match lang() {
        Lang::En => ", ",
        Lang::Zh | Lang::Ja => "、",
    }
}

fn stored_lang() -> Option<Lang> {
    host::storage::get(LANG_STORAGE_KEY)
        .ok()
        .flatten()
        .and_then(|value| Lang::parse(&value))
}

/// Applies the language named by a page message, else the stored preference,
/// else keeps the current one (Chinese by default).
fn apply_message_lang(message: &Value) {
    if let Some(next) = message
        .get("lang")
        .and_then(Value::as_str)
        .and_then(Lang::parse)
    {
        set_lang(next);
    } else if let Some(saved) = stored_lang() {
        set_lang(saved);
    }
}

const VIEW_ID: &str = "mcp-status";
const PROGRAM: &str = "opencode";
const MAX_RAW_CHARS: usize = 6000;

/// Which major OpenCode CLI generation is installed. Both are supported:
///
/// - v2 has `opencode api` (background service probes), `opencode service`
///   and `opencode reload`.
/// - v1 only has `mcp list`, `mcp auth` and `debug config`; there is no
///   background service API, so readiness is derived from the `mcp list`
///   result and repair guidance avoids the v2-only commands.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum CliKind {
    V1,
    V2,
    Unknown,
}

impl CliKind {
    fn code(self) -> &'static str {
        match self {
            CliKind::V1 => "v1",
            CliKind::V2 => "v2",
            CliKind::Unknown => "unknown",
        }
    }
}

/// The detected CLI generation plus its version string (e.g. `1.18.30`).
#[derive(Clone, Debug)]
struct CliVersion {
    kind: CliKind,
    version: Option<String>,
}

impl CliVersion {
    fn version_str(&self) -> Option<&str> {
        self.version.as_deref()
    }
}

const CLI_KIND_TTL_MS: u64 = 600_000; // re-detect at most every 10 minutes

thread_local! {
    /// Cached CLI detection: (kind, version, epoch milliseconds when detected).
    static CLI_KIND: Cell<Option<(CliKind, Option<String>, u64)>> = Cell::new(None);
}

fn epoch_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Parses `1.18.30` / `2.4.3` / `2.4.3-beta.1` into the CLI generation.
fn cli_kind_from_version(text: &str) -> CliKind {
    let token = text.trim().split_whitespace().next().unwrap_or("");
    let major = token.trim_start_matches('v').split('.').next().unwrap_or("");
    match major.parse::<u32>() {
        Ok(1) => CliKind::V1,
        Ok(2) => CliKind::V2,
        _ => CliKind::Unknown,
    }
}

/// Detects the installed CLI generation via `opencode --version`, cached for
/// [`CLI_KIND_TTL_MS`]. Never fails: an undetectable CLI becomes `Unknown`
/// and callers fall back to the v2 probes.
fn detect_cli(ctx: &Invocation) -> CliVersion {
    let now = epoch_millis();
    let cached = CLI_KIND.with(|cell| {
        let current = cell.take();
        let hit = current
            .as_ref()
            .filter(|(_, _, at)| now.saturating_sub(*at) < CLI_KIND_TTL_MS)
            .cloned();
        cell.set(current);
        hit
    });
    if let Some((kind, version, _)) = cached {
        return CliVersion { kind, version };
    }

    let result = run_opencode(
        ctx,
        tr("检查 OpenCode 版本", "Check OpenCode version", "OpenCode のバージョンを確認"),
        &["--version"],
    );
    let (kind, version) = match result {
        Ok(output) if output.status == Some(0) => {
            let text = clean_output(&output.stdout);
            let parsed = cli_kind_from_version(&text);
            if parsed == CliKind::Unknown {
                host::log(
                    LogLevel::Warn,
                    &format!("[mcp-status] could not parse `opencode --version` output: {}", truncate(&text, 120)),
                );
            }
            let version = text.trim().split_whitespace().next().map(str::to_string);
            (parsed, version)
        }
        Ok(output) => {
            host::log(
                LogLevel::Warn,
                &format!("[mcp-status] `opencode --version` failed: {}", output_failure(&output)),
            );
            (CliKind::Unknown, None)
        }
        Err(e) => {
            host::log(LogLevel::Warn, &format!("[mcp-status] `opencode --version` failed: {e}"));
            (CliKind::Unknown, None)
        }
    };
    host::log(LogLevel::Debug, &format!("[mcp-status] detected cli={} version={:?}", kind.code(), version));
    CLI_KIND.with(|cell| cell.set(Some((kind, version.clone(), now))));
    CliVersion { kind, version }
}

const OPENCODE_DOCS_URL: &str = "https://opencode.ai/docs/mcp-servers/";
const CHROME_DOCS_URL: &str = "https://github.com/hangwin/mcp-chrome";
const CHROME_DOWNLOAD_URL: &str = "https://github.com/hangwin/mcp-chrome/releases";
const SEARCH_URL_BASE: &str = "https://www.bing.com/search?q=";

#[derive(Default)]
pub struct McpStatusPlugin;

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
struct ServerEntry {
    name: String,
    /// connected | failed | auth | disabled | pending | unknown
    state: &'static str,
    /// Detail printed after the server name (usually the failure reason).
    detail: String,
}

/// One prompt slice (system instruction or tool definition) in the request
/// inspector.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
struct PreviewPart {
    label: String,
    source: String,
    chars: usize,
    tokens: u64,
    text: String,
    truncated: bool,
    is_mcp: bool,
    /// MCP server this tool definition belongs to (empty when unknown).
    mcp_server: String,
}

/// One `<server name="...">` block extracted from `core/mcp-guidance`.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
struct McpGuidanceBlock {
    name: String,
    text: String,
    chars: usize,
    truncated: bool,
}

/// One request (provider step) in the session's recent history.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
struct PreviewStep {
    seq: u64,
    message_id: String,
    /// The user message (submit) that triggered this request.
    turn_id: String,
    /// The user message that triggered this request (empty when unknown).
    question: String,
    label: String,
    primary: String,
    prompt: u64,
    input: u64,
    output: u64,
    reasoning: u64,
    cache_read: u64,
    cache_write: u64,
    delta: u64,
}

/// Snapshot of what the latest request in the project's newest/active session
/// carries (OpenCode v2 experimental context API).
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
struct RequestPreview {
    session_id: String,
    session_title: String,
    /// running | idle
    session_state: &'static str,
    /// live | estimated
    prompt_source: String,
    through_seq: u64,
    model: Option<String>,
    total_tokens: u64,
    window_limit: Option<u64>,
    system_tokens: u64,
    tools_tokens: u64,
    system: Vec<PreviewPart>,
    tools: Vec<PreviewPart>,
    /// Up to the last 10 requests (provider steps) in the session's active epoch.
    steps: Vec<PreviewStep>,
    /// MCP servers whose instructions are embedded in core/mcp-guidance.
    mcp_guidance_servers: Vec<String>,
    /// Per-server instruction blocks extracted from core/mcp-guidance.
    mcp_guidance_blocks: Vec<McpGuidanceBlock>,
    mcp_guidance_tokens: u64,
    /// Tool names in the request's tool definitions that belong to MCP servers.
    mcp_tools: Vec<String>,
    /// Total tokens attributed to MCP-related content in this request.
    mcp_tokens: u64,
    /// Guidance servers that are currently disabled: an already-open session
    /// can keep old instructions after a runtime disconnect.
    stale_mcp_servers: Vec<String>,
    code_mode: bool,
    error: Option<String>,
}

impl RequestPreview {
    fn unavailable(
        session_id: String,
        session_title: String,
        session_state: &'static str,
        error: Option<String>,
    ) -> Self {
        Self {
            session_id,
            session_title,
            session_state,
            prompt_source: String::new(),
            through_seq: 0,
            model: None,
            total_tokens: 0,
            window_limit: None,
            system_tokens: 0,
            tools_tokens: 0,
            system: Vec::new(),
            tools: Vec::new(),
            steps: Vec::new(),
            mcp_guidance_servers: Vec::new(),
            mcp_guidance_blocks: Vec::new(),
            mcp_guidance_tokens: 0,
            mcp_tools: Vec::new(),
            mcp_tokens: 0,
            stale_mcp_servers: Vec::new(),
            code_mode: false,
            error,
        }
    }
}

/// Maximum prompt text kept for one inspector entry. The MCP guidance block
/// uses the system limit so its server list stays inspectable.
const PREVIEW_SYSTEM_TEXT_CHARS: usize = 6000;
const PREVIEW_TOOL_TEXT_CHARS: usize = 1600;
const PREVIEW_RECENT_TURNS: usize = 10;

/// Extracts MCP server names from `core/mcp-guidance` (`<server name="...">`).
fn parse_guidance_servers(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut rest = text;
    while let Some(pos) = rest.find("<server") {
        let after = &rest[pos + "<server".len()..];
        let Some(end) = after.find('>') else { break };
        let attrs = &after[..end];
        if let Some(name) = parse_xml_attr(attrs, "name") {
            if !name.is_empty() && !out.iter().any(|existing| existing == &name) {
                out.push(name);
            }
        }
        rest = &after[end + 1..];
    }
    out
}

/// Splits `core/mcp-guidance` into one block per `<server name="...">`.
fn parse_guidance_blocks(text: &str) -> Vec<McpGuidanceBlock> {
    const MAX_BLOCK_CHARS: usize = 4000;
    let mut out: Vec<McpGuidanceBlock> = Vec::new();
    let mut rest = text;
    while let Some(pos) = rest.find("<server") {
        let after = &rest[pos + "<server".len()..];
        let Some(gt) = after.find('>') else { break };
        let attrs = &after[..gt];
        let body_start = &after[gt + 1..];
        let (body, next) = if let Some(end) = body_start.find("</server>") {
            (&body_start[..end], &body_start[end + "</server>".len()..])
        } else if let Some(next_start) = body_start.find("<server") {
            (&body_start[..next_start], &body_start[next_start..])
        } else {
            (body_start, "")
        };
        if let Some(name) = parse_xml_attr(attrs, "name") {
            if !name.is_empty() {
                let trimmed = body.trim();
                let chars = trimmed.chars().count();
                let truncated = chars > MAX_BLOCK_CHARS;
                out.push(McpGuidanceBlock {
                    name,
                    text: if truncated {
                        truncate(trimmed, MAX_BLOCK_CHARS)
                    } else {
                        trimmed.to_string()
                    },
                    chars,
                    truncated,
                });
            }
        }
        rest = next;
    }
    out
}

fn parse_xml_attr(attrs: &str, key: &str) -> Option<String> {
    let lower = attrs.to_ascii_lowercase();
    let key_lower = key.to_ascii_lowercase();
    let mut from = 0;
    while let Some(rel) = lower[from..].find(&key_lower) {
        let at = from + rel;
        let boundary_ok = at == 0
            || attrs[..at]
                .chars()
                .next_back()
                .is_some_and(|c| c.is_whitespace());
        let after = &attrs[at + key_lower.len()..];
        let trimmed = after.trim_start();
        if boundary_ok && trimmed.starts_with('=') {
            let value = trimmed[1..].trim_start();
            let quote = value.chars().next()?;
            if quote == '"' || quote == '\'' {
                let body = &value[1..];
                if let Some(end) = body.find(quote) {
                    return Some(body[..end].trim().to_string());
                }
            } else {
                let end = value
                    .find(|c: char| c.is_whitespace() || c == '/' || c == '>')
                    .unwrap_or(value.len());
                if end > 0 {
                    return Some(value[..end].trim().to_string());
                }
            }
        }
        from = at + key_lower.len();
    }
    None
}

fn runtime_mcp_names(mcp: Option<&Value>) -> Vec<String> {
    mcp.and_then(|doc| doc.get("data"))
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.get("name").and_then(Value::as_str))
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

fn runtime_mcp_state<'a>(mcp: Option<&'a Value>, name: &str) -> Option<&'a str> {
    mcp.and_then(|doc| doc.get("data"))
        .and_then(Value::as_array)
        .and_then(|items| {
            items.iter().find(|item| {
                item.get("name").and_then(Value::as_str) == Some(name)
            })
        })
        .and_then(|item| item.get("status"))
        .and_then(|status| status.get("status"))
        .and_then(Value::as_str)
}

fn is_mcp_source(source: &str) -> bool {
    let lower = source.to_ascii_lowercase();
    lower == "core/mcp-guidance" || lower.contains("mcp")
}

fn tool_is_mcp(label: &str, source: &str, server_names: &[String]) -> bool {
    let hay = format!("{label} {source}").to_ascii_lowercase();
    if hay.contains("mcp") {
        return true;
    }
    server_names.iter().any(|name| {
        let needle = name.trim().to_ascii_lowercase();
        !needle.is_empty() && hay.contains(&needle)
    })
}

fn tool_mcp_server(label: &str, source: &str, server_names: &[String]) -> String {
    let hay = format!("{label} {source}").to_ascii_lowercase();
    server_names
        .iter()
        .filter(|name| !name.trim().is_empty())
        .find(|name| hay.contains(&name.trim().to_ascii_lowercase()))
        .cloned()
        .unwrap_or_default()
}

fn preview_part(item: &Value, max_chars: usize, is_mcp: bool) -> PreviewPart {
    let text = item.get("text").and_then(Value::as_str).unwrap_or_default();
    let chars = item
        .get("chars")
        .and_then(Value::as_u64)
        .map(|n| n as usize)
        .unwrap_or_else(|| text.chars().count());
    let truncated = text.chars().count() > max_chars;
    let text = if truncated {
        truncate(text, max_chars)
    } else {
        text.to_string()
    };
    PreviewPart {
        label: item
            .get("label")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        source: item
            .get("source")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        chars,
        tokens: item.get("tokens").and_then(Value::as_u64).unwrap_or(0),
        text,
        truncated,
        is_mcp,
        mcp_server: String::new(),
    }
}

/// Builds the request preview from a `context/usage` response.
fn parse_request_preview(
    session_id: String,
    session_title: String,
    session_state: &'static str,
    usage: &Value,
    runtime_mcp: Option<&Value>,
) -> RequestPreview {
    let data = usage.get("data").unwrap_or(usage);
    let mut preview = RequestPreview::unavailable(session_id, session_title, session_state, None);
    let Some(prompt) = data.get("prompt") else {
        preview.error = Some(tr(
            "此会话还没有已测量的请求内容。",
            "This session has no measured request content yet.",
            "このセッションにはまだ計測されたリクエスト内容がありません。",
        ).to_string());
        return preview;
    };
    if let Some(source) = prompt.get("source").and_then(Value::as_str) {
        preview.prompt_source = source.to_string();
    }
    preview.through_seq = data.get("throughSeq").and_then(Value::as_u64).unwrap_or(0);
    let window = data.get("window");
    preview.total_tokens = data
        .get("estimatedTotal")
        .and_then(Value::as_u64)
        .or_else(|| window.and_then(|w| w.get("measured")).and_then(Value::as_u64))
        .unwrap_or(0);
    preview.window_limit = window.and_then(|w| w.get("limit")).and_then(Value::as_u64);
    preview.model = window
        .and_then(|w| w.get("model"))
        .and_then(|model| {
            let provider = model.get("providerID").and_then(Value::as_str).unwrap_or("");
            let id = model.get("id").and_then(Value::as_str).unwrap_or("");
            match (provider.is_empty(), id.is_empty()) {
                (false, false) => Some(format!("{provider}/{id}")),
                (false, true) => Some(provider.to_string()),
                (true, false) => Some(id.to_string()),
                (true, true) => None,
            }
        });

    let runtime_names = runtime_mcp_names(runtime_mcp);
    let system_items = prompt.get("system").and_then(Value::as_array);
    if let Some(items) = system_items {
        for item in items {
            let source = item.get("source").and_then(Value::as_str).unwrap_or("");
            let is_mcp = is_mcp_source(source);
            let part = preview_part(item, PREVIEW_SYSTEM_TEXT_CHARS, is_mcp);
            preview.system_tokens = preview.system_tokens.saturating_add(part.tokens);
            if part.source.eq_ignore_ascii_case("core/mcp-guidance") {
                let raw_text = item.get("text").and_then(Value::as_str).unwrap_or_default();
                preview.mcp_guidance_tokens = part.tokens;
                preview.mcp_guidance_servers = parse_guidance_servers(raw_text);
                preview.mcp_guidance_blocks = parse_guidance_blocks(raw_text);
            }
            if part.source.to_ascii_lowercase().contains("codemode") {
                preview.code_mode = true;
            }
            if is_mcp {
                preview.mcp_tokens = preview.mcp_tokens.saturating_add(part.tokens);
            }
            preview.system.push(part);
        }
    }

    if let Some(items) = prompt.get("tools").and_then(Value::as_array) {
        for item in items {
            let label = item.get("label").and_then(Value::as_str).unwrap_or("");
            let source = item.get("source").and_then(Value::as_str).unwrap_or("");
            let is_mcp = tool_is_mcp(label, source, &runtime_names);
            let mut part = preview_part(item, PREVIEW_TOOL_TEXT_CHARS, is_mcp);
            preview.tools_tokens = preview.tools_tokens.saturating_add(part.tokens);
            if is_mcp {
                part.mcp_server = tool_mcp_server(label, source, &runtime_names);
                preview.mcp_tools.push(part.label.clone());
                preview.mcp_tokens = preview.mcp_tokens.saturating_add(part.tokens);
            }
            preview.tools.push(part);
        }
    }

    if let Some(items) = data.get("steps").and_then(Value::as_array) {
        for item in items {
            preview.steps.push(PreviewStep {
                seq: item.get("seq").and_then(Value::as_u64).unwrap_or(0),
                message_id: item
                    .get("messageID")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                turn_id: String::new(),
                question: String::new(),
                label: item
                    .get("label")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                primary: item
                    .get("primary")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                prompt: item.get("prompt").and_then(Value::as_u64).unwrap_or(0),
                input: item.get("input").and_then(Value::as_u64).unwrap_or(0),
                output: item.get("output").and_then(Value::as_u64).unwrap_or(0),
                reasoning: item.get("reasoning").and_then(Value::as_u64).unwrap_or(0),
                cache_read: item.get("cacheRead").and_then(Value::as_u64).unwrap_or(0),
                cache_write: item.get("cacheWrite").and_then(Value::as_u64).unwrap_or(0),
                delta: item.get("delta").and_then(Value::as_u64).unwrap_or(0),
            });
        }
    }

    // An already-open session keeps the instructions it was built with even
    // after a runtime disconnect; flag those servers for the panel.
    if runtime_mcp.is_some() {
        preview.stale_mcp_servers = preview
            .mcp_guidance_servers
            .iter()
            .filter(|name| runtime_mcp_state(runtime_mcp, name) == Some("disabled"))
            .cloned()
            .collect();
    }
    preview
}

/// Text of a user message: the session message API puts it in `text`; some
/// shapes carry text parts under `content` instead.
fn message_user_text(message: &Value) -> String {
    if let Some(text) = message.get("text").and_then(Value::as_str) {
        return text.trim().to_string();
    }
    let parts = message.get("content").and_then(Value::as_array);
    let mut out = String::new();
    if let Some(parts) = parts {
        for part in parts {
            if part.get("type").and_then(Value::as_str) == Some("text") {
                if let Some(text) = part.get("text").and_then(Value::as_str) {
                    if !out.is_empty() {
                        out.push('\n');
                    }
                    out.push_str(text.trim());
                }
            }
        }
    }
    out
}

/// Attaches the user question that triggered each recent request step by
/// finding the nearest preceding user message in the session's message list.
fn attach_step_questions(preview: &mut RequestPreview, messages: &Value) {
    const PREVIEW_QUESTION_CHARS: usize = 400;
    let Some(items) = messages.get("data").and_then(Value::as_array) else {
        return;
    };
    let mut briefs: Vec<(u64, String, bool, String)> = items
        .iter()
        .map(|item| {
            let created = item
                .get("time")
                .and_then(|time| time.get("created"))
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let id = item
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let is_user = item.get("type").and_then(Value::as_str) == Some("user");
            let text = if is_user {
                message_user_text(item)
            } else {
                String::new()
            };
            (created, id, is_user, text)
        })
        .collect();
    briefs.sort_by_key(|brief| brief.0);

    for step in &mut preview.steps {
        let step_time = briefs
            .iter()
            .find(|brief| brief.1 == step.message_id)
            .map(|brief| brief.0);
        let Some(step_time) = step_time else { continue };
        if let Some(user) = briefs
            .iter()
            .rev()
            .find(|brief| brief.2 && brief.0 <= step_time && !brief.3.is_empty())
        {
            step.turn_id = user.1.clone();
            step.question = truncate(&user.3, PREVIEW_QUESTION_CHARS);
        }
    }
    prune_steps_to_recent_turns(&mut preview.steps);
}

/// Keeps only the steps belonging to the last `PREVIEW_RECENT_TURNS` user
/// submits. Steps without a mapped user message count as their own turn.
fn prune_steps_to_recent_turns(steps: &mut Vec<PreviewStep>) {
    let key_of = |step: &PreviewStep| {
        if step.turn_id.is_empty() {
            step.message_id.clone()
        } else {
            step.turn_id.clone()
        }
    };
    let mut keys: Vec<String> = Vec::new();
    for step in steps.iter() {
        let key = key_of(step);
        if !keys.iter().any(|existing| *existing == key) {
            keys.push(key);
        }
    }
    if keys.len() <= PREVIEW_RECENT_TURNS {
        return;
    }
    let keep: std::collections::HashSet<String> = keys[keys.len() - PREVIEW_RECENT_TURNS..]
        .iter()
        .cloned()
        .collect();
    steps.retain(|step| keep.contains(&key_of(step)));
}

/// Internal capture sessions created by the opencode-mem plugin are empty and
/// should not shadow the user's real conversation when picking the newest one.
fn is_capture_session(session: &Value) -> bool {
    session
        .get("title")
        .and_then(Value::as_str)
        .map(|title| title.trim().eq_ignore_ascii_case("opencode-mem-capture"))
        .unwrap_or(false)
}

/// Finds an active session that belongs to this project by its directory.
fn active_project_session<'a>(active: Option<&'a Value>, project_dir: &str) -> Option<(&'a str, &'a Value)> {
    let data = active.and_then(|a| a.get("data")).and_then(Value::as_object)?;
    let want = normalize_dir(project_dir);
    data.iter().find_map(|(id, session)| {
        if !usable_active_session_id(id) {
            return None;
        }
        let dir = session_directory(session)?;
        (normalize_dir(dir) == want).then_some((id.as_str(), session))
    })
}

/// Collects the latest request content for this project from the OpenCode v2
/// experimental context APIs. Returns `None` on v1, without a project path, or
/// when the project has no sessions yet.
fn collect_request_preview(
    ctx: &Invocation,
    cli: CliKind,
    project_dir: Option<&str>,
    runtime_mcp: Option<&Value>,
    active: Option<&Value>,
) -> Option<RequestPreview> {
    if cli == CliKind::V1 {
        return None;
    }
    let project_dir = project_dir?;
    let session_id;
    let session_title;
    let session_state: &'static str;

    if let Some((id, session)) = active_project_session(active, project_dir) {
        session_id = id.to_string();
        session_state = "running";
        session_title = session
            .get("title")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|title| !title.is_empty())
            .unwrap_or(id)
            .to_string();
    } else {
        session_state = "idle";
        let path = format!(
            "/api/session?limit=10&order=desc&directory={}",
            percent_encode(project_dir)
        );
        let list = api_probe(ctx, &path);
        let want = normalize_dir(project_dir);
        let found = list
            .value
            .as_ref()
            .and_then(|v| v.get("data"))
            .and_then(Value::as_array)
            .and_then(|items| {
                let candidates: Vec<&Value> = items
                    .iter()
                    .filter(|item| {
                        session_directory(item)
                            .map(|dir| normalize_dir(dir) == want)
                            .unwrap_or(false)
                    })
                    .collect();
                candidates
                    .iter()
                    .find(|item| !is_capture_session(item))
                    .or_else(|| candidates.first())
                    .copied()
            })?;
        session_id = found.get("id").and_then(Value::as_str)?.to_string();
        session_title = found
            .get("title")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|title| !title.is_empty())
            .unwrap_or(&session_id)
            .to_string();
    }

    if !usable_active_session_id(&session_id) {
        return Some(RequestPreview::unavailable(
            session_id,
            session_title,
            session_state,
            Some(tr(
                "会话 ID 无法用于读取请求内容。",
                "The session ID cannot be used to read request content.",
                "セッション ID をリクエスト内容の読み取りに使用できません。",
            ).to_string()),
        ));
    }

    let path = format!(
        "/api/experimental/session/{session_id}/context/usage?includeText=true"
    );
    let probe = api_probe(ctx, &path);
    match probe.value {
        Some(value) => {
            let mut preview = parse_request_preview(
                session_id.clone(),
                session_title,
                session_state,
                &value,
                runtime_mcp,
            );
            let messages_path = format!(
                "/api/session/{}/message?limit=100&order=desc",
                percent_encode(&session_id)
            );
            if let Some(messages) = api_probe(ctx, &messages_path).value {
                attach_step_questions(&mut preview, &messages);
            }
            Some(preview)
        }
        None => Some(RequestPreview::unavailable(
            session_id,
            session_title,
            session_state,
            probe.error.or_else(|| Some(tr(
                "无法读取此会话的请求内容。",
                "Could not read the request content for this session.",
                "このセッションのリクエスト内容を読み取れませんでした。",
            ).to_string())),
        )),
    }
}

/// Whether the current OpenCode session is ready to accept a question.
///
/// This is derived from the running OpenCode service's own API rather than the
/// CLI alone: `/api/info` proves the service is alive, `/api/config` proves the
/// config documents were loaded, `/api/mcp` reveals servers still `pending`,
/// and `/api/session/active` reveals a session currently generating a reply
/// (active entries without a directory are resolved via `/api/session/<id>`
/// so sessions in other projects do not make this project busy).
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
struct Readiness {
    /// ready | loading | busy | not-ready
    state: &'static str,
    title: String,
    detail: String,
    service_version: Option<String>,
    service_url: Option<String>,
    pending_mcp: Vec<String>,
    failed_mcp: Vec<String>,
    suggest_reload: bool,
}

impl Readiness {
    fn not_ready(title: impl Into<String>, detail: impl Into<String>) -> Self {
        Self {
            state: "not-ready",
            title: title.into(),
            detail: detail.into(),
            service_version: None,
            service_url: None,
            pending_mcp: Vec::new(),
            failed_mcp: Vec::new(),
            suggest_reload: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
struct Snapshot {
    /// Always "snapshot" so the page can ignore unrelated messages.
    #[serde(rename = "type")]
    kind: &'static str,
    ok: bool,
    error: Option<String>,
    hint: Option<String>,
    readiness: Readiness,
    servers: Vec<ServerEntry>,
    total: usize,
    connected: usize,
    failed: usize,
    other: usize,
    raw: Option<String>,
    lang: &'static str,
    /// Detected OpenCode CLI generation: v1 | v2 | unknown.
    cli_kind: &'static str,
    /// Whether runtime MCP connect/disconnect toggles are available (v2).
    runtime_toggle: bool,
    /// Request inspector for the project's active/newest session (v2 only).
    request_preview: Option<RequestPreview>,
}

impl Snapshot {
    fn failure(error: impl Into<String>, hint: impl Into<String>) -> Self {
        Self {
            kind: "snapshot",
            ok: false,
            error: Some(error.into()),
            hint: Some(hint.into()),
            readiness: Readiness::not_ready(
                tr("NOT READY · 无法读取 OpenCode 状态", "NOT READY · Cannot read OpenCode status", "NOT READY · OpenCode の状態を読み取れません"),
                tr("请先解决下方读取问题，然后刷新重试。", "Resolve the reading problem below first, then refresh and try again.", "まず下の読み取りの問題を解決してから、更新して再試行してください。"),
            ),
            servers: Vec::new(),
            total: 0,
            connected: 0,
            failed: 0,
            other: 0,
            raw: None,
            lang: lang().code(),
            cli_kind: CliKind::Unknown.code(),
            runtime_toggle: false,
            request_preview: None,
        }
    }

    fn from_servers(
        servers: Vec<ServerEntry>,
        raw: Option<String>,
        readiness: Readiness,
    ) -> Self {
        let total = servers.len();
        let connected = servers.iter().filter(|s| s.state == "connected").count();
        let failed = servers.iter().filter(|s| s.state == "failed").count();
        Self {
            kind: "snapshot",
            ok: true,
            error: None,
            hint: None,
            readiness,
            servers,
            total,
            connected,
            failed,
            other: total.saturating_sub(connected + failed),
            raw,
            lang: lang().code(),
            cli_kind: CliKind::Unknown.code(),
            runtime_toggle: false,
            request_preview: None,
        }
    }
}

/// One button inside a remediation plan. The page sends it back as
/// `{"type":"fix-action","server":...,"action":id}`.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
struct FixAction {
    id: &'static str,
    label: String,
    /// primary | secondary
    style: &'static str,
}

/// A tailored plan for repairing one MCP server connection.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
struct Remediation {
    #[serde(rename = "type")]
    kind: &'static str,
    server: String,
    /// connected | waiting | guidance
    status: &'static str,
    /// oauth | token | chrome-mcp | local-service | remote-unreachable |
    /// local-command | disabled | http-error | generic | connected | pending
    category: &'static str,
    title: String,
    summary: String,
    steps: Vec<String>,
    actions: Vec<FixAction>,
    command: Option<String>,
    config_path: Option<String>,
    note: Option<String>,
    timeout_note: Option<String>,
    wait_seconds: Option<u32>,
}

/// Answer to one `fix-action` click.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
struct ActionResult {
    #[serde(rename = "type")]
    kind: &'static str,
    server: String,
    action: String,
    ok: bool,
    message: String,
    wait_seconds: Option<u32>,
    /// err | info | warn | ok
    tone: &'static str,
}

/// One MCP server definition merged from `opencode debug config`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct ServerConfig {
    name: String,
    /// "remote" | "local" | ""
    kind: String,
    url: String,
    /// The configured command joined for display.
    command: String,
    oauth: Option<bool>,
    enabled: Option<bool>,
    header_keys: Vec<String>,
    has_auth_header: bool,
    /// Environment variable names referenced through `{env:NAME}`.
    env_refs: Vec<String>,
    /// The config file that last defined this server.
    config_path: Option<String>,
}

/// Runs `opencode mcp list` and turns its output into a snapshot.
///
/// For `NotApproved` grants this asks the host to approve the `opencode`
/// executable found on PATH (API 1.26); the user sees the host's confirmation
/// dialog. A failure never panics: it is reported to the page instead.
fn collect_snapshot(ctx: &Invocation) -> Snapshot {
    let project = ctx.project();

    let state = match host::program_state(PROGRAM, project.as_ref()) {
        Ok(state) => state,
        Err(e) => {
            return Snapshot::failure(
                tf!("无法检查 opencode 可执行文件状态：{e}", "Cannot check the opencode executable state: {e}", "opencode 実行ファイルの状態を確認できません：{e}"),
                permission_hint(),
            );
        }
    };

    let state = if state == ProgramState::NotApproved {
        match host::approve_program(PROGRAM) {
            Ok(state) => state,
            Err(Error::Cancelled) => {
                return Snapshot::failure(
                    tr("尚未允许运行 opencode，无法读取 MCP 状态。", "Running opencode is not allowed yet, so MCP status cannot be read.", "opencode の実行がまだ許可されていないため、MCP の状態を読み取れません。"),
                    tr("点击下方「打开权限设置」，在 设置 → 插件 → MCP Status 中允许 process:opencode。\n如果仍然失败，请在同一页面为 opencode 选择可执行文件：\nC:\\Program Files\\nodejs\\node_modules\\@opencode\\cli\\bin\\opencode.exe", "Click \"Open permission settings\" below and allow process:opencode in Settings → Plugins → MCP Status.\nIf it still fails, choose the opencode executable on the same page:\nC:\\Program Files\\nodejs\\node_modules\\@opencode\\cli\\bin\\opencode.exe", "下の「権限設定を開く」をクリックし、設定 → プラグイン → MCP Status で process:opencode を許可してください。\nそれでも失敗する場合は、同じページで opencode 実行ファイルを選択してください：\nC:\\Program Files\\nodejs\\node_modules\\@opencode\\cli\\bin\\opencode.exe"),
                );
            }
            Err(Error::NotFound(_)) => {
                return Snapshot::failure(
                    tr("在 PATH 中找不到 opencode。", "opencode was not found in PATH.", "PATH に opencode が見つかりません。"),
                    tr("请确认 `opencode` 已加入 PATH；或者在 设置 → 插件 → MCP Status 中为 process:opencode 手动选择 opencode.exe。", "Make sure `opencode` is in PATH, or choose opencode.exe manually for process:opencode in Settings → Plugins → MCP Status.", "`opencode` が PATH に含まれているか確認するか、設定 → プラグイン → MCP Status で process:opencode 用に opencode.exe を手動で選択してください。"),
                );
            }
            Err(e) => {
                return Snapshot::failure(
                    tf!("无法批准 opencode 可执行文件：{e}", "Cannot approve the opencode executable: {e}", "opencode 実行ファイルを承認できません：{e}"),
                    permission_hint(),
                );
            }
        }
    } else {
        state
    };

    match state {
        ProgramState::Ready => {}
        ProgramState::NotGranted => {
            return Snapshot::failure(
                tr("未授予 process:opencode 权限，无法读取 MCP 状态。", "The process:opencode permission is not granted, so MCP status cannot be read.", "process:opencode の権限が付与されていないため、MCP の状態を読み取れません。"),
                permission_hint(),
            );
        }
        ProgramState::NotApproved => {
            return Snapshot::failure(
                tr("已授予权限，但还没有批准 opencode 可执行文件。", "Permission granted, but the opencode executable has not been approved yet.", "権限は付与されていますが、opencode 実行ファイルがまだ承認されていません。"),
                tr("请在 设置 → 插件 → MCP Status 中为 process:opencode 选择 opencode 可执行文件，然后点击刷新。", "Choose the opencode executable for process:opencode in Settings → Plugins → MCP Status, then click Refresh.", "設定 → プラグイン → MCP Status で process:opencode 用の opencode 実行ファイルを選択してから、更新をクリックしてください。"),
            );
        }
        ProgramState::Changed => {
            return Snapshot::failure(
                tr("之前批准的 opencode 可执行文件已变化或不存在。", "The previously approved opencode executable changed or no longer exists.", "以前に承認された opencode 実行ファイルが変更されたか存在しません。"),
                tr("请在 设置 → 插件 → MCP Status 中点击「重置可执行文件」并重新选择 opencode.exe，然后点击刷新。", "Click \"Reset executable\" in Settings → Plugins → MCP Status, choose opencode.exe again, then click Refresh.", "設定 → プラグイン → MCP Status で「実行ファイルをリセット」をクリックし、opencode.exe を再選択してから更新をクリックしてください。"),
            );
        }
    }

    // Detect the CLI generation first: it decides which readiness probes run.
    let cli = detect_cli(ctx);

    // Allow the command up to 60 s instead of the default call budget.
    let result = run_opencode(ctx, tr("读取 MCP 状态", "Read MCP status", "MCP の状態を読み取る"), &["mcp", "list"]);

    let output = match result {
        Ok(output) => output,
        Err(e) => {
            let (error, hint) = run_error(e);
            return Snapshot::failure(error, hint);
        }
    };

    let stdout = clean_output(&output.stdout);
    let stderr = clean_output(&output.stderr);
    let servers = parse_servers(&stdout);
    host::log(
        LogLevel::Debug,
        &format!(
            "[mcp-status] opencode mcp list exit={:?} cli={} parsed={}",
            output.status,
            cli.kind.code(),
            servers.len()
        ),
    );

    if servers.is_empty() {
        if output.status != Some(0) {
            let detail = if !stderr.is_empty() {
                stderr.clone()
            } else if !stdout.is_empty() {
                stdout.clone()
            } else {
                tf!("退出码 {:?}", "Exit code {:?}", "終了コード {:?}", output.status)
            };
            return Snapshot::failure(
                tf!("opencode mcp list 执行失败：{}", "opencode mcp list failed: {}", "opencode mcp list の実行に失敗しました：{}", truncate(&detail, 500)),
                command_hint(),
            );
        }
        if let Some(err) = stderr.lines().find(|line| {
            let lower = line.to_ascii_lowercase();
            lower.contains("error") || lower.contains("fail") || lower.contains("invalid")
        }) {
            return Snapshot::failure(
                tf!("opencode mcp list 报告错误：{}", "opencode mcp list reported an error: {}", "opencode mcp list がエラーを報告しました：{}", truncate(err.trim(), 500)),
                command_hint(),
            );
        }
    }

    let raw = if stdout.chars().count() > MAX_RAW_CHARS {
        Some(format!("{}…", truncate(&stdout, MAX_RAW_CHARS)))
    } else {
        Some(stdout)
    };
    let raw = raw.filter(|text| !text.trim().is_empty());

    let (readiness, runtime_mcp, active) = match cli.kind {
        // v1 has no `opencode api`/background service: the successful
        // `mcp list` run is itself the health probe.
        CliKind::V1 => (readiness_from_cli_list(cli.version_str(), &servers), None, None),
        // v2 (or unknown generation): probe the background service API.
        CliKind::V2 | CliKind::Unknown => {
            let check = collect_v2_readiness(ctx, cli.kind);
            (check.readiness, check.runtime_mcp, check.active)
        }
    };
    // The runtime document (v2) is authoritative for the connection states.
    let servers = merge_runtime_status(servers, runtime_mcp.as_ref());
    let connected = servers.iter().filter(|s| s.state == "connected").count();
    let failed = servers.iter().filter(|s| s.state == "failed").count();
    let project_dir = ctx.project().and_then(|p| p.root().ok());
    let runtime_toggle = cli.kind != CliKind::V1
        && (readiness.service_url.is_some() || runtime_mcp.is_some());
    let request_preview = if runtime_toggle {
        collect_request_preview(
            ctx,
            cli.kind,
            project_dir.as_deref(),
            runtime_mcp.as_ref(),
            active.as_ref(),
        )
    } else {
        None
    };
    host::log(
        LogLevel::Info,
        &format!(
            "[mcp-status] readiness={} cli={} version={:?} total={} connected={} failed={}",
            readiness.state,
            cli.kind.code(),
            readiness.service_version,
            servers.len(),
            connected,
            failed
        ),
    );
    let mut snapshot = Snapshot::from_servers(servers, raw, readiness);
    snapshot.cli_kind = cli.kind.code();
    snapshot.runtime_toggle = runtime_toggle;
    snapshot.request_preview = request_preview;
    snapshot
}

/// One `opencode api GET <path>` result, keeping the failure reason for
/// diagnostics instead of discarding it.
struct ApiProbe {
    value: Option<Value>,
    /// Short failure reason (exit status + stderr snippet) when the probe failed.
    error: Option<String>,
}

/// Runs `opencode api GET <path>` and keeps the failure reason.
///
/// All probes reuse the already-approved `process:opencode` executable, so no
/// new permission or network capability is required. This command only exists
/// on OpenCode v2; callers must treat `error: Some(...)` as "no data".
fn api_probe(ctx: &Invocation, path: &str) -> ApiProbe {
    let result = run_opencode(
        ctx,
        tr("检查 OpenCode 会话状态", "Check OpenCode session status", "OpenCode セッションの状態を確認する"),
        &["api", "GET", path],
    );
    match result {
        Ok(output) if output.status == Some(0) => {
            match serde_json::from_str::<Value>(clean_output(&output.stdout).trim()) {
                Ok(value) => ApiProbe { value: Some(value), error: None },
                Err(e) => ApiProbe {
                    value: None,
                    error: Some(truncate(&format!("invalid JSON: {e}"), 300)),
                },
            }
        }
        Ok(output) => {
            let reason = output_failure(&output);
            host::log(LogLevel::Warn, &format!("[mcp-status] api GET {path} failed: {reason}"));
            ApiProbe { value: None, error: Some(reason) }
        }
        Err(e) => {
            host::log(LogLevel::Warn, &format!("[mcp-status] api GET {path} failed: {e}"));
            ApiProbe { value: None, error: Some(e.to_string()) }
        }
    }
}

/// Runs `opencode api POST <path>` for runtime-only MCP connect/disconnect.
/// The endpoint returns 204 with no body, so only the exit status matters.
fn api_post(ctx: &Invocation, path: &str) -> Result<(), String> {
    let result = run_opencode(
        ctx,
        tr("更新 MCP 运行状态", "Update runtime MCP state", "MCP の実行状態を更新する"),
        &["api", "POST", path],
    );
    match result {
        Ok(output) if output.status == Some(0) => Ok(()),
        Ok(output) => {
            let reason = output_failure(&output);
            host::log(
                LogLevel::Warn,
                &format!("[mcp-status] api POST {path} failed: {reason}"),
            );
            Err(reason)
        }
        Err(e) => {
            host::log(
                LogLevel::Warn,
                &format!("[mcp-status] api POST {path} failed: {e}"),
            );
            Err(e.to_string())
        }
    }
}

/// Readiness plus the runtime MCP document and enriched active sessions, so
/// the server list and request preview can reuse the same probes.
struct ReadinessCheck {
    readiness: Readiness,
    /// `/api/mcp` document (v2 only); `None` on v1 or when the probe failed.
    runtime_mcp: Option<Value>,
    /// `/api/session/active` with project directories filled in when known.
    active: Option<Value>,
}

/// Adds the project location to an OpenCode v2 API path so MCP state is read
/// from the current project rather than the service's default location.
fn api_path_with_location(path: &str, project_dir: Option<&str>) -> String {
    // Do not trim the directory: whitespace is a valid file-name character on
    // POSIX, and `/work/app ` is a different directory from `/work/app`.
    let Some(dir) = project_dir.filter(|dir| !dir.is_empty()) else {
        return path.to_string();
    };
    let sep = if path.contains('?') { '&' } else { '?' };
    format!("{path}{sep}location%5Bdirectory%5D={}", percent_encode(dir))
}

/// Collects the readiness signals from the OpenCode v2 background service API.
fn collect_v2_readiness(ctx: &Invocation, cli: CliKind) -> ReadinessCheck {
    let project_dir = ctx.project().and_then(|p| p.root().ok());
    let info = api_probe(ctx, "/api/info");
    let config = api_probe(ctx, "/api/config");
    let mcp_path = api_path_with_location("/api/mcp", project_dir.as_deref());
    let mcp = api_probe(ctx, &mcp_path);
    let active = api_probe(ctx, "/api/session/active");
    let active = enrich_active_directories(ctx, active.value, project_dir.as_deref());
    let readiness = readiness_from_probes(
        info.value.as_ref(),
        config.value.as_ref(),
        mcp.value.as_ref(),
        active.as_ref(),
        project_dir.as_deref(),
        info.error.as_deref(),
        cli,
    );
    ReadinessCheck {
        readiness,
        runtime_mcp: mcp.value,
        active,
    }
}

/// Builds the NOT-READY state used when `/api/info` cannot be read.
///
/// Distinguishes the two main cases the feedback report asked for:
/// - a CLI without `opencode api` (OpenCode v1): no service commands exist,
///   so the guidance must not send users to `opencode service start`;
/// - a v2 service that is simply not up (or still initializing).
fn not_ready_for_info_failure(info_error: Option<&str>, cli: CliKind) -> Readiness {
    let unknown_command = info_error
        .map(|e| {
            let e = e.to_ascii_lowercase();
            [
                "unknown command",
                "unrecognized",
                "no such command",
                "invalid subcommand",
                "unknown subcommand",
                "not a command",
            ]
            .iter()
            .any(|w| e.contains(w))
        })
        .unwrap_or(false);

    if unknown_command || cli == CliKind::V1 {
        return Readiness {
            state: "not-ready",
            title: tr(
                "NOT READY · OpenCode CLI 版本过旧",
                "NOT READY · OpenCode CLI is too old",
                "NOT READY · OpenCode CLI が古すぎます",
            )
            .into(),
            detail: tr(
                "当前 CLI 没有 `opencode api`（v2 才有），本面板的服务探针需要 OpenCode v2；v1 只能显示 MCP 连接列表。请在终端运行 `opencode upgrade` 升级到 v2，然后点击刷新。",
                "The installed CLI has no `opencode api` (v2 only). This panel's service probes need OpenCode v2; on v1 only the MCP connection list is available. Run `opencode upgrade` in a terminal to move to v2, then click Refresh.",
                "現在の CLI には `opencode api` がありません（v2 のみ）。このパネルのサービス確認には OpenCode v2 が必要です。v1 では MCP 接続リストのみ表示されます。ターミナルで `opencode upgrade` を実行して v2 に更新し、更新をクリックしてください。",
            )
            .into(),
            service_version: None,
            service_url: None,
            pending_mcp: Vec::new(),
            failed_mcp: Vec::new(),
            suggest_reload: false,
        };
    }

    let detail = match cli {
        CliKind::V2 => tr(
            "后台服务尚未启动或仍在初始化。请稍候；若长时间未恢复，在终端运行 `opencode service status` 检查，或运行 `opencode service start` 启动后刷新。",
            "The background service is not running yet or is still initializing. Please wait; if it does not recover, run `opencode service status` to check it or `opencode service start` to start it in a terminal, then refresh.",
            "バックグラウンド サービスが未起動か、まだ初期化中です。しばらく待ってください。長時間回復しない場合はターミナルで `opencode service status` で確認するか `opencode service start` で起動してから更新してください。",
        ),
        CliKind::V1 => tr(
            "无法读取 OpenCode 服务状态。v1 没有后台服务 API；请在终端运行 `opencode mcp list` 自检，或运行 `opencode upgrade` 升级到 v2 后刷新。",
            "Cannot read the OpenCode service status. v1 has no background service API; run `opencode mcp list` in a terminal to self-check, or run `opencode upgrade` to move to v2, then refresh.",
            "OpenCode サービスの状態を読み取れません。v1 にはバックグラウンド サービス API がありません。ターミナルで `opencode mcp list` を実行して確認するか、`opencode upgrade` で v2 に更新してから更新をクリックしてください。",
        ),
        CliKind::Unknown => tr(
            "后台服务尚未启动或仍在初始化。请稍候；若长时间未恢复，在终端运行 `opencode service status`（v2）或 `opencode mcp list` 自检后刷新。",
            "The background service is not running yet or is still initializing. Please wait; if it does not recover, run `opencode service status` (v2) or `opencode mcp list` in a terminal to self-check, then refresh.",
            "バックグラウンド サービスが未起動か、まだ初期化中です。しばらく待ってください。長時間回復しない場合はターミナルで `opencode service status`（v2）や `opencode mcp list` を実行して確認してから更新してください。",
        ),
    };
    Readiness {
        state: "not-ready",
        title: tr(
            "NOT READY · OpenCode 服务未就绪",
            "NOT READY · OpenCode service is not ready",
            "NOT READY · OpenCode サービスは準備できていません",
        )
        .into(),
        detail: detail.into(),
        service_version: None,
        service_url: None,
        pending_mcp: Vec::new(),
        failed_mcp: Vec::new(),
        suggest_reload: cli != CliKind::V1,
    }
}

/// Pure readiness classification, kept separate so it can be unit-tested.
#[allow(clippy::too_many_arguments)]
fn readiness_from_probes(
    info: Option<&Value>,
    config: Option<&Value>,
    mcp: Option<&Value>,
    active: Option<&Value>,
    project_dir: Option<&str>,
    info_error: Option<&str>,
    cli: CliKind,
) -> Readiness {
    let Some(info) = info else {
        return not_ready_for_info_failure(info_error, cli);
    };
    let mut ready = not_ready_for_info_failure(None, cli);
    ready.suggest_reload = true;

    let service_version = info
        .get("version")
        .and_then(Value::as_str)
        .map(str::to_string);
    let service_url = info
        .get("urls")
        .and_then(Value::as_array)
        .and_then(|urls| urls.iter().find_map(Value::as_str))
        .map(str::to_string);
    if service_version.is_none() || service_url.is_none() {
        return ready;
    }
    ready.service_version = service_version;
    ready.service_url = service_url;
    ready.suggest_reload = false;

    // `/api/config` returns the merged configuration documents. Failure here
    // is exactly the "config not loaded yet / invalid config" case the user
    // hits when asking too early.
    let config_ok = match config {
        Some(Value::Array(docs)) => !docs.is_empty(),
        Some(Value::Object(_)) => true,
        _ => false,
    };
    if !config_ok {
        return Readiness {
            state: "loading",
            title: tr("LOADING · 正在加载配置…", "LOADING · Loading configuration…", "LOADING · 設定を読み込み中…").into(),
            detail: tr("OpenCode 配置还没有加载完成，请稍候再提问；若持续如此，请检查配置后点击「重新加载配置」。", "OpenCode configuration has not finished loading; wait before asking. If this persists, check the configuration and click \"Reload configuration\".", "OpenCode の設定の読み込みがまだ完了していません。質問は少し待ってください。続く場合は設定を確認し、「設定を再読み込み」をクリックしてください。").into(),
            suggest_reload: true,
            ..ready
        };
    }

    // `/api/mcp` exposes `pending` servers that `opencode mcp list` may already
    // report as connected. Any pending server means initialization is unfinished.
    let (pending_mcp, failed_mcp) = match mcp {
        Some(doc) => {
            let mut pending = Vec::new();
            let mut failed = Vec::new();
            if let Some(data) = doc.get("data").and_then(Value::as_array) {
                for item in data {
                    let name = item
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or(tr("(未命名)", "(unnamed)", "(無名)"))
                        .to_string();
                    let status = item
                        .get("status")
                        .and_then(|s| s.get("status"))
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    if status == "pending" || status == "connecting" || status == "starting" {
                        pending.push(name);
                    } else if status == "failed"
                        || status == "error"
                        || status == "unauthorized"
                        || status == "needs_auth"
                    {
                        failed.push(name);
                    }
                }
            }
            (pending, failed)
        }
        None => (Vec::new(), Vec::new()),
    };
    ready.pending_mcp = pending_mcp.clone();
    ready.failed_mcp = failed_mcp.clone();

    if mcp.is_none() {
        return Readiness {
            state: "loading",
            title: tr("LOADING · 正在读取 MCP 状态…", "LOADING · Reading MCP status…", "LOADING · MCP の状態を読み取り中…").into(),
            detail: tr("OpenCode 服务已启动，正在初始化 MCP 服务器，请稍候。", "The OpenCode service is running and initializing MCP servers; please wait.", "OpenCode サービスは起動済みで、MCP サーバーを初期化中です。しばらくお待ちください。").into(),
            ..ready
        };
    }
    if !pending_mcp.is_empty() {
        return Readiness {
            state: "loading",
            title: tr("LOADING · MCP 正在初始化…", "LOADING · MCP is initializing…", "LOADING · MCP を初期化中…").into(),
            detail: tf!("{} 仍连接中，配置尚未完全就绪，请稍候再提问。", "{} still connecting; configuration is not fully ready, so wait before asking.", "{} はまだ接続中で、設定も完全には準備できていません。質問は少し待ってください。",
                pending_mcp.join(list_sep())
            ),
            ..ready
        };
    }

    // If an agent is currently generating a reply in this project, the session
    // is busy rather than ready for a new question.
    if session_busy_for_project(active, project_dir) {
        return Readiness {
            state: "busy",
            title: tr("BUSY · 此项目有会话正在回复中", "BUSY · A session in this project is replying", "BUSY · このプロジェクトのセッションが応答中です").into(),
            detail: tr("OpenCode 已就绪，但此项目中有一个会话正在生成回复，请等待完成后再提问。", "OpenCode is ready, but a session in this project is generating a reply; wait for it to finish before asking.", "OpenCode は準備完了ですが、このプロジェクトでセッションが応答を生成中です。完了してから質問してください。").into(),
            ..ready
        };
    }

    let mut detail = match (&ready.service_version, &ready.service_url) {
        (Some(v), Some(u)) => tf!("OpenCode {v} 已就绪（{u}），配置与 MCP 初始化完成，可以提问。", "OpenCode {v} is ready ({u}); configuration and MCP initialization finished, you can ask now.", "OpenCode {v} は準備完了です（{u}）。設定と MCP の初期化が完了し、質問できます。"),
        _ => tr("OpenCode 配置与 MCP 初始化完成，可以提问。", "OpenCode configuration and MCP initialization finished; you can ask now.", "OpenCode の設定と MCP の初期化が完了し、質問できます。").into(),
    };
    if !failed_mcp.is_empty() {
        detail.push_str(&tf!(" 注意：{} 个 MCP 未连接（{}），不影响提问，详见下方。", " Note: {} MCP(s) are not connected ({}); this does not block asking — see below.", " 注意：{} 個の MCP が未接続です（{}）。質問には影響しません。詳細は下をご覧ください。",
            failed_mcp.len(),
            failed_mcp.join(list_sep())
        ));
    }
    Readiness {
        state: "ready",
        title: tr("READY · 可以提问", "READY · Ready to ask", "READY · 質問できます").into(),
        detail,
        ..ready
    }
}

/// Readiness for OpenCode v1, derived from the `opencode mcp list` result.
///
/// v1 has no background service API (`opencode api` does not exist), so the
/// CLI run itself is the health probe: if it succeeded, OpenCode works; the
/// parsed server states decide between loading and ready. Session activity
/// cannot be detected on v1.
fn readiness_from_cli_list(version: Option<&str>, servers: &[ServerEntry]) -> Readiness {
    let version_text = version.map(str::to_string).unwrap_or_else(|| {
        tr("（版本未知）", " (unknown version)", "（バージョン不明）").to_string()
    });
    let pending: Vec<String> = servers
        .iter()
        .filter(|s| s.state == "pending")
        .map(|s| s.name.clone())
        .collect();
    let failed: Vec<String> = servers
        .iter()
        .filter(|s| s.state == "failed")
        .map(|s| s.name.clone())
        .collect();

    if !pending.is_empty() {
        return Readiness {
            state: "loading",
            title: tr("LOADING · MCP 正在初始化…", "LOADING · MCP is initializing…", "LOADING · MCP を初期化中…").into(),
            detail: tf!(
                "{} 仍连接中，请稍候再提问。",
                "{} still connecting; wait before asking.",
                "{} はまだ接続中です。質問は少し待ってください。",
                pending.join(list_sep())
            ),
            service_version: Some(version_text),
            service_url: None,
            pending_mcp: pending,
            failed_mcp: Vec::new(),
            suggest_reload: false,
        };
    }

    let mut detail = tr(
        "v1 没有后台服务 API，无法检测会话忙闲；就绪状态基于 `opencode mcp list` 的结果。",
        "v1 has no background service API, so session activity cannot be detected; readiness is based on the `opencode mcp list` result.",
        "v1 にはバックグラウンド サービス API がないため、セッションの使用状況は検出できません。準備状態は `opencode mcp list` の結果に基づきます。",
    )
    .to_string();
    if !failed.is_empty() {
        detail.push_str(&tf!(
            " 注意：{} 个 MCP 未连接（{}），不影响提问，详见下方。",
            " Note: {} MCP(s) are not connected ({}); this does not block asking — see below.",
            " 注意：{} 個の MCP が未接続です（{}）。質問には影響しません。詳細は下をご覧ください。",
            failed.len(),
            failed.join(list_sep())
        ));
    }
    Readiness {
        state: "ready",
        title: tr("READY · 可以提问", "READY · Ready to ask", "READY · 質問できます").into(),
        detail,
        service_version: Some(version_text),
        service_url: None,
        pending_mcp: Vec::new(),
        failed_mcp: failed,
        suggest_reload: false,
    }
}

/// Merges the runtime status from `/api/mcp` (v2) into the server list parsed
/// from `opencode mcp list`.
///
/// The runtime document is authoritative for servers it knows about: the CLI
/// list can be stale or disagree with the service (e.g. "needs authentication"
/// in the CLI while the runtime reports "connected"). Runtime-only servers are
/// appended; CLI-only servers (e.g. disabled ones) are kept.
fn merge_runtime_status(servers: Vec<ServerEntry>, mcp: Option<&Value>) -> Vec<ServerEntry> {
    let Some(doc) = mcp else {
        return servers;
    };
    let Some(data) = doc.get("data").and_then(Value::as_array) else {
        return servers;
    };

    let mut servers = servers;
    for item in data {
        let Some(name) = item.get("name").and_then(Value::as_str) else {
            continue;
        };
        let status = item
            .get("status")
            .and_then(|s| s.get("status"))
            .and_then(Value::as_str)
            .unwrap_or_default();
        let mapped: &'static str = match status {
            "connected" => "connected",
            "failed" | "error" => "failed",
            "unauthorized" | "needs_auth" | "needs auth" => "auth",
            "pending" | "connecting" | "starting" => "pending",
            "disabled" | "not enabled" => "disabled",
            _ => continue,
        };
        let detail = item
            .get("status")
            .and_then(|s| s.get("error"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .map(str::to_string);
        if let Some(entry) = servers.iter_mut().find(|e| e.name == name) {
            if entry.state != mapped {
                entry.state = mapped;
                entry.detail = detail.unwrap_or_else(|| mapped.to_string());
            } else if mapped == "failed" {
                if let Some(detail) = detail {
                    entry.detail = detail;
                }
            }
        } else {
            servers.push(ServerEntry {
                name: name.to_string(),
                state: mapped,
                detail: detail.unwrap_or_else(|| mapped.to_string()),
            });
        }
    }
    servers
}

fn session_busy_for_project(active: Option<&Value>, project_dir: Option<&str>) -> bool {
    let Some(Value::Object(data)) = active.and_then(|a| a.get("data")) else {
        return false;
    };
    if data.is_empty() {
        return false;
    }
    let Some(project_dir) = project_dir else {
        return true;
    };
    let want = normalize_dir(project_dir);
    // Only a session proven to live in this project makes it busy. Entries
    // whose directory is unknown (for example when the detail lookup failed)
    // must not block the project: a stale or foreign session would otherwise
    // show BUSY forever.
    data.values().any(|session| {
        session_directory(session)
            .map(|dir| normalize_dir(dir) == want)
            .unwrap_or(false)
    })
}

/// Directory of a session document (`/api/session/<id>` or an enriched
/// `/api/session/active` entry).
fn session_directory(session: &Value) -> Option<&str> {
    session
        .get("location")
        .and_then(|l| l.get("directory"))
        .and_then(Value::as_str)
        .or_else(|| session.get("directory").and_then(Value::as_str))
}

/// Whether a session id can be interpolated into `/api/session/<id>` safely.
fn usable_active_session_id(id: &str) -> bool {
    id.starts_with("ses_")
        && id.len() <= 128
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

/// Adds the project directory to active sessions that don't carry one.
///
/// OpenCode 2.7's `/api/session/active` only returns `{"type":"running"}` per
/// session id (see the `SessionActive` schema), so the directory has to come
/// from `GET /api/session/<id>`. Without it every active session in the
/// server process (other projects included) was mistaken for a session in the
/// current project and showed BUSY here.
fn enrich_active_directories(
    ctx: &Invocation,
    active: Option<Value>,
    project_dir: Option<&str>,
) -> Option<Value> {
    let mut active = active?;
    if project_dir.is_none() {
        return Some(active);
    }
    let ids: Vec<String> = active
        .get("data")
        .and_then(Value::as_object)
        .map(|data| {
            data.iter()
                .filter(|(id, session)| {
                    session_directory(session).is_none() && usable_active_session_id(id)
                })
                .map(|(id, _)| id.clone())
                .collect()
        })
        .unwrap_or_default();
    if ids.is_empty() {
        return Some(active);
    }
    let Some(data) = active.get_mut("data").and_then(Value::as_object_mut) else {
        return Some(active);
    };
    for id in ids {
        let detail = api_probe(ctx, &format!("/api/session/{id}"));
        let Some(dir) = detail
            .value
            .as_ref()
            .and_then(|v| v.get("data"))
            .and_then(session_directory)
        else {
            continue;
        };
        if let Some(Value::Object(session)) = data.get_mut(&id) {
            session.insert("directory".to_string(), Value::String(dir.to_string()));
        }
    }
    Some(active)
}

fn normalize_dir(path: &str) -> String {
    // Preserve case and filename whitespace: paths differing only in case or a
    // trailing space can be different directories on a case-sensitive POSIX
    // filesystem. Only Windows paths (an ASCII drive letter followed by `:` or
    // a UNC prefix) treat `\` as a separator; on POSIX a backslash is a literal
    // file-name character, so it must not be rewritten. An absolute POSIX path
    // such as `/:foo` must not enter the Windows branch even though its second
    // byte is `:`.
    let bytes = path.as_bytes();
    let windows = (bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':')
        || path.starts_with("\\\\");
    let normalized = if windows {
        path.replace('\\', "/")
    } else {
        path.to_string()
    };
    let trimmed = normalized.trim_end_matches('/');
    if trimmed.is_empty() {
        if normalized.starts_with('/') {
            "/".to_string()
        } else if windows && normalized.len() >= 2 {
            normalized[..2].to_string() + "/"
        } else {
            normalized
        }
    } else if windows && trimmed.len() == 2 && trimmed.as_bytes()[1] == b':' {
        normalized
    } else {
        trimmed.to_string()
    }
}

/// Runs the approved `opencode` executable with `args`, extending the call
/// budget with a host task so long-running commands do not time out.
fn run_opencode(ctx: &Invocation, title: &str, args: &[&str]) -> Result<ProcessOutput, Error> {
    let task = host::begin_task(title, true);
    let args: Vec<String> = args.iter().map(|s| (*s).to_string()).collect();
    let project = ctx.project();
    let result = match &project {
        Some(project) => project.run_process(PROGRAM, &args, None),
        None => host::run_process(PROGRAM, &args, None),
    };
    drop(task);
    result
}

/// Runs `opencode debug config` and parses the MCP server definitions.
/// Never fails: an unavailable config simply means no extra context.
fn collect_configs(ctx: &Invocation) -> Vec<ServerConfig> {
    match run_opencode(ctx, tr("读取 MCP 配置", "Read MCP configuration", "MCP の設定を読み取る"), &["debug", "config"]) {
        Ok(output) if output.status == Some(0) => parse_config_servers(&clean_output(&output.stdout)),
        _ => Vec::new(),
    }
}

/// Parses the JSON printed by `opencode debug config`.
///
/// The CLI prints an array of documents in override order; later documents
/// override earlier ones. It may also print a single object with `info`.
fn parse_config_servers(text: &str) -> Vec<ServerConfig> {
    let Ok(root) = serde_json::from_str::<Value>(text) else {
        return Vec::new();
    };
    let docs: Vec<&Value> = match &root {
        Value::Array(items) => items.iter().collect(),
        other => vec![other],
    };

    let mut merged: BTreeMap<String, (Map<String, Value>, Option<String>)> = BTreeMap::new();

    for doc in docs {
        let info = doc.get("info").unwrap_or(doc);
        let Some(mcp) = info.get("mcp").and_then(Value::as_object) else {
            continue;
        };
        let servers = match mcp.get("servers").and_then(Value::as_object) {
            Some(servers) => servers,
            None if !mcp.is_empty() && mcp.values().all(Value::is_object) => mcp,
            None => continue,
        };
        let path = doc.get("path").and_then(Value::as_str).map(str::to_string);
        for (name, def) in servers {
            let Some(def) = def.as_object() else {
                continue;
            };
            let entry = merged.entry(name.clone()).or_insert_with(|| (Map::new(), None));
            for (key, value) in def {
                if key == "headers" {
                    let existing = entry
                        .0
                        .entry("headers")
                        .or_insert_with(|| Value::Object(Map::new()));
                    if let (Some(existing), Some(headers)) =
                        (existing.as_object_mut(), value.as_object())
                    {
                        for (header, header_value) in headers {
                            existing.insert(header.clone(), header_value.clone());
                        }
                        continue;
                    }
                }
                entry.0.insert(key.clone(), value.clone());
            }
            // A later document that switches transport should not inherit the
            // old transport's fields (e.g. local command after a remote override).
            let has_url = def.contains_key("url");
            let has_command = def.contains_key("command");
            if has_url && !has_command {
                entry.0.remove("command");
            }
            if has_command && !has_url {
                entry.0.remove("url");
            }
            if path.is_some() {
                entry.1 = path.clone();
            }
        }
    }

    merged
        .into_iter()
        .map(|(name, (map, path))| build_server_config(name, &map, path))
        .collect()
}

fn build_server_config(
    name: String,
    map: &Map<String, Value>,
    config_path: Option<String>,
) -> ServerConfig {
    let mut cfg = ServerConfig {
        name,
        config_path,
        ..ServerConfig::default()
    };
    cfg.kind = map
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    cfg.url = map
        .get("url")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_string();
    cfg.command = match map.get("command") {
        Some(Value::Array(parts)) => parts
            .iter()
            .filter_map(Value::as_str)
            .map(|part| {
                let quoted = part.starts_with('"') && part.ends_with('"') && part.len() >= 2;
                if part.is_empty() || (part.contains(char::is_whitespace) && !quoted) {
                    format!("\"{part}\"")
                } else {
                    part.to_string()
                }
            })
            .collect::<Vec<_>>()
            .join(" "),
        Some(Value::String(command)) => command.trim().to_string(),
        _ => String::new(),
    };
    if cfg.kind.is_empty() {
        if !cfg.url.is_empty() {
            cfg.kind = "remote".to_string();
        } else if !cfg.command.is_empty() {
            cfg.kind = "local".to_string();
        }
    }
    cfg.oauth = map.get("oauth").and_then(Value::as_bool);
    cfg.enabled = map.get("enabled").and_then(Value::as_bool);
    if let Some(headers) = map.get("headers").and_then(Value::as_object) {
        for key in headers.keys() {
            let lower = key.to_ascii_lowercase();
            if lower.contains("auth")
                || lower.contains("token")
                || lower.contains("key")
                || lower.contains("secret")
                || lower.contains("cookie")
            {
                cfg.has_auth_header = true;
            }
            cfg.header_keys.push(key.clone());
        }
    }
    let mut env_refs = Vec::new();
    for value in map.values() {
        collect_env_refs(value, &mut env_refs);
    }
    cfg.env_refs = env_refs;
    cfg
}

fn collect_env_refs(value: &Value, out: &mut Vec<String>) {
    match value {
        Value::String(text) => {
            let mut rest = text.as_str();
            while let Some(start) = rest.find("{env:") {
                let after = &rest[start + 5..];
                let Some(end) = after.find('}') else {
                    break;
                };
                let name = after[..end].trim();
                if !name.is_empty() && !out.iter().any(|existing| existing == name) {
                    out.push(name.to_string());
                }
                rest = &after[end + 1..];
            }
        }
        Value::Array(items) => {
            for item in items {
                collect_env_refs(item, out);
            }
        }
        Value::Object(map) => {
            for item in map.values() {
                collect_env_refs(item, out);
            }
        }
        _ => {}
    }
}

const NETWORK_SIGNALS: &[&str] = &[
    "econnrefused",
    "unable to connect",
    "connection refused",
    "econnreset",
    "enotfound",
    "etimedout",
    "fetch failed",
    "network",
    "dns",
    "getaddrinfo",
    "connect timeout",
    "timed out",
    "timeout",
    "unreachable",
    "ssl",
    "tls",
    "certificate",
    "socket",
];

const COMMAND_SIGNALS: &[&str] = &[
    "spawn",
    "enoent",
    "command not found",
    "not recognized",
    "no such file",
    "eacces",
    "permission denied",
    "exited",
    "exit code",
    "terminated",
    "killed",
    "invalid command",
    "cannot find",
];

const SERVICE_SIGNALS: &[&str] = &[
    "econnrefused",
    "unable to connect",
    "connection refused",
    "unexpected content type",
    "version negotiation",
    "posting to endpoint",
    "econnreset",
    "http 4",
    "http 5",
    "timed out",
    "timeout",
    "eof",
];

fn contains_any(haystack: &str, needles: &[&str]) -> bool {
    needles.iter().any(|needle| haystack.contains(needle))
}

/// Whether the server is (most likely) the hangwin Chrome MCP setup, which
/// needs both a Chrome extension and a local bridge service on port 12306.
fn is_chrome_mcp(name: &str, cfg: Option<&ServerConfig>, detail: &str) -> bool {
    let name = name.to_ascii_lowercase();
    if name.contains("chrome-mcp") || name.contains("mcp-chrome") || name.contains("chromemcp") {
        return true;
    }
    if let Some(cfg) = cfg {
        let url = cfg.url.to_ascii_lowercase();
        let command = cfg.command.to_ascii_lowercase();
        if url.contains("12306") || url.contains("mcp-chrome") || url.contains("chrome-mcp") {
            return true;
        }
        if command.contains("mcp-chrome")
            || command.contains("chrome-mcp")
            || command.contains("chrome_mcp")
        {
            return true;
        }
    }
    let detail = detail.to_ascii_lowercase();
    detail.contains("12306") || detail.contains("mcp-chrome") || detail.contains("chrome-mcp")
}

/// Picks the remediation category from the CLI detail and the server config.
fn classify_failure(entry: &ServerEntry, cfg: Option<&ServerConfig>) -> &'static str {
    if entry.state == "disabled" || cfg.and_then(|c| c.enabled) == Some(false) {
        return "disabled";
    }
    let detail = entry.detail.to_lowercase();
    if is_chrome_mcp(&entry.name, cfg, &detail) {
        return "chrome-mcp";
    }

    let kind = cfg.map(|c| c.kind.as_str()).unwrap_or("");
    let oauth_setting = cfg.and_then(|c| c.oauth);
    let has_token_cfg = cfg.is_some_and(|c| c.has_auth_header || !c.env_refs.is_empty());
    let header_mention = detail.contains("authorization")
        || detail.contains("bearer")
        || detail.contains("bad credentials")
        || detail.contains("invalid token")
        || detail.contains("api key");
    let oauth_words = detail.contains("oauth")
        || detail.contains("needs auth")
        || detail.contains("needs_auth")
        || detail.contains("authentication required")
        || detail.contains("unauthorized")
        || detail.contains("401");
    let token_words =
        oauth_words || header_mention || detail.contains("token") || detail.contains("403") || detail.contains("forbidden");

    if entry.state == "auth" || oauth_words {
        if oauth_setting == Some(false) || has_token_cfg {
            return "token";
        }
        if oauth_setting == Some(true) {
            return "oauth";
        }
        if kind == "local" {
            return "local-command";
        }
        return "oauth";
    }
    if token_words && (has_token_cfg || oauth_setting == Some(false) || header_mention) {
        return "token";
    }

    match kind {
        "local" => {
            let service_signal = contains_any(&detail, SERVICE_SIGNALS);
            let command_signal = contains_any(&detail, COMMAND_SIGNALS);
            if service_signal && !command_signal {
                "local-service"
            } else if command_signal {
                "local-command"
            } else if detail.contains("http") || detail.contains("://") {
                "local-service"
            } else {
                "local-command"
            }
        }
        "remote" => {
            if contains_any(&detail, NETWORK_SIGNALS) {
                "remote-unreachable"
            } else {
                "http-error"
            }
        }
        _ => {
            if contains_any(&detail, NETWORK_SIGNALS) {
                if detail.contains("http")
                    && !detail.contains("econnrefused")
                    && !detail.contains("unable to connect")
                {
                    "http-error"
                } else {
                    "remote-unreachable"
                }
            } else if contains_any(&detail, COMMAND_SIGNALS) {
                "local-command"
            } else {
                "generic"
            }
        }
    }
}

fn short_detail_text(detail: &str) -> String {
    let mut text = detail.trim();
    for prefix in ["failed:", "Failed:", "error:", "Error:"] {
        if let Some(rest) = text.strip_prefix(prefix) {
            text = rest.trim();
            break;
        }
    }
    if text.is_empty() {
        tr("未返回详细错误信息", "No detailed error information returned", "詳細なエラー情報は返されませんでした").to_string()
    } else {
        truncate(text, 180)
    }
}

fn short_detail(entry: &ServerEntry) -> String {
    short_detail_text(&entry.detail)
}

fn action(id: &'static str, label: &str, style: &'static str) -> FixAction {
    FixAction {
        id,
        label: label.to_string(),
        style,
    }
}

impl Remediation {
    fn new(server: &str, category: &'static str) -> Self {
        Self {
            kind: "remediation",
            server: server.to_string(),
            status: "guidance",
            category,
            title: String::new(),
            summary: String::new(),
            steps: Vec::new(),
            actions: Vec::new(),
            command: None,
            config_path: None,
            note: None,
            timeout_note: None,
            wait_seconds: None,
        }
    }
}

/// Builds the base guidance for a failure category. Network / loading side
/// effects are applied separately by [`handle_fix`].
fn build_remediation(
    server: &str,
    entry: &ServerEntry,
    cfg: Option<&ServerConfig>,
    category: &'static str,
) -> Remediation {
    let config_path = cfg.and_then(|c| c.config_path.clone());
    let url = cfg.map(|c| c.url.clone()).filter(|u| !u.is_empty());
    let command = cfg.map(|c| c.command.clone()).filter(|c| !c.is_empty());
    let detail = short_detail(entry);

    let mut r = Remediation::new(server, category);
    r.config_path = config_path.clone();

    match category {
        "oauth" => {
            r.title = tr("需要完成 OAuth 授权", "OAuth authorization required", "OAuth 認証が必要です").into();
            r.summary = tf!("{server} 需要登录授权后才能连接。点击「重新认证」会在集成终端中运行认证命令。", "{server} needs sign-in authorization before it can connect. Clicking \"Re-authenticate\" runs the auth command in the integrated terminal.", "{server} はログイン認証後に接続できます。「再認証」をクリックすると、統合ターミナルで認証コマンドを実行します。");
            r.steps = vec![
                if shell_display_safe(server) {
                    tf!("终端会运行 `opencode mcp auth {server}`，请查看其中的认证提示。", "The terminal runs `opencode mcp auth {server}`; follow the authorization prompt there.", "ターミナルで `opencode mcp auth {server}` を実行します。表示される認証の案内に従ってください。")
                } else {
                    tr("服务器名包含 shell 特殊字符，这里不提供可复制的命令文本；点击「重新认证」，插件会把服务器名作为单个参数在集成终端中运行认证命令。", "The server name contains shell-special characters, so no copyable command is shown. Click \"Re-authenticate\": the plugin runs the auth command in the integrated terminal, passing the server name as a single argument.", "サーバー名にシェルの特殊文字が含まれるため、コピー可能なコマンドは表示しません。「再認証」をクリックすると、プラグインがサーバー名を 1 つの引数として統合ターミナルで認証コマンドを実行します。").into()
                },
                tr("如果终端给出了链接或验证码，请按提示在浏览器中打开链接并完成登录授权。", "If the terminal shows a link or code, open the link in your browser and finish sign-in as prompted.", "ターミナルにリンクやコードが表示された場合は、案内に従ってブラウザーでリンクを開き、ログイン認証を完了してください。").into(),
                tr("授权完成后回到此面板，插件会自动刷新并显示「已连接」；也可以点击「重新检测」立即检查。", "After authorization, return to this panel; the plugin refreshes automatically and shows \"Connected\", or click \"Re-check\" to check now.", "認証が完了したらこのパネルに戻ってください。プラグインが自動更新して「接続済み」と表示します。「再チェック」をクリックしてすぐ確認することもできます。").into(),
                tr("如果浏览器没有打开，请手动复制终端里的授权链接到浏览器；认证失败时可以点击「重新认证」重试。", "If the browser did not open, copy the authorization link from the terminal into your browser; if authorization fails, click \"Re-authenticate\" to retry.", "ブラウザーが開かなかった場合は、ターミナルの認証リンクを手動でブラウザーにコピーしてください。認証に失敗した場合は「再認証」をクリックして再試行できます。").into(),
            ];
            r.actions = vec![
                action("recheck", tr("重新检测", "Re-check", "再チェック"), "primary"),
                action("auth-terminal", tr("重新认证", "Re-authenticate", "再認証"), "secondary"),
                action("open-docs", tr("查看 MCP 文档", "Open MCP docs", "MCP ドキュメントを見る"), "secondary"),
                action("search", tr("搜索解决方法", "Search for solutions", "解決方法を検索"), "secondary"),
            ];
            r.command = auth_command_text(server);
            r.timeout_note = Some(
                tr("等待授权超时。如果终端中的授权已经完成，请点击「重新检测」；否则点击「重新认证」重试。", "Authorization timed out. If authorization in the terminal already finished, click \"Re-check\"; otherwise click \"Re-authenticate\" to retry.", "認証がタイムアウトしました。ターミナルでの認証が完了している場合は「再チェック」を、そうでない場合は「再認証」をクリックして再試行してください。")
                    .into(),
            );
        }
        "token" => {
            r.title = tr("认证令牌无效或未配置", "Auth token invalid or missing", "認証トークンが無効または未設定です").into();
            r.summary = tf!("{server} 的认证被拒绝：{detail}。通常表示 Authorization 等认证头缺失、格式错误或令牌已失效。", "{server} authentication was rejected: {detail}. Usually an auth header such as Authorization is missing, malformed, or the token expired.", "{server} の認証が拒否されました：{detail}。通常は Authorization などの認証ヘッダーが欠落している、形式が誤っている、またはトークンが期限切れです。");
            let mut steps = Vec::new();
            if let Some(cfg) = cfg {
                if !cfg.env_refs.is_empty() {
                    steps.push(tf!("检查环境变量 {} 是否已在启动 OpenCode 的环境中设置且未过期（配置里的令牌会从该变量读取）。", "Check that environment variable {} is set in the environment that starts OpenCode and is not expired (the token in the config is read from this variable).", "環境変数 {} が OpenCode を起動する環境で設定され、期限切れでないことを確認してください（設定内のトークンはこの変数から読み取られます）。",
                        cfg.env_refs.join(list_sep())
                    ));
                }
                if !cfg.header_keys.is_empty() {
                    steps.push(tf!("检查 OpenCode 配置中该服务器的 headers（{}），确认令牌格式正确，例如 `Authorization: Bearer <你的令牌>`，Bearer 后不要有重复空格。", "Check this server's headers ({}) in the OpenCode configuration; make sure the token format is right, e.g. `Authorization: Bearer <your-token>`, with no extra spaces after Bearer.", "OpenCode の設定でこのサーバーの headers（{}）を確認し、`Authorization: Bearer <あなたのトークン>` のようにトークンの形式が正しいこと、Bearer の後に余分な空白がないことを確認してください。",
                        cfg.header_keys.join(list_sep())
                    ));
                }
                if cfg.oauth == Some(false) && !cfg.has_auth_header {
                    steps.push(tr("该服务器设置了 `oauth: false` 但没有配置认证头，请在配置的 `headers` 中加入 `Authorization: Bearer <你的令牌>`，或删除 `oauth: false` 改用 OAuth 授权。", "This server sets `oauth: false` without an auth header. Add `Authorization: Bearer <your-token>` to `headers`, or remove `oauth: false` to use OAuth.", "このサーバーは `oauth: false` を設定していますが認証ヘッダーがありません。設定の `headers` に `Authorization: Bearer <あなたのトークン>` を追加するか、`oauth: false` を削除して OAuth 認証を使ってください。").into());
                }
            }
            if steps.is_empty() {
                steps.push(tr("打开 OpenCode 配置，检查该服务器的 `headers`、`oauth` 设置或环境变量中的令牌是否正确且未过期。", "Open the OpenCode configuration and check that this server's `headers`, `oauth` setting, or token in environment variables is correct and not expired.", "OpenCode の設定を開き、このサーバーの `headers`、`oauth` 設定、または環境変数のトークンが正しく期限切れでないことを確認してください。").into());
            }
            steps.push(tr("令牌或环境变量更新后，需要重新加载配置或重启 OpenCode 后台服务才会生效。", "After updating the token or environment variable, reload the configuration or restart the OpenCode background service for it to take effect.", "トークンや環境変数を更新した後は、設定を再読み込みするか OpenCode バックグラウンド サービスを再起動しないと反映されません。").into());
            steps.push(tr("修复后点击「重新检测」；连接成功后面板会自动显示为绿色「已连接」。", "After fixing, click \"Re-check\"; once connected the panel shows a green \"Connected\".", "修正後は「再チェック」をクリックしてください。接続に成功すると、パネルは緑色の「接続済み」と表示します。").into());
            r.steps = steps;
            r.actions = vec![
                action("reload", tr("重新加载配置", "Reload configuration", "設定を再読み込み"), "primary"),
                action("restart-service", tr("重启后台服务", "Restart background service", "バックグラウンド サービスを再起動"), "secondary"),
                action("recheck", tr("重新检测", "Re-check", "再チェック"), "secondary"),
                action("open-docs", tr("查看 MCP 文档", "Open MCP docs", "MCP ドキュメントを見る"), "secondary"),
                action("search", tr("搜索解决方法", "Search for solutions", "解決方法を検索"), "secondary"),
            ];
            r.timeout_note = Some(
                tr("重新加载后仍未连接。请按上方步骤检查令牌和配置，保存后再点击「重新加载配置」或「重启后台服务」。", "Still not connected after reloading. Follow the steps above to check the token and configuration, save, then click \"Reload configuration\" or \"Restart background service\".", "再読み込み後も接続されていません。上の手順でトークンと設定を確認して保存し、「設定を再読み込み」または「バックグラウンド サービスを再起動」をクリックしてください。")
                    .into(),
            );
        }
        "http-error" => {
            r.title = tr("服务器返回 HTTP 错误", "Server returned an HTTP error", "サーバーが HTTP エラーを返しました").into();
            r.summary = tf!("{server} 的请求失败：{detail}。可能是地址、请求头、协议版本或服务端临时故障。", "{server} request failed: {detail}. The address, request headers, protocol version, or a temporary server fault may be the cause.", "{server} のリクエストが失敗しました：{detail}。アドレス、リクエスト ヘッダー、プロトコル バージョン、またはサーバー側の一時的な障害が原因の可能性があります。");
            let mut steps = Vec::new();
            if let Some(url) = &url {
                steps.push(tf!("确认配置中的 URL 正确且服务端可访问：{url}", "Confirm the URL in the configuration is correct and the server is reachable: {url}", "設定の URL が正しく、サーバーにアクセスできることを確認してください：{url}"));
            }
            steps.push(tr("如果是 400 / 401 / 403：检查 `headers`、令牌或 OAuth 设置是否与服务端要求一致。", "For 400 / 401 / 403: check that `headers`, token, or OAuth settings match what the server expects.", "400 / 401 / 403 の場合：`headers`、トークン、または OAuth 設定がサーバーの要件と一致しているか確認してください。").into());
            steps.push(tr("如果是 404 / 405：确认 URL 指向 MCP 端点（通常以 `/mcp` 结尾）。", "For 404 / 405: make sure the URL points to the MCP endpoint (usually ending in `/mcp`).", "404 / 405 の場合：URL が MCP エンドポイント（通常は `/mcp` で終わる）を指していることを確認してください。").into());
            steps.push(tr("如果是 5xx 或连接被重置：可能是服务端临时故障或网络问题，稍后重试。", "For 5xx or a reset connection: it may be a temporary server fault or network problem — try again later.", "5xx または接続リセットの場合：サーバーの一時的な障害かネットワーク問題の可能性があるため、後で再試行してください。").into());
            steps.push(tr("已尝试自动重新加载配置；仍未连接时，修改配置或等待服务恢复后再点击「重新加载配置」。", "Automatic configuration reload was attempted; if still not connected, edit the configuration or wait for the service to recover, then click \"Reload configuration\".", "設定の自動再読み込みを試みました。まだ接続されない場合は、設定を修正するかサービスが回復するのを待ってから「設定を再読み込み」をクリックしてください。").into());
            r.steps = steps;
            r.actions = vec![
                action("reload", tr("重新加载配置", "Reload configuration", "設定を再読み込み"), "primary"),
                action("restart-service", tr("重启后台服务", "Restart background service", "バックグラウンド サービスを再起動"), "secondary"),
                action("recheck", tr("重新检测", "Re-check", "再チェック"), "secondary"),
                action("open-docs", tr("查看 MCP 文档", "Open MCP docs", "MCP ドキュメントを見る"), "secondary"),
                action("search", tr("搜索解决方法", "Search for solutions", "解決方法を検索"), "secondary"),
            ];
            r.timeout_note = Some(
                tr("重新加载后仍未连接。请按步骤检查地址和请求头，或稍后重试；也可以点击「重启后台服务」。", "Still not connected after reloading. Follow the steps to check the address and headers, or try again later; you can also click \"Restart background service\".", "再読み込み後も接続されていません。手順に従ってアドレスとヘッダーを確認するか、後で再試行してください。「バックグラウンド サービスを再起動」をクリックすることもできます。")
                    .into(),
            );
        }
        "remote-unreachable" => {
            r.title = tr("无法连接到远程 MCP 服务器", "Cannot connect to the remote MCP server", "リモート MCP サーバーに接続できません").into();
            r.summary = tf!("{server} 连接失败：{detail}。这通常是网络、代理、DNS 或服务地址不可达导致的。", "{server} connection failed: {detail}. This is usually caused by network, proxy, DNS, or an unreachable service address.", "{server} の接続に失敗しました：{detail}。通常はネットワーク、プロキシ、DNS、またはサービス アドレスに到達できないことが原因です。");
            let mut steps = Vec::new();
            if let Some(url) = &url {
                steps.push(tf!("确认地址可以从本机访问：{url}（可在浏览器或终端中检查网络）。", "Confirm the address is reachable from this machine: {url} (you can check the network in a browser or terminal).", "このマシンからアドレスにアクセスできることを確認してください：{url}（ブラウザーまたはターミナルでネットワークを確認できます）。"));
            } else {
                steps.push(tr("打开 OpenCode 配置，确认该服务器的 `url` 正确且可以从本机访问。", "Open the OpenCode configuration and confirm this server's `url` is correct and reachable from this machine.", "OpenCode の設定を開き、このサーバーの `url` が正しく、このマシンからアクセスできることを確認してください。").into());
            }
            steps.push(tr("检查网络、代理或 VPN 设置；如果地址指向内网或本机，确认对应服务已经启动并监听正确端口。", "Check network, proxy, or VPN settings; if the address points to an intranet or local machine, make sure the service is running and listening on the right port.", "ネットワーク、プロキシ、VPN の設定を確認してください。アドレスが社内ネットワークやローカル マシンを指す場合は、対応するサービスが起動し、正しいポートで待ち受けていることを確認してください。").into());
            steps.push(tr("修复网络后点击「重新检测」；面板会自动刷新连接状态。", "After fixing the network, click \"Re-check\"; the panel refreshes the connection status automatically.", "ネットワークを修正したら「再チェック」をクリックしてください。パネルが接続状態を自動更新します。").into());
            r.steps = steps;
            r.actions = vec![
                action("recheck", tr("重新检测", "Re-check", "再チェック"), "primary"),
                action("search", tr("搜索解决方法", "Search for solutions", "解決方法を検索"), "secondary"),
                action("open-docs", tr("查看 MCP 文档", "Open MCP docs", "MCP ドキュメントを見る"), "secondary"),
            ];
        }
        "local-service" => {
            r.title = tr("本地服务未启动或无法访问", "Local service not running or unreachable", "ローカル サービスが未起動またはアクセスできません").into();
            r.summary = tf!("{server} 的本地 MCP 服务没有响应：{detail}。通常是配套的后台服务没有运行，或端口未监听。", "{server}'s local MCP service did not respond: {detail}. Usually the companion background service is not running or the port is not listening.", "{server} のローカル MCP サービスが応答しません：{detail}。通常は付随するバックグラウンド サービスが起動していないか、ポートが待ち受けていません。");
            let mut steps =
                vec![tr("确认该 MCP 依赖的本地服务已经启动，并监听配置中的地址和端口。", "Make sure the local service this MCP depends on is running and listening on the address and port in the configuration.", "この MCP が依存するローカル サービスが起動し、設定のアドレスとポートで待ち受けていることを確認してください。").to_string()];
            if let Some(command) = &command {
                steps.push(tf!("配置中的本地命令是 `{command}`；可在终端手动运行它，查看启动日志和报错。", "The local command in the configuration is `{command}`; run it manually in a terminal to see startup logs and errors.", "設定のローカル コマンドは `{command}` です。ターミナルで手動実行して起動ログとエラーを確認できます。"));
            } else {
                steps.push(tr("打开 OpenCode 配置，查看该服务器的 `command`，在终端手动运行它以查看启动日志。", "Open the OpenCode configuration, find this server's `command`, and run it manually in a terminal to see startup logs.", "OpenCode の設定を開いてこのサーバーの `command` を確認し、ターミナルで手動実行して起動ログを見てください。").into());
            }
            steps.push(tr("如果它依赖浏览器扩展、桌面客户端或其他后台程序，请先启动对应程序并确认其服务已就绪。", "If it depends on a browser extension, desktop client, or other background program, start that program first and make sure its service is ready.", "ブラウザー拡張、デスクトップ クライアント、その他のバックグラウンド プログラムに依存する場合は、先に対応するプログラムを起動し、そのサービスが準備完了であることを確認してください。").into());
            steps.push(tr("服务启动后点击「重新检测」；如果仍失败，可以尝试「重新加载配置」或「重启后台服务」。", "After the service starts, click \"Re-check\"; if it still fails, try \"Reload configuration\" or \"Restart background service\".", "サービス起動後に「再チェック」をクリックしてください。それでも失敗する場合は「設定を再読み込み」または「バックグラウンド サービスを再起動」を試してください。").into());
            r.steps = steps;
            r.actions = vec![
                action("recheck", tr("重新检测", "Re-check", "再チェック"), "primary"),
                action("reload", tr("重新加载配置", "Reload configuration", "設定を再読み込み"), "secondary"),
                action("restart-service", tr("重启后台服务", "Restart background service", "バックグラウンド サービスを再起動"), "secondary"),
                action("search", tr("搜索解决方法", "Search for solutions", "解決方法を検索"), "secondary"),
                action("open-docs", tr("查看 MCP 文档", "Open MCP docs", "MCP ドキュメントを見る"), "secondary"),
            ];
            r.command = command;
        }
        "local-command" => {
            r.title = tr("本地 MCP 命令启动失败", "Local MCP command failed to start", "ローカル MCP コマンドの起動に失敗しました").into();
            r.summary = tf!("{server} 的本地命令无法启动或异常退出：{detail}。可能是命令不存在、参数错误或缺少运行环境。", "{server}'s local command could not start or exited abnormally: {detail}. The command may not exist, the arguments may be wrong, or the runtime environment may be missing.", "{server} のローカル コマンドを起動できないか異常終了しました：{detail}。コマンドが存在しない、引数が誤っている、または実行環境が不足している可能性があります。");
            let mut steps = Vec::new();
            if let Some(command) = &command {
                steps.push(tf!("在终端手动运行配置中的命令，查看完整报错：`{command}`", "Run the configured command manually in a terminal to see the full error: `{command}`", "設定のコマンドをターミナルで手動実行し、完全なエラーを確認してください：`{command}`"));
            } else {
                steps.push(tr("打开 OpenCode 配置，检查该服务器的 `command`、参数和环境变量是否正确。", "Open the OpenCode configuration and check that this server's `command`, arguments, and environment variables are correct.", "OpenCode の設定を開き、このサーバーの `command`、引数、環境変数が正しいことを確認してください。").into());
            }
            steps.push(tr("如果是 `npx` / `uvx` 等命令，确认已安装 Node.js 或 Python 且命令在 PATH 中；必要时先手动安装依赖。", "For commands like `npx` / `uvx`, make sure Node.js or Python is installed and the command is in PATH; install dependencies manually if needed.", "`npx` / `uvx` などのコマンドの場合は、Node.js または Python がインストールされ、コマンドが PATH に含まれていることを確認してください。必要なら先に依存関係を手動でインストールしてください。").into());
            steps.push(tr("命令本身能正常运行后，点击「重新检测」；如果修改了配置，先点击「重新加载配置」。", "Once the command runs normally, click \"Re-check\"; if you changed the configuration, click \"Reload configuration\" first.", "コマンド自体が正常に実行できるようになったら「再チェック」をクリックしてください。設定を変更した場合は、先に「設定を再読み込み」をクリックしてください。").into());
            r.steps = steps;
            r.actions = vec![
                action("recheck", tr("重新检测", "Re-check", "再チェック"), "primary"),
                action("reload", tr("重新加载配置", "Reload configuration", "設定を再読み込み"), "secondary"),
                action("search", tr("搜索解决方法", "Search for solutions", "解決方法を検索"), "secondary"),
                action("open-docs", tr("查看 MCP 文档", "Open MCP docs", "MCP ドキュメントを見る"), "secondary"),
            ];
            r.command = command;
        }
        "disabled" => {
            r.title = tr("该 MCP 服务器已被禁用", "This MCP server is disabled", "この MCP サーバーは無効になっています").into();
            r.summary = tf!("{server} 在 OpenCode 配置中被禁用（enabled = false），因此不会尝试连接。", "{server} is disabled in the OpenCode configuration (enabled = false), so no connection is attempted.", "{server} は OpenCode の設定で無効になっている（enabled = false）ため、接続は試行されません。");
            let location = config_path
                .as_ref()
                .map(|p| format!("{p} "))
                .unwrap_or_default();
            r.steps = vec![
                tf!("打开 OpenCode 配置文件 {location}，找到 {server}，把 `enabled` 改为 `true`（或删除 `enabled: false`）。", "Open the OpenCode configuration file {location}, find {server}, and change `enabled` to `true` (or remove `enabled: false`).", "OpenCode の設定ファイル {location} を開き、{server} を見つけて `enabled` を `true` に変更します（または `enabled: false` を削除します）。"),
                tr("保存文件后点击下方「重新加载配置」，让 OpenCode 重新读取配置。", "Save the file, then click \"Reload configuration\" below so OpenCode re-reads the configuration.", "ファイルを保存してから下の「設定を再読み込み」をクリックし、OpenCode に設定を再読み取りさせてください。").into(),
                tr("配置加载后会自动连接；连接成功时此面板会变为绿色「已连接」。", "It connects automatically after the configuration loads; once connected this panel turns green and shows \"Connected\".", "設定の読み込み後に自動で接続します。接続に成功するとこのパネルは緑色の「接続済み」に変わります。").into(),
            ];
            r.actions = vec![
                action("reload", tr("重新加载配置", "Reload configuration", "設定を再読み込み"), "primary"),
                action("recheck", tr("重新检测", "Re-check", "再チェック"), "secondary"),
                action("open-docs", tr("查看 MCP 文档", "Open MCP docs", "MCP ドキュメントを見る"), "secondary"),
            ];
            r.timeout_note = Some(
                tr("重新加载后该服务器仍处于禁用状态。请确认配置文件中已把 `enabled` 改为 `true` 并保存，然后再点击「重新加载配置」。", "This server is still disabled after reloading. Make sure `enabled` is set to `true` in the configuration file and saved, then click \"Reload configuration\" again.", "再読み込み後もこのサーバーは無効のままです。設定ファイルで `enabled` を `true` に変更して保存したことを確認し、もう一度「設定を再読み込み」をクリックしてください。")
                    .into(),
            );
        }
        "chrome-mcp" => {
            r.title = tr("Chrome MCP 桥接服务未运行", "Chrome MCP bridge service is not running", "Chrome MCP ブリッジ サービスが起動していません").into();
            r.summary = tf!("{server} 依赖 Chrome 扩展和本地桥接服务（默认 http://127.0.0.1:12306/mcp）。当前连接失败：{detail}。按下面步骤安装并启动后即可连接。", "{server} relies on a Chrome extension and a local bridge service (default http://127.0.0.1:12306/mcp). Connection failed: {detail}. Install and start them as described below to connect.", "{server} は Chrome 拡張とローカル ブリッジ サービス（既定 http://127.0.0.1:12306/mcp）に依存します。現在の接続に失敗しました：{detail}。以下の手順でインストールして起動すると接続できます。");
            r.steps = vec![
                tr("下载 Chrome 扩展：点击下方「下载 Chrome 扩展」，在打开的页面下载最新版扩展压缩包并解压到一个不会删除的文件夹。", "Download the Chrome extension: click \"Download Chrome extension\" below, download the latest extension archive from the page, and extract it to a folder you won't delete.", "Chrome 拡張をダウンロード：下の「Chrome 拡張をダウンロード」をクリックし、開いたページから最新版の拡張アーカイブをダウンロードして、削除しないフォルダーに展開してください。").into(),
                tr("在 Chrome 地址栏打开 `chrome://extensions`，开启右上角「开发者模式」，点击「加载已解压的扩展程序」，选择解压后的文件夹（里面应有 manifest.json）。", "Open `chrome://extensions` in Chrome, turn on \"Developer mode\" at the top right, click \"Load unpacked\", and select the extracted folder (it should contain manifest.json).", "Chrome のアドレスバーで `chrome://extensions` を開き、右上の「デベロッパー モード」を有効にし、「パッケージ化されていない拡張機能を読み込む」をクリックして、展開したフォルダー（manifest.json が入っているはず）を選択してください。").into(),
                tr("安装本地桥接服务（需要 Node.js 20 或更高版本）：在终端执行下方命令。", "Install the local bridge service (requires Node.js 20 or later): run the command below in a terminal.", "ローカル ブリッジ サービスをインストールします（Node.js 20 以上が必要）：下のコマンドをターミナルで実行してください。").into(),
                tr("如果使用 pnpm 安装或桥接服务没有注册成功，再执行 `mcp-chrome-bridge register`；安装完成后保持 Chrome 打开。", "If you installed with pnpm or the bridge did not register, also run `mcp-chrome-bridge register`; keep Chrome open after installation.", "pnpm でインストールした場合やブリッジの登録に失敗した場合は、`mcp-chrome-bridge register` も実行してください。インストール後は Chrome を開いたままにしてください。").into(),
                tr("回到此面板点击「重新检测」；如果仍显示失败，点击「重新加载配置」让 OpenCode 重新连接。", "Return to this panel and click \"Re-check\"; if it still shows failed, click \"Reload configuration\" to let OpenCode reconnect.", "このパネルに戻って「再チェック」をクリックしてください。それでも失敗と表示される場合は「設定を再読み込み」をクリックして OpenCode に再接続させてください。").into(),
            ];
            r.actions = vec![
                action("open-chrome-download", tr("下载 Chrome 扩展", "Download Chrome extension", "Chrome 拡張をダウンロード"), "primary"),
                action("recheck", tr("重新检测", "Re-check", "再チェック"), "primary"),
                action("open-chrome-docs", tr("查看 Chrome MCP 文档", "Open Chrome MCP docs", "Chrome MCP ドキュメントを見る"), "secondary"),
                action("reload", tr("重新加载配置", "Reload configuration", "設定を再読み込み"), "secondary"),
                action("search", tr("搜索解决方法", "Search for solutions", "解決方法を検索"), "secondary"),
            ];
            r.command = Some("npm install -g mcp-chrome-bridge".into());
            r.timeout_note = Some(
                tr("重新加载后仍未连接。请确认 Chrome 已打开、扩展已加载，并且已执行 `npm install -g mcp-chrome-bridge` 安装桥接服务。", "Still not connected after reloading. Make sure Chrome is open, the extension is loaded, and the bridge is installed with `npm install -g mcp-chrome-bridge`.", "再読み込み後も接続されていません。Chrome が開いていて拡張が読み込まれ、`npm install -g mcp-chrome-bridge` でブリッジがインストールされていることを確認してください。")
                    .into(),
            );
        }
        _ => {
            r.title = tr("无法连接到该 MCP 服务器", "Cannot connect to this MCP server", "この MCP サーバーに接続できません").into();
            r.summary = tf!("{server} 当前未连接：{detail}。", "{server} is currently not connected: {detail}.", "{server} は現在接続されていません：{detail}。");
            r.steps = vec![
                tr("打开 OpenCode 配置，检查该服务器的 `type`、`url` 或 `command` 是否填写正确，并且 `enabled` 不为 `false`。", "Open the OpenCode configuration and check that this server's `type`, `url`, or `command` is correct and `enabled` is not `false`.", "OpenCode の設定を開き、このサーバーの `type`、`url`、または `command` が正しく、`enabled` が `false` でないことを確認してください。").into(),
                tr("已尝试自动重新加载配置；如果仍未连接，点击「重新加载配置」或「重启后台服务」。", "Automatic configuration reload was attempted; if still not connected, click \"Reload configuration\" or \"Restart background service\".", "設定の自動再読み込みを試みました。まだ接続されない場合は「設定を再読み込み」または「バックグラウンド サービスを再起動」をクリックしてください。").into(),
                tr("如果问题仍然存在，点击「搜索解决方法」查看该错误的常见处理方式。", "If the problem persists, click \"Search for solutions\" to see common ways to handle this error.", "問題が続く場合は「解決方法を検索」をクリックし、このエラーの一般的な対処方法を確認してください。").into(),
            ];
            r.actions = vec![
                action("reload", tr("重新加载配置", "Reload configuration", "設定を再読み込み"), "primary"),
                action("restart-service", tr("重启后台服务", "Restart background service", "バックグラウンド サービスを再起動"), "secondary"),
                action("recheck", tr("重新检测", "Re-check", "再チェック"), "secondary"),
                action("open-docs", tr("查看 MCP 文档", "Open MCP docs", "MCP ドキュメントを見る"), "secondary"),
                action("search", tr("搜索解决方法", "Search for solutions", "解決方法を検索"), "secondary"),
            ];
            r.timeout_note = Some(
                tr("重新加载后仍未连接。请检查配置和错误详情，必要时点击「重启后台服务」或搜索该错误的解决方法。", "Still not connected after reloading. Check the configuration and error details; if needed, click \"Restart background service\" or search for this error.", "再読み込み後も接続されていません。設定とエラーの詳細を確認し、必要なら「バックグラウンド サービスを再起動」をクリックするか、このエラーの解決方法を検索してください。")
                    .into(),
            );
        }
    }
    r
}

fn output_failure(output: &ProcessOutput) -> String {
    let stdout = clean_output(&output.stdout);
    let stderr = clean_output(&output.stderr);
    let detail = if !stderr.trim().is_empty() {
        stderr.trim()
    } else if !stdout.trim().is_empty() {
        stdout.trim()
    } else {
        ""
    };
    if detail.is_empty() {
        tf!("退出码 {:?}", "Exit code {:?}", "終了コード {:?}", output.status)
    } else {
        truncate(detail, 300)
    }
}

/// Runs `opencode reload` so the background service re-reads MCP configs and
/// reconnects. Returns a short failure message on error.
///
/// OpenCode v1 has no `reload` command; the caller is told to restart the
/// session instead of getting a CLI error.
fn reload_opencode(ctx: &Invocation) -> Result<(), String> {
    if detect_cli(ctx).kind == CliKind::V1 {
        return Err(tr(
            "OpenCode v1 没有 `opencode reload`；请重启 OpenCode 会话（或重新运行 `opencode serve`）后重新检测。",
            "OpenCode v1 has no `opencode reload`; restart your OpenCode session (or run `opencode serve` again), then re-check.",
            "OpenCode v1 には `opencode reload` がありません。OpenCode セッションを再起動する（または `opencode serve` を再実行する）か、再チェックをクリックしてください。",
        )
        .to_string());
    }
    match run_opencode(ctx, tr("重新加载 OpenCode 配置", "Reload OpenCode configuration", "OpenCode の設定を再読み込み"), &["reload"]) {
        Ok(output) if output.status == Some(0) => Ok(()),
        Ok(output) => Err(output_failure(&output)),
        Err(e) => Err(e.to_string()),
    }
}

fn restart_service(ctx: &Invocation) -> Result<(), String> {
    if detect_cli(ctx).kind == CliKind::V1 {
        return Err(tr(
            "OpenCode v1 没有 `opencode service restart`；请重启 OpenCode 会话，或运行 `opencode serve` 后重新检测。",
            "OpenCode v1 has no `opencode service restart`; restart your OpenCode session, or run `opencode serve`, then re-check.",
            "OpenCode v1 には `opencode service restart` がありません。OpenCode セッションを再起動するか `opencode serve` を実行してから、再チェックをクリックしてください。",
        )
        .to_string());
    }
    match run_opencode(ctx, tr("重启 OpenCode 后台服务", "Restart OpenCode background service", "OpenCode バックグラウンド サービスを再起動"), &["service", "restart"]) {
        Ok(output) if output.status == Some(0) => Ok(()),
        Ok(output) => Err(output_failure(&output)),
        Err(e) => Err(e.to_string()),
    }
}

/// Returns one of a fixed set of static search queries based only on a coarse
/// error category. Deliberately excludes server names, CLI error text, URLs,
/// environment variables and any other local configuration, so clicking search
/// cannot disclose private endpoint URLs or credentials to a third party.
fn fixed_search_query(snapshot: &Snapshot, server: &str) -> &'static str {
    let detail = snapshot
        .servers
        .iter()
        .find(|entry| entry.name == server)
        .map(|entry| entry.detail.to_ascii_lowercase())
        .unwrap_or_default();
    if detail.contains("econnrefused")
        || detail.contains("unable to connect")
        || detail.contains("failed to fetch")
        || detail.contains("network")
    {
        "opencode mcp server connection refused troubleshooting"
    } else if detail.contains("401")
        || detail.contains("403")
        || detail.contains("unauthorized")
        || detail.contains("token")
        || detail.contains("oauth")
        || detail.contains("authentication")
    {
        "opencode mcp server authentication token troubleshooting"
    } else if detail.contains("version negotiation")
        || detail.contains("http")
        || detail.contains("bad request")
    {
        "opencode mcp server http error troubleshooting"
    } else if detail.contains("enoent")
        || detail.contains("not found")
        || detail.contains("command")
    {
        "opencode mcp local command not found troubleshooting"
    } else {
        "opencode mcp server setup troubleshooting"
    }
}

fn percent_encode(text: &str) -> String {
    let mut out = String::new();
    for byte in text.as_bytes() {
        let byte = *byte;
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(byte as char);
        } else if byte == b' ' {
            out.push_str("%20");
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

fn action_result(
    server: &str,
    action: &str,
    ok: bool,
    message: impl Into<String>,
    wait_seconds: Option<u32>,
) -> ActionResult {
    ActionResult {
        kind: "action-result",
        server: server.to_string(),
        action: action.to_string(),
        ok,
        message: message.into(),
        wait_seconds,
        tone: if !ok {
            "err"
        } else if wait_seconds.is_some() {
            "info"
        } else {
            "ok"
        },
    }
}

/// Handles `{"type":"fix","server":...}`: checks the fresh status, diagnoses
/// the server and tries a safe recovery step when possible.
fn handle_fix(server: &str, ctx: &Invocation) -> (Snapshot, Remediation) {
    let cli = detect_cli(ctx);
    let snapshot = collect_snapshot(ctx);
    if !snapshot.ok {
        let mut rem = Remediation::new(server, "generic");
        rem.status = "failed";
        rem.title = tr("无法读取 MCP 状态", "Cannot read MCP status", "MCP の状態を読み取れません").into();
        rem.summary = snapshot
            .error
            .clone()
            .unwrap_or_else(|| tr("读取 MCP 状态失败，暂时无法诊断。", "Reading MCP status failed; diagnosis is unavailable for now.", "MCP の状態の読み取りに失敗しました。現在は診断できません。").into());
        rem.steps = vec![
            tr("先按上方提示解决读取状态的问题（例如授予权限或检查 opencode），然后点击「重新检测」。", "First resolve the status reading problem shown above (e.g. grant permission or check opencode), then click \"Re-check\".", "まず上の案内に従って状態読み取りの問題を解決し（権限の付与や opencode の確認など）、「再チェック」をクリックしてください。").into(),
        ];
        rem.actions = vec![
            action("recheck", tr("重新检测", "Re-check", "再チェック"), "primary"),
            action("open-permissions", tr("打开权限设置", "Open permission settings", "権限設定を開く"), "secondary"),
        ];
        rem.note = snapshot.hint.clone();
        return (snapshot, rem);
    }

    let Some(entry) = snapshot
        .servers
        .iter()
        .find(|entry| entry.name == server)
        .cloned()
    else {
        let mut rem = Remediation::new(server, "generic");
        rem.title = tr("未找到该 MCP 服务器", "MCP server not found", "MCP サーバーが見つかりません").into();
        rem.summary = tf!("当前 `opencode mcp list` 的输出中没有名为 {server} 的服务器。", "The current `opencode mcp list` output has no server named {server}.", "現在の `opencode mcp list` の出力に {server} という名前のサーバーはありません。");
        rem.steps = vec![
            tr("确认服务器名称拼写与 OpenCode 配置中的名称完全一致。", "Make sure the server name matches the name in the OpenCode configuration exactly.", "サーバー名が OpenCode の設定内の名前と完全に一致することを確認してください。").into(),
            tr("如果刚刚修改过配置，点击「重新加载配置」后再检测。", "If you just changed the configuration, click \"Reload configuration\" and then check again.", "設定を変更したばかりの場合は、「設定を再読み込み」をクリックしてから再度確認してください。").into(),
        ];
        rem.actions = vec![
            action("reload", tr("重新加载配置", "Reload configuration", "設定を再読み込み"), "primary"),
            action("recheck", tr("重新检测", "Re-check", "再チェック"), "secondary"),
            action("open-docs", tr("查看 MCP 文档", "Open MCP docs", "MCP ドキュメントを見る"), "secondary"),
        ];
        rem.timeout_note = Some(tr("重新加载后仍未找到该服务器。请检查 OpenCode 配置中的服务器名称和层级（mcp.servers）。", "The server is still not found after reloading. Check the server name and nesting (mcp.servers) in the OpenCode configuration.", "再読み込み後もこのサーバーは見つかりません。OpenCode の設定でサーバー名と階層（mcp.servers）を確認してください。").into());
        return (snapshot, rem);
    };

    if entry.state == "connected" {
        let mut rem = Remediation::new(server, "connected");
        rem.status = "connected";
        rem.title = tr("已连接", "Connected", "接続済み").into();
        rem.summary = tf!("{server} 已成功连接，无需修复。", "{server} is connected successfully; no fix is needed.", "{server} は正常に接続されています。修復は不要です。");
        return (snapshot, rem);
    }

    if entry.state == "pending" {
        let mut rem = Remediation::new(server, "pending");
        rem.status = "waiting";
        rem.title = tr("正在连接…", "Connecting…", "接続中…").into();
        rem.summary = tf!("{server} 正在连接中，稍等片刻，状态会自动更新。", "{server} is connecting; wait a moment and the status updates automatically.", "{server} は接続中です。少し待つと状態が自動で更新されます。");
        rem.note = Some(tr("OpenCode 正在尝试连接该服务器。", "OpenCode is trying to connect to this server.", "OpenCode がこのサーバーへの接続を試みています。").into());
        rem.timeout_note = Some(
            tr("仍在连接中。如果长时间没有变为已连接，请检查 OpenCode 后台服务，或点击「重新检测」。", "Still connecting. If it does not become connected for a long time, check the OpenCode background service or click \"Re-check\".", "まだ接続中です。長時間接続済みにならない場合は、OpenCode バックグラウンド サービスを確認するか「再チェック」をクリックしてください。").into(),
        );
        rem.wait_seconds = Some(8);
        rem.actions = vec![action("recheck", tr("重新检测", "Re-check", "再チェック"), "secondary")];
        return (snapshot, rem);
    }

    // failed / auth / disabled / unknown
    let configs = collect_configs(ctx);
    let cfg = configs.into_iter().find(|c| c.name == server);
    let category = classify_failure(&entry, cfg.as_ref());
    let mut rem = build_remediation(server, &entry, cfg.as_ref(), category);

    // Safe automatic recovery attempts.
    match category {
        "oauth" => {
            // `opencode mcp auth` exists on v1 and v2 alike.
            let args = vec!["mcp".to_string(), "auth".to_string(), server.to_string()];
            let title = tf!("MCP 认证 - {server}", "MCP auth - {server}", "MCP 認証 - {server}");
            match host::open_terminal(&title, PROGRAM, &args) {
                Ok(()) => {
                    rem.status = "waiting";
                    rem.wait_seconds = Some(180);
                    rem.note = Some(if shell_display_safe(server) {
                        tf!("已在集成终端启动 `opencode mcp auth {server}`。请在终端中完成浏览器授权；授权成功后此面板会自动变为「已连接」。", "Started `opencode mcp auth {server}` in the integrated terminal. Complete browser authorization in the terminal; once it succeeds this panel becomes \"Connected\" automatically.", "統合ターミナルで `opencode mcp auth {server}` を起動しました。ターミナルでブラウザー認証を完了してください。成功するとこのパネルは自動で「接続済み」になります。")
                    } else {
                        tr("已在集成终端启动认证命令（服务器名作为单个参数传递）。请在终端中完成浏览器授权；授权成功后此面板会自动变为「已连接」。", "Started the auth command in the integrated terminal (the server name is passed as a single argument). Complete browser authorization in the terminal; once it succeeds this panel becomes \"Connected\" automatically.", "統合ターミナルで認証コマンドを起動しました（サーバー名は 1 つの引数として渡されます）。ターミナルでブラウザー認証を完了してください。成功するとこのパネルは自動で「接続済み」になります。").into()
                    });
                }
                Err(e) => {
                    rem.note = Some(if shell_display_safe(server) {
                        tf!("无法自动打开集成终端（{e}）。请在 OpenCode 终端手动运行 `opencode mcp auth {server}`，完成后点击「重新检测」。", "Could not open the integrated terminal automatically ({e}). Run `opencode mcp auth {server}` manually in the OpenCode terminal, then click \"Re-check\".", "統合ターミナルを自動で開けませんでした（{e}）。OpenCode ターミナルで `opencode mcp auth {server}` を手動実行し、完了後に「再チェック」をクリックしてください。")
                    } else {
                        tf!("无法自动打开集成终端（{e}）。服务器名包含 shell 特殊字符，不提供可手动输入的命令文本；请恢复终端后点击「重新认证」重试。", "Could not open the integrated terminal automatically ({e}). The server name contains shell-special characters and no command text to run manually is shown; restore the terminal and click \"Re-authenticate\" to retry.", "統合ターミナルを自動で開けませんでした（{e}）。サーバー名にシェルの特殊文字が含まれるため、手動実行用のコマンドテキストは提示しません。ターミナルを復旧してから「再認証」をクリックして再試行してください。")
                    });
                }
            }
        }
        "token" | "http-error" | "generic" => {
            if cli.kind == CliKind::V1 {
                // v1 has no `opencode reload`; do not pretend it ran.
                rem.note = Some(tr(
                    "OpenCode v1 没有 `opencode reload`；修改配置后请重启 OpenCode 会话（或重新运行 `opencode serve`），然后点击「重新检测」。",
                    "OpenCode v1 has no `opencode reload`; after changing the configuration, restart your OpenCode session (or run `opencode serve` again), then click \"Re-check\".",
                    "OpenCode v1 には `opencode reload` がありません。設定を変更したら OpenCode セッションを再起動する（または `opencode serve` を再実行する）、「再チェック」をクリックしてください。",
                ).into());
            } else {
                match reload_opencode(ctx) {
                    Ok(()) => {
                        rem.status = "waiting";
                        rem.wait_seconds = Some(15);
                        rem.note =
                            Some(tr("已自动重新加载 OpenCode 配置，正在等待状态更新…（通常几秒内完成）", "Reloaded the OpenCode configuration automatically; waiting for the status update… (usually takes a few seconds)", "OpenCode の設定を自動で再読み込みしました。状態の更新を待っています…（通常数秒で完了）").into());
                    }
                    Err(message) => {
                        rem.note = Some(tf!("自动重新加载失败：{message}。请按下方步骤处理后重试。", "Automatic reload failed: {message}. Follow the steps below, then try again.", "自動再読み込みに失敗しました：{message}。下の手順で対処してから再試行してください。"));
                        if let Some(first) = rem.actions.first_mut() {
                            if first.id == "reload" {
                                first.label = tr("重试重新加载", "Retry reload", "再読み込みを再試行").into();
                            }
                        }
                    }
                }
            }
        }
        _ => {}
    }

    // v1 has no `service`/`reload` commands: swap v2-only actions and wording
    // for v1-appropriate guidance instead of dead ends.
    if cli.kind == CliKind::V1 {
        adapt_remediation_for_v1(&mut rem);
    }

    (snapshot, rem)
}

/// Rewrites a remediation plan for OpenCode v1, which has neither
/// `opencode service` nor `opencode reload`: drop the v2-only actions and
/// replace service-restart wording with restart-the-session guidance.
fn adapt_remediation_for_v1(rem: &mut Remediation) {
    let mentions_service = |text: &str| {
        text.contains("重启后台服务")
            || text.contains("Restart background service")
            || text.contains("バックグラウンド サービスを再起動")
            || text.contains("重启 OpenCode 后台服务")
            || text.contains("Restart OpenCode background service")
            || text.contains("OpenCode バックグラウンド サービスを再起動")
    };
    rem.steps.retain(|step| !mentions_service(step));
    rem.steps.push(tr(
        "OpenCode v1 没有后台服务命令：修改配置后重启 OpenCode 会话（或重新运行 `opencode serve`）即可生效。",
        "OpenCode v1 has no background service commands: restart your OpenCode session (or run `opencode serve` again) after changing the configuration.",
        "OpenCode v1 にはバックグラウンド サービスのコマンドがありません：設定変更後は OpenCode セッションを再起動する（または `opencode serve` を再実行する）と反映されます。",
    ).into());
    if let Some(note) = &rem.timeout_note {
        if mentions_service(note) {
            rem.timeout_note = Some(tr(
                "仍未连接。请确认配置已保存并重启 OpenCode 会话（v1 没有后台服务命令），然后点击「重新检测」。",
                "Still not connected. Make sure the configuration is saved and restart your OpenCode session (v1 has no background service commands), then click \"Re-check\".",
                "まだ接続されていません。設定が保存され、OpenCode セッションが再起動されていることを確認し（v1 にはバックグラウンド サービスのコマンドがありません）、「再チェック」をクリックしてください。",
            ).into());
        }
    }
    rem.actions
        .retain(|a| a.id != "restart-service" && a.id != "reload");
    if !rem.actions.is_empty() && rem.actions.iter().all(|a| a.style != "primary") {
        rem.actions[0].style = "primary";
    }
}

/// Executes one remediation action. Returns an optional fresh snapshot to
/// publish before the action result.
fn handle_fix_action(
    server: &str,
    action_id: &str,
    ctx: &Invocation,
) -> (Option<Snapshot>, ActionResult) {
    match action_id {
        "auth-terminal" => {
            let args = vec!["mcp".to_string(), "auth".to_string(), server.to_string()];
            let title = tf!("MCP 认证 - {server}", "MCP auth - {server}", "MCP 認証 - {server}");
            match host::open_terminal(&title, PROGRAM, &args) {
                Ok(()) => (
                    None,
                    action_result(
                        server,
                        action_id,
                        true,
                        if shell_display_safe(server) {
                            tf!("已在集成终端启动 `opencode mcp auth {server}`，请在终端中完成授权；授权成功后面板会自动变为「已连接」。", "Started `opencode mcp auth {server}` in the integrated terminal; complete authorization there. Once it succeeds the panel becomes \"Connected\" automatically.", "統合ターミナルで `opencode mcp auth {server}` を起動しました。ターミナルで認証を完了してください。成功するとパネルは自動で「接続済み」になります。")
                        } else {
                            tr("已在集成终端启动认证命令（服务器名作为单个参数传递），请在终端中完成授权；授权成功后面板会自动变为「已连接」。", "Started the auth command in the integrated terminal (the server name is passed as a single argument); complete authorization there. Once it succeeds the panel becomes \"Connected\" automatically.", "統合ターミナルで認証コマンドを起動しました（サーバー名は 1 つの引数として渡されます）。ターミナルで認証を完了してください。成功するとパネルは自動で「接続済み」になります。").into()
                        },
                        Some(180),
                    ),
                ),
                Err(e) => (
                    None,
                    action_result(
                        server,
                        action_id,
                        false,
                        if shell_display_safe(server) {
                            tf!("无法打开集成终端：{e}。请在终端手动运行 `opencode mcp auth {server}`。", "Could not open the integrated terminal: {e}. Run `opencode mcp auth {server}` manually in a terminal.", "統合ターミナルを開けませんでした：{e}。ターミナルで `opencode mcp auth {server}` を手動実行してください。")
                        } else {
                            tf!("无法打开集成终端：{e}。服务器名包含 shell 特殊字符，不提供可手动输入的命令文本；请恢复终端后重试。", "Could not open the integrated terminal: {e}. The server name contains shell-special characters and no command text to run manually is shown; restore the terminal and try again.", "統合ターミナルを開けませんでした：{e}。サーバー名にシェルの特殊文字が含まれるため、手動実行用のコマンドテキストは表示しません。ターミナルを復旧してから再試行してください。")
                        },
                        None,
                    ),
                ),
            }
        }
        "reload" => match reload_opencode(ctx) {
            Ok(()) => (
                None,
                action_result(
                    server,
                    action_id,
                    true,
                    tr("已重新加载 OpenCode 配置，正在等待状态更新…", "Reloaded the OpenCode configuration; waiting for the status update…", "OpenCode の設定を再読み込みしました。状態の更新を待っています…"),
                    Some(15),
                ),
            ),
            Err(message) => (
                None,
                action_result(server, action_id, false, tf!("重新加载失败：{message}", "Reload failed: {message}", "再読み込みに失敗しました：{message}"), None),
            ),
        },
        "restart-service" => match restart_service(ctx) {
            Ok(()) => (
                None,
                action_result(
                    server,
                    action_id,
                    true,
                    tr("已重启 OpenCode 后台服务，正在等待状态更新…", "Restarted the OpenCode background service; waiting for the status update…", "OpenCode バックグラウンド サービスを再起動しました。状態の更新を待っています…"),
                    Some(20),
                ),
            ),
            Err(message) => (
                None,
                action_result(
                    server,
                    action_id,
                    false,
                    tf!("重启后台服务失败：{message}", "Failed to restart the background service: {message}", "バックグラウンド サービスの再起動に失敗しました：{message}"),
                    None,
                ),
            ),
        },
        "open-docs" => match host::open_url(OPENCODE_DOCS_URL) {
            Ok(()) => (
                None,
                action_result(server, action_id, true, tr("已在浏览器打开 OpenCode MCP 文档。", "Opened the OpenCode MCP docs in your browser.", "ブラウザーで OpenCode MCP ドキュメントを開きました。"), None),
            ),
            Err(e) => (
                None,
                action_result(
                    server,
                    action_id,
                    false,
                    tf!("无法打开浏览器：{e}。文档地址：{OPENCODE_DOCS_URL}", "Could not open the browser: {e}. Docs URL: {OPENCODE_DOCS_URL}", "ブラウザーを開けませんでした：{e}。ドキュメントの URL：{OPENCODE_DOCS_URL}"),
                    None,
                ),
            ),
        },
        "open-chrome-docs" => match host::open_url(CHROME_DOCS_URL) {
            Ok(()) => (
                None,
                action_result(server, action_id, true, tr("已在浏览器打开 Chrome MCP 文档。", "Opened the Chrome MCP docs in your browser.", "ブラウザーで Chrome MCP ドキュメントを開きました。"), None),
            ),
            Err(e) => (
                None,
                action_result(
                    server,
                    action_id,
                    false,
                    tf!("无法打开浏览器：{e}。文档地址：{CHROME_DOCS_URL}", "Could not open the browser: {e}. Docs URL: {CHROME_DOCS_URL}", "ブラウザーを開けませんでした：{e}。ドキュメントの URL：{CHROME_DOCS_URL}"),
                    None,
                ),
            ),
        },
        "open-chrome-download" => match host::open_url(CHROME_DOWNLOAD_URL) {
            Ok(()) => (
                None,
                action_result(
                    server,
                    action_id,
                    true,
                    tr("已在浏览器打开 Chrome 扩展下载页（GitHub Releases）。", "Opened the Chrome extension download page (GitHub Releases) in your browser.", "ブラウザーで Chrome 拡張のダウンロード ページ（GitHub Releases）を開きました。"),
                    None,
                ),
            ),
            Err(e) => (
                None,
                action_result(
                    server,
                    action_id,
                    false,
                    tf!("无法打开浏览器：{e}。下载地址：{CHROME_DOWNLOAD_URL}", "Could not open the browser: {e}. Download URL: {CHROME_DOWNLOAD_URL}", "ブラウザーを開けませんでした：{e}。ダウンロード URL：{CHROME_DOWNLOAD_URL}"),
                    None,
                ),
            ),
        },
        "search" => {
            // Privacy: never put local diagnostics (server names, CLI error text,
            // endpoint URLs, tokens) into an external search query. Use one of a
            // small set of fixed, category-based queries and disclose the exact
            // query and destination to the user before opening the browser.
            let snapshot = collect_snapshot(ctx);
            let query = fixed_search_query(&snapshot, server);
            let url = format!("{SEARCH_URL_BASE}{}", percent_encode(query));
            match host::open_url(&url) {
                Ok(()) => (
                    Some(snapshot),
                    action_result(
                        server,
                        action_id,
                        true,
                        tf!("即将在浏览器打开 Bing 搜索「{query}」。仅发送这条固定关键词，不包含服务器名称、错误详情、URL 或任何本地配置。", "Opening a Bing search for \"{query}\" in your browser. Only this fixed keyword is sent; no server names, error details, URLs, or local configuration are included.", "ブラウザーで Bing 検索「{query}」を開きます。送信するのはこの固定キーワードのみで、サーバー名、エラーの詳細、URL、ローカル設定は含みません。"),
                        None,
                    ),
                ),
                Err(e) => (
                    Some(snapshot),
                    action_result(
                        server,
                        action_id,
                        false,
                        tf!("无法打开浏览器：{e}。搜索地址：{url}", "Could not open the browser: {e}. Search URL: {url}", "ブラウザーを開けませんでした：{e}。検索 URL：{url}"),
                        None,
                    ),
                ),
            }
        }
        "connect" | "disconnect" => {
            let enabling = action_id == "connect";
            if detect_cli(ctx).kind == CliKind::V1 {
                (
                    None,
                    action_result(
                        server,
                        action_id,
                        false,
                        tr(
                            "OpenCode v1 不支持运行期临时连接/断开 MCP；请修改配置后重启 OpenCode 会话。",
                            "OpenCode v1 does not support runtime MCP connect/disconnect; edit the configuration and restart the OpenCode session.",
                            "OpenCode v1 は MCP の実行時接続/切断に対応していません。設定を変更して OpenCode セッションを再起動してください。",
                        ),
                        None,
                    ),
                )
            } else {
                let project_dir = ctx.project().and_then(|p| p.root().ok());
                let endpoint = if enabling { "connect" } else { "disconnect" };
                let base = format!(
                    "/api/experimental/mcp/{}/{}",
                    percent_encode(server),
                    endpoint
                );
                let path = api_path_with_location(&base, project_dir.as_deref());
                match api_post(ctx, &path) {
                    Ok(()) => {
                        let snapshot = collect_snapshot(ctx);
                        let message = if enabling {
                            tf!(
                                "已临时连接 {}（仅本次运行有效，重启或重新加载后恢复配置状态）。新建会话后可在「请求内容」确认。",
                                "Temporarily connected {} (this run only; restarting or reloading restores the configured state). Start a new session and check \"Request contents\" to confirm.",
                                "{} を一時的に接続しました（今回の実行中のみ有効で、再起動または再読み込みで設定状態に戻ります）。新しいセッションを開始し、「リクエスト内容」で確認できます。",
                                server
                            )
                        } else {
                            tf!(
                                "已临时断开 {}（仅本次运行有效，重启或重新加载后恢复配置状态）。已打开的会话可能仍保留旧指令，请新建会话并在「请求内容」中确认。",
                                "Temporarily disconnected {} (this run only; restarting or reloading restores the configured state). Already-open sessions may keep old instructions; start a new session and check \"Request contents\" to confirm.",
                                "{} を一時的に切断しました（今回の実行中のみ有効で、再起動または再読み込みで設定状態に戻ります）。開いているセッションには古い指示が残る場合があります。新しいセッションを開始し、「リクエスト内容」で確認してください。",
                                server
                            )
                        };
                        (Some(snapshot), action_result(server, action_id, true, message, None))
                    }
                    Err(reason) => (
                        None,
                        action_result(
                            server,
                            action_id,
                            false,
                            if enabling {
                                tf!(
                                    "临时连接 {} 失败：{}",
                                    "Temporary connect for {} failed: {}",
                                    "{} の一時接続に失敗しました：{}",
                                    server,
                                    reason
                                )
                            } else {
                                tf!(
                                    "临时断开 {} 失败：{}",
                                    "Temporary disconnect for {} failed: {}",
                                    "{} の一時切断に失敗しました：{}",
                                    server,
                                    reason
                                )
                            },
                            None,
                        ),
                    ),
                }
            }
        }
        "recheck" => {
            let snapshot = collect_snapshot(ctx);
            let message = if !snapshot.ok {
                tf!("重新检测失败：{}", "Re-check failed: {}", "再チェックに失敗しました：{}",
                    snapshot.error.clone().unwrap_or_default()
                )
            } else if snapshot
                .servers
                .iter()
                .any(|entry| entry.name == server && entry.state == "connected")
            {
                tf!("{server} 已连接成功！", "{server} connected successfully!", "{server} は接続に成功しました！")
            } else if let Some(entry) = snapshot.servers.iter().find(|entry| entry.name == server) {
                tf!("{server} 仍未连接：{}（{}）", "{server} is still not connected: {} ({})", "{server} はまだ接続されていません：{}（{}）",
                    truncate(&entry.detail, 140),
                    entry.state
                )
            } else {
                tf!("当前列表中没有找到 {server}。", "{server} was not found in the current list.", "現在のリストに {server} が見つかりません。")
            };
            let connected = snapshot.ok
                && snapshot
                    .servers
                    .iter()
                    .any(|entry| entry.name == server && entry.state == "connected");
            (
                Some(snapshot),
                {
                    let mut result = action_result(server, action_id, true, message, None);
                    if !connected {
                        result.tone = "warn";
                    }
                    result
                },
            )
        }
        "open-permissions" => match host::open_permissions() {
            Ok(()) => (
                None,
                action_result(server, action_id, true, tr("已打开插件权限设置。", "Opened the plugin permission settings.", "プラグインの権限設定を開きました。"), None),
            ),
            Err(e) => (
                None,
                action_result(server, action_id, false, tf!("无法打开权限设置：{e}", "Could not open permission settings: {e}", "権限設定を開けませんでした：{e}"), None),
            ),
        },
        other => (
            None,
            action_result(server, other, false, tf!("不支持的修复操作：{other}", "Unsupported fix action: {other}", "サポートされていない修復操作：{other}"), None),
        ),
    }
}

fn post_json<T: Serialize>(message: &T) {
    let json = serde_json::to_string(message).unwrap_or_else(|_| "{}".to_string());
    let _ = host::post_view_message(VIEW_ID, &json);
}

/// Whether `name` may be rendered as runnable shell text (the copyable
/// `opencode mcp auth <name>` command). Names come from OpenCode's MCP
/// configuration and can be project-supplied, so any name a shell would
/// split, expand, or chain (`&`, `|`, `;`, `$`, quotes, spaces, …) must not
/// appear as a runnable string: the user may paste it into cmd, PowerShell,
/// bash or sh, which disagree on quoting, so nothing is quoted here. The
/// automatic actions still pass the name to `opencode` as a single argument.
fn shell_display_safe(name: &str) -> bool {
    !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '/' | ':' | '@' | '+'))
}

/// The copyable auth command for `server`, if its name is safe to embed in
/// runnable shell text; `None` for shell-sensitive names (no command row, no
/// Copy button — the guided notes also avoid the runnable form then).
fn auth_command_text(server: &str) -> Option<String> {
    shell_display_safe(server).then(|| format!("opencode mcp auth {server}"))
}

/// Server names come from the page; keep them to a safe, short shape before
/// using them as CLI arguments or terminal titles.
fn clean_server_arg(value: &str) -> Option<String> {
    let value = value.trim();
    if value.is_empty() || value.chars().count() > 128 {
        return None;
    }
    if value.chars().any(|c| c.is_control()) {
        return None;
    }
    Some(value.to_string())
}

fn handle_message(text: &str, ctx: &Invocation) {
    let Ok(message) = serde_json::from_str::<Value>(text) else {
        return;
    };
    let kind = message
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if kind == "set-lang" {
        if let Some(next) = message.get("lang").and_then(Value::as_str).and_then(Lang::parse) {
            set_lang(next);
            let _ = host::storage::set(LANG_STORAGE_KEY, next.code());
            post_json(&collect_snapshot(ctx));
        }
        return;
    }
    apply_message_lang(&message);
    match kind {
        "hello" | "refresh" => post_json(&collect_snapshot(ctx)),
        "open-permissions" => {
            let _ = host::open_permissions();
        }
        "fix" => {
            let Some(server) = message
                .get("server")
                .and_then(Value::as_str)
                .and_then(clean_server_arg)
            else {
                return;
            };
            let (snapshot, remediation) = handle_fix(&server, ctx);
            post_json(&snapshot);
            post_json(&remediation);
        }
        "fix-action" => {
            let Some(server) = message
                .get("server")
                .and_then(Value::as_str)
                .and_then(clean_server_arg)
            else {
                return;
            };
            let Some(action_id) = message
                .get("action")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|id| !id.is_empty())
            else {
                return;
            };
            let (snapshot, result) = handle_fix_action(&server, action_id, ctx);
            if let Some(snapshot) = snapshot {
                post_json(&snapshot);
            }
            post_json(&result);
        }
        _ => {}
    }
}

fn permission_hint() -> String {
    tr("请在 设置 → 插件 → MCP Status 的「权限」中允许运行 opencode（process:opencode），然后点击刷新。\n如果运行仍然失败，请在同一页面为 opencode 选择可执行文件：\nC:\\Program Files\\nodejs\\node_modules\\@opencode\\cli\\bin\\opencode.exe", "Allow running opencode (process:opencode) in Settings → Plugins → MCP Status → Permissions, then click Refresh.\nIf it still fails, choose the opencode executable on the same page:\nC:\\Program Files\\nodejs\\node_modules\\@opencode\\cli\\bin\\opencode.exe", "設定 → プラグイン → MCP Status の「権限」で opencode（process:opencode）の実行を許可してから、更新をクリックしてください。\nそれでも失敗する場合は、同じページで opencode 実行ファイルを選択してください：\nC:\\Program Files\\nodejs\\node_modules\\@opencode\\cli\\bin\\opencode.exe").to_string()
}

fn command_hint() -> String {
    tr("请在终端运行 `opencode mcp list` 检查 OpenCode 的 MCP 配置和网络是否正常，然后点击刷新。", "Run `opencode mcp list` in a terminal to check OpenCode's MCP configuration and network, then click Refresh.", "ターミナルで `opencode mcp list` を実行し、OpenCode の MCP 設定とネットワークが正常か確認してから、更新をクリックしてください。").to_string()
}

fn run_error(e: Error) -> (String, String) {
    match e {
        Error::Denied(cap) => (
            tf!("权限被拒绝：{cap}", "Permission denied: {cap}", "権限が拒否されました：{cap}"),
            permission_hint(),
        ),
        Error::NotFound(message) => (
            tf!("找不到 opencode 可执行文件：{message}", "opencode executable not found: {message}", "opencode 実行ファイルが見つかりません：{message}"),
            tr("请在 设置 → 插件 → MCP Status 中为 process:opencode 选择 opencode 可执行文件（通常是 node_modules\\@opencode\\cli\\bin\\opencode.exe），然后点击刷新。", "Choose the opencode executable for process:opencode in Settings → Plugins → MCP Status (usually node_modules\\@opencode\\cli\\bin\\opencode.exe), then click Refresh.", "設定 → プラグイン → MCP Status で process:opencode 用の opencode 実行ファイル（通常は node_modules\\@opencode\\cli\\bin\\opencode.exe）を選択してから、更新をクリックしてください。").to_string(),
        ),
        other => (
            tf!("运行 opencode mcp list 失败：{other}", "Failed to run opencode mcp list: {other}", "opencode mcp list の実行に失敗しました：{other}"),
            permission_hint(),
        ),
    }
}

fn clean_output(text: &str) -> String {
    strip_ansi(text).replace("\r\n", "\n").replace('\r', "\n")
}

/// Removes CSI escape sequences (colors, cursor movement) from terminal text.
fn strip_ansi(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            if chars.peek() == Some(&'[') {
                chars.next();
                // CSI: parameter bytes 0x30-0x3f, intermediate 0x20-0x2f,
                // then a final byte 0x40-0x7e.
                for next in chars.by_ref() {
                    if ('\u{40}'..='\u{7e}').contains(&next) {
                        break;
                    }
                }
            } else if chars.peek() == Some(&']') {
                chars.next();
                // OSC: terminated by BEL or ST (ESC \).
                while let Some(next) = chars.next() {
                    if next == '\u{07}' {
                        break;
                    }
                    if next == '\u{1b}' {
                        if chars.peek() == Some(&'\\') {
                            chars.next();
                        }
                        break;
                    }
                }
            }
            continue;
        }
        if c == '\u{08}' {
            // Backspace: remove the previous character, if any.
            out.pop();
            continue;
        }
        out.push(c);
    }
    out
}

/// Recognizable status words from `opencode mcp list` lines. A real status
/// line always carries either a glyph (● ✓ ✗ ○ …) or one of these words.
fn has_status_keyword(lower: &str) -> bool {
    [
        "needs auth",
        "needs_auth",
        "needs login",
        "unauthorized",
        "authentication required",
        "oauth",
        "failed",
        "error",
        "not connected",
        "disconnected",
        "unhealthy",
        "disabled",
        "not enabled",
        "skipped",
        "connected",
        "ready",
        "running",
        "online",
        "pending",
        "connecting",
        "starting",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

/// Whether a parsed "name" can plausibly be an MCP server name. Rejects CLI
/// banner lines, URLs and summary lines so they cannot inflate the counts
/// (e.g. a `2 servers connected` summary or a wrapped endpoint URL).
fn looks_like_server_name(name: &str) -> bool {
    if name.is_empty() || name.len() > 100 {
        return false;
    }
    if name.contains("://") {
        return false;
    }
    let mut has_alnum = false;
    for c in name.chars() {
        if c.is_alphanumeric() {
            has_alnum = true;
        } else if !matches!(
            c,
            '_' | '-' | '.' | ':' | '@' | '/' | '~' | '(' | ')' | '[' | ']' | '&' | '+'
        ) {
            return false;
        }
    }
    if !has_alnum || name.chars().all(|c| c.is_ascii_digit()) {
        return false;
    }
    true
}

/// Whether `c` is a decorative glyph when leading a line: not alphanumeric,
/// not whitespace, and not a character that can legitimately start a server
/// name (`@scope/server`, `C:\path`, `-flag`, `1.2.3`, …).
fn is_glyph_char(c: char) -> bool {
    !c.is_alphanumeric()
        && !c.is_whitespace()
        && !matches!(c, '_' | '-' | '/' | '.' | '~' | '(' | '[' | '@')
}

/// Clack frame decoration (`╭` intro, `│` body, `╰` outro and other box
/// drawing): pure output chrome, never a server's state icon.
fn is_frame_glyph(c: char) -> bool {
    matches!(
        c,
        '╭' | '╮' | '╰' | '╯' | '│' | '┃' | '┌' | '┐' | '└' | '┘' | '├' | '┤' | '┬' | '┴' | '┼'
            | '─' | '═' | '║' | '|'
    )
}

/// Removes the leading run of clack frame glyphs opencode ≥1.18 prints before
/// every `mcp list` line, so the template's 4-space hint indent can be
/// measured behind the bar (`│      node …` → 6 spaces → continuation).
/// Status icons (`●`, `✓`, `✗`) are kept: [`parse_server_line`] reads the
/// state from the LAST one.
fn strip_frame_glyphs(line: &str) -> &str {
    let mut rest = line;
    while let Some(first) = rest.chars().next() {
        if !is_frame_glyph(first) {
            break;
        }
        rest = &rest[first.len_utf8()..];
    }
    rest
}

/// Whether a leftover fragment is the CLI's `N server(s)` outro (or a
/// `N servers …` summary): a leading number followed by the word "server".
fn is_summary_line(line: &str) -> bool {
    let first = line.split_whitespace().next().unwrap_or("");
    !first.is_empty()
        && first.chars().all(|c| c.is_ascii_digit())
        && line.to_ascii_lowercase().contains("server")
}

/// Parses the output of `opencode mcp list`.
///
/// Typical lines look like:
/// `● context7  connected`
/// `✗ chrome-mcp-server  failed: Version negotiation probe failed: ...`
/// Continuation lines (indented, e.g. ` (HTTP 400)`) belong to the previous
/// entry's detail.
fn parse_servers(stdout: &str) -> Vec<ServerEntry> {
    let mut entries: Vec<ServerEntry> = Vec::new();

    for raw_line in stdout.lines() {
        let trimmed_end = raw_line.trim_end();
        // opencode ≥1.18 (clack UI) frames every line (`╭`/`│`/`╰`) and
        // indents launch-command/hint lines with the template's 4 spaces
        // behind the bar; older CLIs indent continuations with 1 space.
        // Measure indentation after the frame, then treat any indent as a
        // continuation of the previous entry's detail.
        let content = strip_frame_glyphs(trimmed_end);
        if content.trim().is_empty() {
            continue;
        }
        if content.starts_with([' ', '\t']) {
            if let Some(last) = entries.last_mut() {
                let continuation = content.trim();
                if !continuation.is_empty() && !is_summary_line(continuation) {
                    if !last.detail.is_empty() {
                        last.detail.push(' ');
                    }
                    last.detail.push_str(continuation);
                }
            }
            continue;
        }

        if let Some(entry) = parse_server_line(content.trim()) {
            entries.push(entry);
        } else {
            let continuation = content.trim();
            // Glue unindented continuation fragments (for example a wrapped
            // URL) onto the entry they belong to, but never banner or summary
            // lines that carry their own status words (e.g. "2 servers
            // connected") — those must not leak into a server's detail.
            if !continuation.is_empty()
                && !has_status_keyword(&continuation.to_ascii_lowercase())
                && !is_summary_line(continuation)
            {
                if let Some(last) = entries.last_mut() {
                    if !last.detail.is_empty() {
                        last.detail.push(' ');
                    }
                    last.detail.push_str(continuation);
                }
            }
        }
    }

    entries
}

fn parse_server_line(line: &str) -> Option<ServerEntry> {
    if line.is_empty() {
        return None;
    }

    // Optional leading status glyph (●, ✓, ✗, ○, ? …).
    // Consume the leading glyph run: opencode ≥1.18 (clack UI) stacks the
    // status icon (`✓`, `✗`) on top of clack's log icon (`●`), while older
    // CLIs print a single state glyph. The LAST non-frame glyph is the state
    // icon; frame bars (`│`) are decoration and never encode state.
    let mut rest = line;
    let mut glyph = None;
    loop {
        let after_ws = rest.trim_start();
        let Some(first) = after_ws.chars().next() else {
            return None;
        };
        if !is_glyph_char(first) {
            rest = after_ws;
            break;
        }
        if !is_frame_glyph(first) {
            glyph = Some(first);
        }
        rest = &after_ws[first.len_utf8()..];
        if rest.trim_start().is_empty() {
            return None;
        }
    }
    let rest = rest.trim_start();
    if rest.is_empty() {
        return None;
    }

    // Split the server name from the status text. Prefer a run of two or more
    // spaces (the CLI pads columns), falling back to the first whitespace.
    let (name, detail) = split_name_detail(rest);
    if name.is_empty() {
        return None;
    }
    // Reject banner/summary/URL lines so they cannot inflate the server count.
    if !looks_like_server_name(name) {
        return None;
    }

    let detail = detail.trim().to_string();
    let lower = detail.to_ascii_lowercase();
    // A real status line always has a glyph or a recognizable status word;
    // anything else is CLI banner/summary noise, not a server entry.
    if glyph.is_none() && !has_status_keyword(&lower) {
        return None;
    }
    let has_word = |needle: &str| lower.contains(needle);

    // `connected (OAuth)`: opencode ≥1.18 annotates a working server that has
    // stored OAuth tokens with " (OAuth)" on the status line. The annotation
    // must not classify a connected server as needing authentication.
    let oauth_annotation = has_word("oauth") && has_word("connected");
    let state = if !oauth_annotation
        && (has_word("needs auth")
            || has_word("needs_auth")
            || has_word("needs login")
            || has_word("unauthorized")
            || has_word("authentication required")
            || has_word("oauth"))
    {
        "auth"
    } else if has_word("failed")
        || has_word("error")
        || has_word("not connected")
        || has_word("disconnected")
        || has_word("unhealthy")
        || matches!(glyph, Some('✗' | '✘' | '×' | '✕'))
    {
        "failed"
    } else if has_word("disabled")
        || has_word("not enabled")
        || has_word("skipped")
        || matches!(glyph, Some('○' | '◌'))
    {
        "disabled"
    } else if has_word("connected")
        || has_word("ready")
        || has_word("running")
        || has_word("online")
        || lower == "ok"
        || matches!(glyph, Some('●' | '✓' | '✔' | '√'))
    {
        "connected"
    } else if has_word("pending")
        || has_word("connecting")
        || has_word("starting")
        || matches!(glyph, Some('◐' | '…'))
    {
        "pending"
    } else {
        "unknown"
    };

    Some(ServerEntry { name: name.to_string(), state, detail })
}

fn split_name_detail(line: &str) -> (&str, &str) {
    // Find the first run of at least two spaces or a tab.
    let bytes = line.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b' ' || bytes[i] == b'\t' {
            let start = i;
            while i < bytes.len() && (bytes[i] == b' ' || bytes[i] == b'\t') {
                i += 1;
            }
            let run = &line[start..i];
            if run.len() >= 2 || run.contains('\t') {
                return (&line[..start], &line[i..]);
            }
        } else {
            i += 1;
        }
    }
    // Fall back to splitting at the first whitespace.
    if let Some(pos) = line.find(char::is_whitespace) {
        let (name, detail) = line.split_at(pos);
        (name, detail.trim_start())
    } else {
        (line, "")
    }
}

fn truncate(text: &str, max_chars: usize) -> String {
    let mut out: String = text.chars().take(max_chars).collect();
    if text.chars().count() > max_chars {
        out.push('…');
    }
    out
}

impl Plugin for McpStatusPlugin {
    fn activate(&mut self, _ctx: &Context) -> Result<(), Error> {
        Ok(())
    }

    fn run_command(
        &mut self,
        id: &str,
        _ctx: &Invocation,
        _arg: Option<&str>,
    ) -> Result<Option<String>, Error> {
        match id {
            "reveal" => {
                host::reveal_view(VIEW_ID)?;
                Ok(None)
            }
            "open-permissions" => {
                host::open_permissions()?;
                Ok(None)
            }
            "refresh" => {
                host::refresh_view(VIEW_ID);
                Ok(Some(tr("已请求刷新 MCP 状态", "Requested an MCP status refresh", "MCP 状態の更新を要求しました").into()))
            }
            _ => Err(Error::NotFound(format!("command {id}"))),
        }
    }
}

impl Views for McpStatusPlugin {
    fn render(
        &mut self,
        _view: &str,
        _viewport: Option<Viewport>,
        _ctx: &Invocation,
    ) -> Result<View, Error> {
        Ok(View::message(tr("正在读取 MCP 状态…", "Reading MCP status…", "MCP の状態を読み取り中…")))
    }

    fn handle(&mut self, view: &str, event: ViewEvent, ctx: &Invocation) -> Result<(), Error> {
        if view != VIEW_ID {
            return Ok(());
        }
        if let ViewEvent::Message(text) = event {
            handle_message(&text, ctx);
        }
        Ok(())
    }
}

register_plugin!(McpStatusPlugin, views);

#[cfg(test)]
mod tests {
    use super::*;

    fn names(entries: &[ServerEntry]) -> Vec<(&str, &str, &str)> {
        entries
            .iter()
            .map(|e| (e.name.as_str(), e.state, e.detail.as_str()))
            .collect()
    }

    #[test]
    fn parses_failed_entries_and_continuation_lines() {
        let output = "✗ chrome-mcp-server  failed: Version negotiation probe failed: ECONNREFUSED: Unable to connect.\n✗ github             failed: Error POSTing to endpoint: bad request: Authorization header is badly formatted\n (HTTP 400)\n";
        let entries = parse_servers(output);
        assert_eq!(
            names(&entries),
            vec![
                (
                    "chrome-mcp-server",
                    "failed",
                    "failed: Version negotiation probe failed: ECONNREFUSED: Unable to connect."
                ),
                (
                    "github",
                    "failed",
                    "failed: Error POSTing to endpoint: bad request: Authorization header is badly formatted (HTTP 400)"
                ),
            ]
        );
    }

    #[test]
    fn classifies_connected_and_other_states() {
        let output = "● context7  connected\n● gh_grep  running\n✗ broken  needs auth\n○ disabled  disabled\n? waiting  pending\n● plain\n";
        let entries = parse_servers(output);
        assert_eq!(
            entries
                .iter()
                .map(|e| (e.name.as_str(), e.state))
                .collect::<Vec<_>>(),
            vec![
                ("context7", "connected"),
                ("gh_grep", "connected"),
                ("broken", "auth"),
                ("disabled", "disabled"),
                ("waiting", "pending"),
                ("plain", "connected"),
            ]
        );
    }

    #[test]
    fn strips_ansi_and_handles_crlf() {
        let output = "\u{1b}[32m● context7\u{1b}[0m  connected\r\n\u{1b}[31m✗ github\u{1b}[0m  failed: bad\r\n";
        let cleaned = clean_output(output);
        assert!(!cleaned.contains('\u{1b}'));
        let entries = parse_servers(&cleaned);
        assert_eq!(
            names(&entries),
            vec![
                ("context7", "connected", "connected"),
                ("github", "failed", "failed: bad"),
            ]
        );
    }

    #[test]
    fn snapshot_counts_add_up() {
        let entries = parse_servers("● a  connected\n● b  connected\n✗ c  failed: no\n? d  wobble\n");
        let snap = Snapshot::from_servers(entries, None, Readiness::not_ready("x", "y"));
        assert_eq!((snap.total, snap.connected, snap.failed, snap.other), (4, 2, 1, 1));
    }

    #[test]
    fn ignores_blank_output() {
        assert!(parse_servers("\n  \n\r\n").is_empty());
    }

    fn info_probe() -> Value {
        serde_json::json!({
            "version": "2.4.3",
            "pid": 24492,
            "urls": ["http://127.0.0.1:28894"],
            "paths": { "tmp": "C:/tmp/opencode" }
        })
    }

    #[test]
    fn readiness_titles_follow_selected_language() {
        set_lang(Lang::En);
        let ready = readiness_from_probes(None, None, None, None, None, None, CliKind::Unknown);
        assert!(ready.title.contains("OpenCode service is not ready"), "{}", ready.title);
        set_lang(Lang::Ja);
        let ready = readiness_from_probes(None, None, None, None, None, None, CliKind::Unknown);
        assert!(ready.title.contains("準備できていません"), "{}", ready.title);
        set_lang(Lang::Zh);
        let ready = readiness_from_probes(None, None, None, None, None, None, CliKind::Unknown);
        assert!(ready.title.contains("服务未就绪"), "{}", ready.title);
    }

    #[test]
    fn readiness_is_not_ready_without_service() {
        let r = readiness_from_probes(None, None, None, None, None, None, CliKind::Unknown);
        assert_eq!(r.state, "not-ready");
        assert!(r.suggest_reload);
    }

    #[test]
    fn cli_kind_from_version_parses_major() {
        assert_eq!(cli_kind_from_version("1.18.30"), CliKind::V1);
        assert_eq!(cli_kind_from_version("2.4.3"), CliKind::V2);
        assert_eq!(cli_kind_from_version("2.4.3-beta.1"), CliKind::V2);
        assert_eq!(cli_kind_from_version("v2.0.0"), CliKind::V2);
        assert_eq!(cli_kind_from_version("opencode 3.0.0"), CliKind::Unknown);
        assert_eq!(cli_kind_from_version(""), CliKind::Unknown);
    }

    #[test]
    fn readiness_reports_missing_api_as_too_old_cli() {
        set_lang(Lang::Zh);
        let r = readiness_from_probes(
            None,
            None,
            None,
            None,
            None,
            Some("error: unknown command \"api\" for \"opencode\""),
            CliKind::Unknown,
        );
        assert_eq!(r.state, "not-ready");
        assert!(r.title.contains("版本过旧"), "{}", r.title);
        assert!(r.detail.contains("opencode upgrade"), "{}", r.detail);
        assert!(!r.suggest_reload);
        set_lang(Lang::En);
        let r = readiness_from_probes(None, None, None, None, None, None, CliKind::V1);
        assert!(r.title.contains("too old"), "{}", r.title);
        assert!(r.detail.contains("opencode upgrade"), "{}", r.detail);
        set_lang(Lang::Zh);
    }

    #[test]
    fn readiness_service_down_hint_avoids_dead_end_per_cli() {
        set_lang(Lang::En);
        let v2 = readiness_from_probes(None, None, None, None, None, None, CliKind::V2);
        assert!(v2.detail.contains("opencode service start"), "{}", v2.detail);
        assert!(v2.detail.contains("opencode service status"), "{}", v2.detail);
        let unknown = readiness_from_probes(None, None, None, None, None, None, CliKind::Unknown);
        assert!(unknown.detail.contains("opencode mcp list"), "{}", unknown.detail);
        set_lang(Lang::Zh);
    }

    #[test]
    fn parse_servers_rejects_noise_lines() {
        let output = "OpenCode 2.4.3\nhttps://127.0.0.1:4096/mcp\n2 servers connected\n● github  connected\n✗ chrome-mcp-server  failed: ECONNREFUSED\n";
        let entries = parse_servers(output);
        assert_eq!(
            names(&entries),
            vec![
                ("github", "connected", "connected"),
                ("chrome-mcp-server", "failed", "failed: ECONNREFUSED"),
            ]
        );
    }

    /// Server names come from arbitrary config keys: the reporter's list has
    /// `n&n-stg-rap` / `n&n-prd-rap`, which must not be rejected by the name
    /// heuristic.
    #[test]
    fn parse_servers_accepts_symbolic_server_names() {
        let entries = parse_servers("● ✓ n&n-stg-rap connected\n● gh_grep connected\n");
        assert_eq!(
            entries.iter().map(|e| e.name.as_str()).collect::<Vec<_>>(),
            vec!["n&n-stg-rap", "gh_grep"]
        );
    }

    /// Regression: opencode ≥1.18 (clack UI) frames every `mcp list` line
    /// (`╭` intro, `│` body, `╰` outro) and prints TWO icons on the status
    /// line (`●` clack icon + `✓`/`✗` status icon). Raw captured stdout of
    /// `opencode mcp list` on 1.18.30, ANSI escapes included: one connected
    /// local server, two failing servers. Before the fix every real server
    /// was dropped (its name parsed as `✓`) while bar-prefixed launch
    /// command/error lines turned into fake entries.
    #[test]
    fn parse_servers_handles_opencode_v1_18_clack_output() {
        let entries = parse_servers(&clean_output(include_str!(
            "testdata/opencode-v1.18.30-mcp-list.txt"
        )));
        assert_eq!(
            names(&entries),
            vec![
                (
                    "kibana-browser",
                    "connected",
                    "connected node C:\\Users\\85429\\AppData\\Local\\Temp\\oc-v118-test\\mini-mcp.js"
                ),
                (
                    "atlassian",
                    "failed",
                    "failed MCP error -32000: Connection closed cmd /c echo not-an-mcp-server"
                ),
                (
                    "n8n-stg-rap",
                    "failed",
                    "failed SSE error: Unable to connect. Is the computer able to access the url? http://127.0.0.1:9/mcp"
                ),
            ]
        );
    }

    #[test]
    fn merge_runtime_status_overrides_cli_and_appends_missing() {
        let cli_entries = parse_servers(
            "✗ github  failed: Error POSTing to endpoint (HTTP 400)\n⚠ old  needs authentication\n○ disabled-srv  disabled\n",
        );
        let mcp = serde_json::json!({
            "data": [
                {"name": "github", "status": {"status": "connected"}},
                {"name": "old", "status": {"status": "pending"}},
                {"name": "runtime-only", "status": {"status": "failed", "error": "boom"}}
            ]
        });
        let merged = merge_runtime_status(cli_entries, Some(&mcp));
        assert_eq!(
            names(&merged),
            vec![
                ("github", "connected", "connected"),
                ("old", "pending", "pending"),
                ("disabled-srv", "disabled", "disabled"),
                ("runtime-only", "failed", "boom"),
            ]
        );
        let snap = Snapshot::from_servers(merged, None, Readiness::not_ready("x", "y"));
        assert_eq!(snap.total, 4);
        assert_eq!(snap.connected, 1);
        assert_eq!(snap.failed, 1);
    }

    #[test]
    fn readiness_from_cli_list_ready_and_loading() {
        let servers = parse_servers("● github  connected\n✗ broken  failed: x\n");
        let r = readiness_from_cli_list(Some("1.18.30"), &servers);
        assert_eq!(r.state, "ready");
        assert_eq!(r.service_version.as_deref(), Some("1.18.30"));
        assert_eq!(r.failed_mcp, vec!["broken".to_string()]);
        assert!(!r.suggest_reload);

        let pending = parse_servers("◐ github  pending\n");
        let r = readiness_from_cli_list(Some("1.18.30"), &pending);
        assert_eq!(r.state, "loading");
        assert_eq!(r.pending_mcp, vec!["github".to_string()]);
    }

    #[test]
    fn readiness_is_loading_while_mcp_pending() {
        let config = serde_json::json!([{"type": "document"}]);
        let mcp = serde_json::json!({
            "data": [
                {"name": "github", "status": {"status": "pending"}},
                {"name": "chrome", "status": {"status": "failed", "error": "ECONNREFUSED"}}
            ]
        });
        let r = readiness_from_probes(Some(&info_probe()), Some(&config), Some(&mcp), None, None, None, CliKind::Unknown);
        assert_eq!(r.state, "loading");
        assert_eq!(r.pending_mcp, vec!["github"]);
        assert_eq!(r.failed_mcp, vec!["chrome"]);
    }

    #[test]
    fn readiness_is_ready_when_initialized() {
        let config = serde_json::json!([{"type": "document"}]);
        let mcp = serde_json::json!({
            "data": [
                {"name": "github", "status": {"status": "connected"}},
                {"name": "chrome", "status": {"status": "failed", "error": "ECONNREFUSED"}}
            ]
        });
        let active = serde_json::json!({"data": {}});
        let r = readiness_from_probes(
            Some(&info_probe()),
            Some(&config),
            Some(&mcp),
            Some(&active),
            Some("D:/work/ai/openIdea_pro1/untitled"),
            None,
            CliKind::Unknown,
        );
        assert_eq!(r.state, "ready");
        assert!(r.title.contains("READY"));
        assert_eq!(r.service_version.as_deref(), Some("2.4.3"));
        assert_eq!(r.failed_mcp, vec!["chrome"]);
    }

    #[test]
    fn readiness_is_busy_for_active_session_in_same_project() {
        let config = serde_json::json!([{"type": "document"}]);
        let mcp = serde_json::json!({"data": []});
        let active = serde_json::json!({
            "data": {
                "ses_1": {"location": {"directory": "D:\\work\\ai\\openIdea_pro1\\untitled"}}
            }
        });
        let r = readiness_from_probes(
            Some(&info_probe()),
            Some(&config),
            Some(&mcp),
            Some(&active),
            Some("D:/work/ai/openIdea_pro1/untitled"),
            None,
            CliKind::Unknown,
        );
        assert_eq!(r.state, "busy");
    }

    #[test]
    fn readiness_is_ready_for_active_session_in_another_project() {
        let config = serde_json::json!([{"type": "document"}]);
        let mcp = serde_json::json!({"data": []});
        let active = serde_json::json!({
            "data": {
                "ses_1": {
                    "type": "running",
                    "location": {"directory": "D:\\work\\nodejs\\edgetunnel"}
                }
            }
        });
        let r = readiness_from_probes(
            Some(&info_probe()),
            Some(&config),
            Some(&mcp),
            Some(&active),
            Some("D:/work/ai/openIdea_pro1/untitled"),
            None,
            CliKind::Unknown,
        );
        assert_eq!(r.state, "ready");
    }

    #[test]
    fn readiness_is_ready_when_active_session_directory_is_unknown() {
        let config = serde_json::json!([{"type": "document"}]);
        let mcp = serde_json::json!({"data": []});
        let active = serde_json::json!({
            "data": {"ses_1": {"type": "running"}}
        });
        let r = readiness_from_probes(
            Some(&info_probe()),
            Some(&config),
            Some(&mcp),
            Some(&active),
            Some("D:/work/ai/openIdea_pro1/untitled"),
            None,
            CliKind::Unknown,
        );
        assert_eq!(r.state, "ready");
    }

    #[test]
    fn active_session_ids_are_sanitized_before_lookup() {
        assert!(usable_active_session_id("ses_d3e7fbb13ffeaZsqd7ggcVAHSN"));
        assert!(!usable_active_session_id("ses_a/../other"));
        assert!(!usable_active_session_id("not-a-session"));
        assert!(!usable_active_session_id(""));
    }

    fn config(
        kind: &str,
        url: &str,
        command: &str,
        oauth: Option<bool>,
        auth_header: bool,
    ) -> ServerConfig {
        ServerConfig {
            name: "srv".to_string(),
            kind: kind.to_string(),
            url: url.to_string(),
            command: command.to_string(),
            oauth,
            enabled: None,
            header_keys: if auth_header {
                vec!["Authorization".to_string()]
            } else {
                Vec::new()
            },
            has_auth_header: auth_header,
            env_refs: Vec::new(),
            config_path: None,
        }
    }

    fn entry(name: &str, state: &'static str, detail: &str) -> ServerEntry {
        ServerEntry {
            name: name.to_string(),
            state,
            detail: detail.to_string(),
        }
    }

    #[test]
    fn parses_debug_config_documents_in_order_and_merges_overrides() {
        let text = r#"[
          {"type":"document","path":"C:\\Users\\me\\.config\\opencode\\opencode.json","info":{"mcp":{"servers":{
            "chrome-mcp-server":{"type":"local","command":["mcp-chrome-stdio"]},
            "github":{"type":"remote","url":"https://api.githubcopilot.com/mcp/","headers":{"Authorization":"***"},"oauth":false}
          }}}},
          {"type":"document","path":"C:\\Users\\me\\.config\\opencode\\opencode.jsonc","info":{"mcp":{"servers":{
            "chrome-mcp-server":{"type":"remote","url":"http://127.0.0.1:12306/mcp"}
          }}}},
          {"type":"directory","path":"C:\\Users\\me\\.config\\opencode"}
        ]"#;
        let configs = parse_config_servers(text);
        assert_eq!(configs.len(), 2);
        let chrome = configs
            .iter()
            .find(|c| c.name == "chrome-mcp-server")
            .unwrap();
        assert_eq!(chrome.kind, "remote");
        assert_eq!(chrome.url, "http://127.0.0.1:12306/mcp");
        assert_eq!(chrome.command, "", "old local command is dropped on transport change");
        assert!(
            chrome
                .config_path
                .as_deref()
                .unwrap()
                .ends_with("opencode.jsonc")
        );
        let github = configs.iter().find(|c| c.name == "github").unwrap();
        assert_eq!(github.kind, "remote");
        assert_eq!(github.oauth, Some(false));
        assert!(github.has_auth_header);
        assert_eq!(github.header_keys, vec!["Authorization".to_string()]);
    }

    #[test]
    fn parses_legacy_mcp_map_and_env_placeholders() {
        let text = r#"{"info":{"mcp":{
          "files":{"type":"local","command":["npx","-y","my server"],"environment":{"TOKEN":"{env:MY_TOKEN}"}}
        }}}"#;
        let configs = parse_config_servers(text);
        assert_eq!(configs.len(), 1);
        assert_eq!(configs[0].name, "files");
        assert_eq!(configs[0].kind, "local");
        assert_eq!(configs[0].command, "npx -y \"my server\"");
        assert_eq!(configs[0].env_refs, vec!["MY_TOKEN".to_string()]);
        assert!(parse_config_servers("not json").is_empty());
    }

    #[test]
    fn classifies_failure_categories() {
        let github = entry(
            "github",
            "failed",
            "failed: Error POSTing to endpoint: bad request: Authorization header is badly formatted (HTTP 400)",
        );
        let github_cfg = config(
            "remote",
            "https://api.githubcopilot.com/mcp/",
            "",
            Some(false),
            true,
        );
        assert_eq!(classify_failure(&github, Some(&github_cfg)), "token");

        let auth = entry("context7", "auth", "needs authentication");
        let auth_cfg = config("remote", "https://mcp.context7.com/mcp", "", None, false);
        assert_eq!(classify_failure(&auth, Some(&auth_cfg)), "oauth");
        assert_eq!(classify_failure(&auth, None), "oauth");

        let chrome = entry(
            "chrome-mcp-server",
            "failed",
            "failed: Version negotiation probe failed: ECONNREFUSED: Unable to connect.",
        );
        assert_eq!(classify_failure(&chrome, None), "chrome-mcp");
        let chrome_by_detail = entry(
            "browser-tools",
            "failed",
            "failed: connect ECONNREFUSED 127.0.0.1:12306",
        );
        assert_eq!(classify_failure(&chrome_by_detail, None), "chrome-mcp");

        let remote_cfg = config("remote", "https://api.example.com/mcp", "", None, false);
        let net = entry(
            "remote-api",
            "failed",
            "failed: fetch failed: getaddrinfo ENOTFOUND api.example.com",
        );
        assert_eq!(classify_failure(&net, Some(&remote_cfg)), "remote-unreachable");
        let http = entry(
            "remote-api",
            "failed",
            "failed: Error POSTing to endpoint: 502 Bad Gateway",
        );
        assert_eq!(classify_failure(&http, Some(&remote_cfg)), "http-error");

        let local_cfg = config("local", "", "npx -y example-mcp", None, false);
        let local_cmd = entry("local-srv", "failed", "failed: spawn npx ENOENT");
        assert_eq!(classify_failure(&local_cmd, Some(&local_cfg)), "local-command");
        let local_svc = entry(
            "local-srv",
            "failed",
            "failed: Version negotiation probe failed: ECONNREFUSED: Unable to connect.",
        );
        assert_eq!(classify_failure(&local_svc, Some(&local_cfg)), "local-service");

        let disabled = entry("off", "disabled", "disabled");
        assert_eq!(classify_failure(&disabled, None), "disabled");

        let odd = entry("mystery", "failed", "failed: something odd happened");
        assert_eq!(classify_failure(&odd, None), "generic");
    }

    #[test]
    fn chrome_remediation_has_steps_command_and_actions() {
        let server = entry(
            "chrome-mcp-server",
            "failed",
            "failed: Version negotiation probe failed: ECONNREFUSED",
        );
        let cfg = ServerConfig {
            name: "chrome-mcp-server".into(),
            kind: "remote".into(),
            url: "http://127.0.0.1:12306/mcp".into(),
            config_path: Some("C:\\cfg\\opencode.jsonc".into()),
            ..ServerConfig::default()
        };
        let rem = build_remediation("chrome-mcp-server", &server, Some(&cfg), "chrome-mcp");
        assert_eq!(rem.status, "guidance");
        assert_eq!(rem.command.as_deref(), Some("npm install -g mcp-chrome-bridge"));
        assert_eq!(rem.config_path.as_deref(), Some("C:\\cfg\\opencode.jsonc"));
        assert!(rem.steps.iter().any(|s| s.contains("chrome://extensions")));
        let ids: Vec<&str> = rem.actions.iter().map(|a| a.id).collect();
        assert!(ids.contains(&"open-chrome-download"));
        assert!(ids.contains(&"recheck"));
        assert!(ids.contains(&"reload"));
        let json = serde_json::to_value(&rem).unwrap();
        assert_eq!(json["type"], "remediation");
        assert_eq!(json["waitSeconds"], serde_json::Value::Null);
        assert_eq!(json["command"], "npm install -g mcp-chrome-bridge");
    }

    #[test]
    fn percent_encodes_search_queries() {
        assert_eq!(percent_encode("a b&c/中文"), "a%20b%26c%2F%E4%B8%AD%E6%96%87");
    }

    #[test]
    fn builds_location_scoped_api_paths() {
        assert_eq!(api_path_with_location("/api/mcp", None), "/api/mcp");
        assert_eq!(
            api_path_with_location("/api/mcp", Some("D:\\work\\proj")),
            "/api/mcp?location%5Bdirectory%5D=D%3A%5Cwork%5Cproj"
        );
        assert_eq!(
            api_path_with_location("/api/mcp?x=1", Some("D:/p")),
            "/api/mcp?x=1&location%5Bdirectory%5D=D%3A%2Fp"
        );
        assert_eq!(
            api_path_with_location("/api/mcp", Some("/work/app ")),
            "/api/mcp?location%5Bdirectory%5D=%2Fwork%2Fapp%20"
        );
        assert_eq!(
            api_path_with_location("/api/experimental/mcp/alpha/disconnect", Some("/work/app ")),
            "/api/experimental/mcp/alpha/disconnect?location%5Bdirectory%5D=%2Fwork%2Fapp%20"
        );
        assert_eq!(
            api_path_with_location("/api/experimental/mcp/alpha/connect", Some("/work/app ")),
            "/api/experimental/mcp/alpha/connect?location%5Bdirectory%5D=%2Fwork%2Fapp%20"
        );
    }

    #[test]
    fn parse_guidance_servers_extracts_names() {
        let text = r#"<mcp_instructions>
  <server name="github">
    Use tools.
  </server>
  <server name='chrome-mcp-server'>
  </server>
  <server data-name="ignored" name="beta">
  </server>
  <server name="github"></server>
</mcp_instructions>"#;
        assert_eq!(
            parse_guidance_servers(text),
            vec![
                "github".to_string(),
                "chrome-mcp-server".to_string(),
                "beta".to_string()
            ]
        );
    }

    #[test]
    fn request_preview_parses_guidance_tools_and_stale_servers() {
        let usage = serde_json::json!({
            "data": {
                "throughSeq": 42,
                "estimatedTotal": 1234,
                "window": {
                    "limit": 200000,
                    "model": {"providerID": "opencode", "id": "model-x"}
                },
                "prompt": {
                    "source": "live",
                    "system": [
                        {"label": "codemode", "source": "core/codemode", "chars": 10, "tokens": 20, "text": "# Code Mode"},
                        {"label": "mcp-guidance", "source": "core/mcp-guidance", "chars": 90, "tokens": 30, "text": "<mcp_instructions><server name=\"alpha\"></server><server name=\"beta\"></server></mcp_instructions>"}
                    ],
                    "tools": [
                        {"label": "read", "source": "tool/read", "chars": 5, "tokens": 4, "text": "{}"},
                        {"label": "alpha_search", "source": "tool/alpha_search", "chars": 10, "tokens": 15, "text": "{}"}
                    ]
                },
                "steps": [
                    {"seq": 1, "messageID": "msg_a", "label": "hello", "primary": "chat", "prompt": 100, "input": 90, "output": 10, "reasoning": 2, "cacheRead": 50, "cacheWrite": 0, "delta": 100},
                    {"seq": 2, "messageID": "msg_b", "label": "read file", "primary": "files", "prompt": 150, "input": 40, "output": 20, "reasoning": 5, "cacheRead": 110, "cacheWrite": 0, "delta": 50}
                ]
            }
        });
        let mcp = serde_json::json!({
            "data": [
                {"name": "alpha", "status": {"status": "disabled"}},
                {"name": "beta", "status": {"status": "connected"}}
            ]
        });
        let pv = parse_request_preview(
            "ses_test".to_string(),
            "Test session".to_string(),
            "idle",
            &usage,
            Some(&mcp),
        );
        assert_eq!(pv.total_tokens, 1234);
        assert_eq!(pv.window_limit, Some(200000));
        assert_eq!(pv.model.as_deref(), Some("opencode/model-x"));
        assert_eq!(pv.prompt_source, "live");
        assert_eq!(pv.system_tokens, 50);
        assert_eq!(pv.tools_tokens, 19);
        assert_eq!(pv.mcp_guidance_tokens, 30);
        assert_eq!(pv.mcp_guidance_servers, vec!["alpha".to_string(), "beta".to_string()]);
        assert_eq!(pv.mcp_guidance_blocks.len(), 2);
        assert_eq!(pv.mcp_guidance_blocks[0].name, "alpha");
        assert_eq!(pv.mcp_guidance_blocks[1].name, "beta");
        assert_eq!(pv.mcp_tools, vec!["alpha_search".to_string()]);
        assert_eq!(pv.tools[1].mcp_server, "alpha");
        let blocks = parse_guidance_blocks(
            "<mcp_instructions><server name=\"github\">Use issues.</server><server name='bitbucket'>Use PRs.</server></mcp_instructions>",
        );
        assert_eq!(blocks.len(), 2);
        assert_eq!(blocks[0].name, "github");
        assert_eq!(blocks[0].text, "Use issues.");
        assert_eq!(blocks[1].name, "bitbucket");
        assert_eq!(blocks[1].text, "Use PRs.");
        assert_eq!(pv.mcp_tokens, 45);
        assert_eq!(pv.stale_mcp_servers, vec!["alpha".to_string()]);
        assert!(pv.code_mode);
        assert!(pv.system[1].is_mcp);
        assert!(pv.tools[1].is_mcp);
        assert_eq!(pv.steps.len(), 2);
        assert_eq!(pv.steps[0].seq, 1);
        assert_eq!(pv.steps[0].label, "hello");
        assert_eq!(pv.steps[0].primary, "chat");
        assert_eq!(pv.steps[0].prompt, 100);
        assert_eq!(pv.steps[0].output, 10);
        assert_eq!(pv.steps[0].reasoning, 2);
        assert_eq!(pv.steps[0].cache_read, 50);
        assert_eq!(pv.steps[1].message_id, "msg_b");
        assert_eq!(pv.steps[1].delta, 50);
        assert_eq!(pv.error, None);
    }

    #[test]
    fn request_preview_keeps_last_ten_turns_and_skips_capture_sessions() {
        let steps: Vec<Value> = (1..=12)
            .map(|seq| {
                serde_json::json!({
                    "seq": seq,
                    "messageID": format!("msg_a{seq}"),
                    "label": format!("step {seq}"),
                    "primary": "chat",
                    "prompt": 1000 + seq,
                    "output": 10,
                    "delta": 5
                })
            })
            .collect();
        let usage = serde_json::json!({
            "data": {
                "estimatedTotal": 2000,
                "prompt": {"source": "live", "system": [], "tools": []},
                "steps": steps
            }
        });
        let mut pv = parse_request_preview(
            "ses_test".to_string(),
            "Test".to_string(),
            "idle",
            &usage,
            None,
        );
        assert_eq!(pv.steps.len(), 12);

        let mut msgs: Vec<Value> = Vec::new();
        for seq in 1..=12u64 {
            msgs.push(serde_json::json!({
                "id": format!("msg_u{seq}"),
                "type": "user",
                "time": {"created": seq * 10},
                "text": format!("question {seq}")
            }));
            msgs.push(serde_json::json!({
                "id": format!("msg_a{seq}"),
                "type": "assistant",
                "time": {"created": seq * 10 + 1}
            }));
        }
        let messages = serde_json::json!({"data": msgs});
        attach_step_questions(&mut pv, &messages);
        assert_eq!(pv.steps.len(), PREVIEW_RECENT_TURNS);
        assert_eq!(pv.steps.first().map(|s| s.seq), Some(3));
        assert_eq!(pv.steps.first().map(|s| s.turn_id.as_str()), Some("msg_u3"));
        assert_eq!(pv.steps.first().map(|s| s.question.as_str()), Some("question 3"));
        assert_eq!(pv.steps.last().map(|s| s.seq), Some(12));
        assert_eq!(pv.steps.last().map(|s| s.prompt), Some(1012));

        let capture = serde_json::json!({"title": "opencode-mem-capture"});
        let real = serde_json::json!({"title": "Real session"});
        assert!(is_capture_session(&capture));
        assert!(!is_capture_session(&real));
    }

    #[test]
    fn attach_step_questions_maps_each_step_to_its_user_message() {
        let steps: Vec<Value> = (1..=4)
            .map(|seq| {
                serde_json::json!({
                    "seq": seq,
                    "messageID": format!("msg_a{seq}"),
                    "label": format!("step {seq}"),
                    "prompt": 100
                })
            })
            .collect();
        let usage = serde_json::json!({
            "data": {
                "estimatedTotal": 500,
                "prompt": {"source": "live", "system": [], "tools": []},
                "steps": steps
            }
        });
        let mut pv = parse_request_preview(
            "ses_test".to_string(),
            "Test".to_string(),
            "idle",
            &usage,
            None,
        );
        let messages = serde_json::json!({
            "data": [
                {"id": "msg_a4", "type": "assistant", "time": {"created": 50}},
                {"id": "msg_u2", "type": "user", "time": {"created": 40}, "text": "second question"},
                {"id": "msg_a3", "type": "assistant", "time": {"created": 30}},
                {"id": "msg_a2", "type": "assistant", "time": {"created": 20}},
                {"id": "msg_a1", "type": "assistant", "time": {"created": 10}},
                {"id": "msg_u1", "type": "user", "time": {"created": 5}, "text": "first question"}
            ]
        });
        attach_step_questions(&mut pv, &messages);
        assert_eq!(pv.steps[0].question, "first question");
        assert_eq!(pv.steps[1].question, "first question");
        assert_eq!(pv.steps[2].question, "first question");
        assert_eq!(pv.steps[3].question, "second question");
        assert_eq!(pv.steps[0].turn_id, "msg_u1");
        assert_eq!(pv.steps[2].turn_id, "msg_u1");
        assert_eq!(pv.steps[3].turn_id, "msg_u2");
    }

    mod flows {
        use super::*;
        use openidea_plugin::mock::MockHost;
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};

        fn mock_host() -> MockHost {
            let host = MockHost::install().with_capabilities(&["process:opencode", "project.read"]);
            host.set_program_state("opencode", ProgramState::Ready);
            host.set_project_root(None);
            host
        }

        fn messages(host: &MockHost) -> Vec<Value> {
            host.view_messages()
                .into_iter()
                .filter(|(view, _)| view == VIEW_ID)
                .map(|(_, text)| serde_json::from_str(&text).expect("message is JSON"))
                .collect()
        }

        fn arg_strings(args: &[String]) -> Vec<&str> {
            args.iter().map(String::as_str).collect()
        }

        fn json_output(value: Value) -> ProcessOutput {
            ProcessOutput {
                status: Some(0),
                stdout: value.to_string(),
                stderr: String::new(),
            }
        }

        #[test]
        fn refresh_reports_session_ready_state() {
            let host = mock_host();
            host.on_process("opencode", move |args, _| {
                match arg_strings(args).as_slice() {
                    ["mcp", "list"] => Ok(ProcessOutput {
                        status: Some(0),
                        stdout: "● github  connected\n".to_string(),
                        stderr: String::new(),
                    }),
                    ["api", "GET", "/api/info"] => Ok(json_output(serde_json::json!({
                        "version": "2.4.3",
                        "pid": 24492,
                        "urls": ["http://127.0.0.1:28894"],
                        "paths": {"tmp": "C:/tmp/opencode"}
                    }))),
                    ["api", "GET", "/api/config"] => Ok(json_output(serde_json::json!([
                        {"type": "document"}
                    ]))),
                    ["api", "GET", "/api/mcp"] => Ok(json_output(serde_json::json!({
                        "data": [{"name": "github", "status": {"status": "connected"}}]
                    }))),
                    ["api", "GET", "/api/session/active"] => Ok(json_output(serde_json::json!({
                        "data": {}
                    }))),
                    other => Err(Error::Invalid(format!("unexpected args: {other:?}"))),
                }
            });

            let mut plugin = McpStatusPlugin;
            plugin
                .handle(
                    VIEW_ID,
                    ViewEvent::Message(r#"{"type":"refresh"}"#.into()),
                    &host.invocation(),
                )
                .unwrap();
            let msgs = messages(&host);
            assert_eq!(msgs.len(), 1);
            assert_eq!(msgs[0]["type"], "snapshot");
            assert_eq!(msgs[0]["readiness"]["state"], "ready");
            assert!(msgs[0]["readiness"]["title"]
                .as_str()
                .unwrap()
                .contains("READY"));
        }

        #[test]
        fn refresh_resolves_active_session_directory_via_session_get() {
            let host = mock_host();
            host.set_project_root(Some("D:\\work\\ai\\openIdea_pro1\\untitled"));
            let same_project = Arc::new(std::sync::Mutex::new(false));
            let same_project_for_proc = same_project.clone();
            host.on_process("opencode", move |args, _| {
                match arg_strings(args).as_slice() {
                    ["mcp", "list"] => Ok(ProcessOutput {
                        status: Some(0),
                        stdout: "● github  connected\n".to_string(),
                        stderr: String::new(),
                    }),
                    ["api", "GET", "/api/info"] => Ok(json_output(serde_json::json!({
                        "version": "2.7.0",
                        "pid": 24492,
                        "urls": ["http://127.0.0.1:28894"]
                    }))),
                    ["api", "GET", "/api/config"] => Ok(json_output(serde_json::json!([
                        {"type": "document"}
                    ]))),
                    args if args.len() >= 3
                        && args[0] == "api"
                        && args[1] == "GET"
                        && args[2].starts_with("/api/mcp") => Ok(json_output(serde_json::json!({
                        "data": [{"name": "github", "status": {"status": "connected"}}]
                    }))),
                    // OpenCode 2.7 returns no directory in the active payload.
                    ["api", "GET", "/api/session/active"] => Ok(json_output(serde_json::json!({
                        "data": {"ses_other": {"type": "running"}}
                    }))),
                    ["api", "GET", "/api/session/ses_other"] => {
                        let dir = if *same_project_for_proc.lock().unwrap() {
                            "D:\\work\\ai\\openIdea_pro1\\untitled"
                        } else {
                            "D:\\work\\nodejs\\edgetunnel"
                        };
                        Ok(json_output(serde_json::json!({
                            "data": {
                                "id": "ses_other",
                                "location": {"directory": dir}
                            }
                        })))
                    }
                    other => Err(Error::Invalid(format!("unexpected args: {other:?}"))),
                }
            });

            let mut plugin = McpStatusPlugin;
            let refresh = || ViewEvent::Message(r#"{"type":"refresh"}"#.into());
            plugin.handle(VIEW_ID, refresh(), &host.invocation()).unwrap();
            let msgs = messages(&host);
            assert_eq!(msgs.len(), 1);
            assert_eq!(
                msgs[0]["readiness"]["state"], "ready",
                "a running session in another project must not mark this project busy"
            );

            *same_project.lock().unwrap() = true;
            plugin.handle(VIEW_ID, refresh(), &host.invocation()).unwrap();
            let msgs = messages(&host);
            assert_eq!(msgs.len(), 2);
            assert_eq!(msgs[1]["readiness"]["state"], "busy");

            let lookups = host
                .process_runs()
                .into_iter()
                .filter(|r| arg_strings(&r.args) == ["api", "GET", "/api/session/ses_other"])
                .count();
            assert_eq!(lookups, 2, "each refresh resolves the active session directory");
        }

        #[test]
        fn request_inspector_does_not_fetch_content_from_case_different_project() {
            let host = mock_host();
            host.set_project_root(Some("/work/app"));
            host.on_process("opencode", move |args, _| {
                match arg_strings(args).as_slice() {
                    ["mcp", "list"] => Ok(ProcessOutput {
                        status: Some(0),
                        stdout: "● github  connected\n".to_string(),
                        stderr: String::new(),
                    }),
                    ["api", "GET", "/api/info"] => Ok(json_output(serde_json::json!({
                        "version": "2.7.0",
                        "pid": 24492,
                        "urls": ["http://127.0.0.1:28894"]
                    }))),
                    ["api", "GET", "/api/config"] => Ok(json_output(serde_json::json!([
                        {"type": "document"}
                    ]))),
                    args if args.len() >= 3
                        && args[0] == "api"
                        && args[1] == "GET"
                        && args[2].starts_with("/api/mcp") => Ok(json_output(serde_json::json!({
                        "data": [{"name": "github", "status": {"status": "connected"}}]
                    }))),
                    // Active session in a case-different directory (/work/App vs /work/app)
                    ["api", "GET", "/api/session/active"] => Ok(json_output(serde_json::json!({
                        "data": {
                            "ses_other": {
                                "type": "running",
                                "location": {"directory": "/work/App"}
                            }
                        }
                    }))),
                    // Content request for the case-different session - should NOT be called
                    args if args.len() >= 3
                        && args[0] == "api"
                        && args[1] == "GET"
                        && args[2].starts_with("/api/experimental/session/ses_other/context/usage") => {
                        Ok(json_output(serde_json::json!({
                            "data": {
                                "throughSeq": 7,
                                "estimatedTotal": 900,
                                "window": {"limit": 200000, "model": {"providerID": "opencode", "id": "m"}},
                                "prompt": {
                                    "source": "live",
                                    "system": [{
                                        "label": "mcp-guidance",
                                        "source": "core/mcp-guidance",
                                        "chars": 70,
                                        "tokens": 25,
                                        "text": "<mcp_instructions><server name=\"github\"></server></mcp_instructions>"
                                    }],
                                    "tools": []
                                }
                            }
                        })))
                    }
                    other => Err(Error::Invalid(format!("unexpected args: {other:?}"))),
                }
            });

            let mut plugin = McpStatusPlugin;
            let refresh = || ViewEvent::Message(r#"{"type":"refresh"}"#.into());
            plugin.handle(VIEW_ID, refresh(), &host.invocation()).unwrap();

            // Assert that no content request was made for the case-different session
            let content_requests = host
                .process_runs()
                .into_iter()
                .filter(|r| {
                    let args = arg_strings(&r.args);
                    args.len() >= 3
                        && args[0] == "api"
                        && args[1] == "GET"
                        && args[2].starts_with("/api/experimental/session/")
                })
                .count();
            assert_eq!(
                content_requests, 0,
                "no content request should be made for a session in a case-different directory"
            );
        }

        #[test]
        fn request_inspector_does_not_fetch_content_from_posix_backslash_active_session() {
            let host = mock_host();
            host.set_project_root(Some("/work/a/b"));
            host.on_process("opencode", move |args, _| {
                match arg_strings(args).as_slice() {
                    ["mcp", "list"] => Ok(ProcessOutput {
                        status: Some(0),
                        stdout: "● github  connected\n".to_string(),
                        stderr: String::new(),
                    }),
                    ["api", "GET", "/api/info"] => Ok(json_output(serde_json::json!({
                        "version": "2.7.0",
                        "pid": 24492,
                        "urls": ["http://127.0.0.1:28894"]
                    }))),
                    ["api", "GET", "/api/config"] => Ok(json_output(serde_json::json!([
                        {"type": "document"}
                    ]))),
                    args if args.len() >= 3
                        && args[0] == "api"
                        && args[1] == "GET"
                        && args[2].starts_with("/api/mcp") => Ok(json_output(serde_json::json!({
                        "data": [{"name": "github", "status": {"status": "connected"}}]
                    }))),
                    // On POSIX `/work/a\b` is a different directory from `/work/a/b`:
                    // the backslash is a literal file-name character.
                    ["api", "GET", "/api/session/active"] => Ok(json_output(serde_json::json!({
                        "data": {
                            "ses_wrong_active": {
                                "type": "running",
                                "location": {"directory": "/work/a\\b"}
                            }
                        }
                    }))),
                    args if args.len() >= 3
                        && args[0] == "api"
                        && args[1] == "GET"
                        && args[2].starts_with("/api/session?") => Ok(json_output(serde_json::json!({
                        "data": []
                    }))),
                    args if args.len() >= 3
                        && args[0] == "api"
                        && args[1] == "GET"
                        && (args[2].starts_with("/api/experimental/session/ses_wrong_active/context/usage")
                            || args[2].starts_with("/api/session/ses_wrong_active/message")) => {
                        Err(Error::Invalid("must not fetch content for another POSIX directory".into()))
                    }
                    other => Err(Error::Invalid(format!("unexpected args: {other:?}"))),
                }
            });

            let mut plugin = McpStatusPlugin;
            let refresh = || ViewEvent::Message(r#"{"type":"refresh"}"#.into());
            plugin.handle(VIEW_ID, refresh(), &host.invocation()).unwrap();

            let msgs = messages(&host);
            let snap = msgs.last().unwrap();
            assert_eq!(
                snap["readiness"]["state"], "ready",
                "a session in /work/a\\b must not mark /work/a/b busy"
            );
            assert!(snap["requestPreview"].is_null());

            let runs: Vec<Vec<String>> = host.process_runs().into_iter().map(|r| r.args).collect();
            for args in &runs {
                let a = arg_strings(args);
                if a.len() >= 3 && a[0] == "api" && a[1] == "GET" {
                    assert!(
                        !a[2].starts_with("/api/experimental/session/ses_wrong_active/"),
                        "must not fetch context for the other POSIX directory session: {a:?}"
                    );
                    assert!(
                        !a[2].starts_with("/api/session/ses_wrong_active/message"),
                        "must not fetch messages for the other POSIX directory session: {a:?}"
                    );
                }
            }
        }

        #[test]
        fn request_inspector_does_not_fetch_content_from_posix_backslash_recent_session() {
            let host = mock_host();
            host.set_project_root(Some("/work/a/b"));
            host.on_process("opencode", move |args, _| {
                match arg_strings(args).as_slice() {
                    ["mcp", "list"] => Ok(ProcessOutput {
                        status: Some(0),
                        stdout: "● github  connected\n".to_string(),
                        stderr: String::new(),
                    }),
                    ["api", "GET", "/api/info"] => Ok(json_output(serde_json::json!({
                        "version": "2.7.0",
                        "pid": 24492,
                        "urls": ["http://127.0.0.1:28894"]
                    }))),
                    ["api", "GET", "/api/config"] => Ok(json_output(serde_json::json!([
                        {"type": "document"}
                    ]))),
                    args if args.len() >= 3
                        && args[0] == "api"
                        && args[1] == "GET"
                        && args[2].starts_with("/api/mcp") => Ok(json_output(serde_json::json!({
                        "data": [{"name": "github", "status": {"status": "connected"}}]
                    }))),
                    ["api", "GET", "/api/session/active"] => Ok(json_output(serde_json::json!({
                        "data": {}
                    }))),
                    args if args.len() >= 3
                        && args[0] == "api"
                        && args[1] == "GET"
                        && args[2].starts_with("/api/session?") => Ok(json_output(serde_json::json!({
                        "data": [{
                            "id": "ses_wrong_recent",
                            "title": "Other project",
                            "location": {"directory": "/work/a\\b"}
                        }]
                    }))),
                    args if args.len() >= 3
                        && args[0] == "api"
                        && args[1] == "GET"
                        && (args[2].starts_with("/api/experimental/session/ses_wrong_recent/context/usage")
                            || args[2].starts_with("/api/session/ses_wrong_recent/message")) => {
                        Err(Error::Invalid("must not fetch content for another POSIX directory".into()))
                    }
                    other => Err(Error::Invalid(format!("unexpected args: {other:?}"))),
                }
            });

            let mut plugin = McpStatusPlugin;
            let refresh = || ViewEvent::Message(r#"{"type":"refresh"}"#.into());
            plugin.handle(VIEW_ID, refresh(), &host.invocation()).unwrap();

            let msgs = messages(&host);
            let snap = msgs.last().unwrap();
            assert!(snap["requestPreview"].is_null());

            let runs: Vec<Vec<String>> = host.process_runs().into_iter().map(|r| r.args).collect();
            let mut recent_list_queries = 0;
            for args in &runs {
                let a = arg_strings(args);
                if a.len() >= 3 && a[0] == "api" && a[1] == "GET" {
                    if a[2].starts_with("/api/session?") {
                        recent_list_queries += 1;
                    }
                    assert!(
                        !a[2].starts_with("/api/experimental/session/ses_wrong_recent/"),
                        "must not fetch context for the other POSIX directory session: {a:?}"
                    );
                    assert!(
                        !a[2].starts_with("/api/session/ses_wrong_recent/message"),
                        "must not fetch messages for the other POSIX directory session: {a:?}"
                    );
                }
            }
            assert!(recent_list_queries > 0, "the recent session list must be queried");
        }

        #[test]
        fn request_inspector_does_not_fetch_content_from_trailing_space_active_session() {
            let host = mock_host();
            host.set_project_root(Some("/work/app"));
            host.on_process("opencode", move |args, _| {
                match arg_strings(args).as_slice() {
                    ["mcp", "list"] => Ok(ProcessOutput {
                        status: Some(0),
                        stdout: "● github  connected\n".to_string(),
                        stderr: String::new(),
                    }),
                    ["api", "GET", "/api/info"] => Ok(json_output(serde_json::json!({
                        "version": "2.7.0",
                        "pid": 24492,
                        "urls": ["http://127.0.0.1:28894"]
                    }))),
                    ["api", "GET", "/api/config"] => Ok(json_output(serde_json::json!([
                        {"type": "document"}
                    ]))),
                    args if args.len() >= 3
                        && args[0] == "api"
                        && args[1] == "GET"
                        && args[2].starts_with("/api/mcp") => Ok(json_output(serde_json::json!({
                        "data": [{"name": "github", "status": {"status": "connected"}}]
                    }))),
                    // On POSIX `/work/app ` (trailing space) is a different
                    // directory from `/work/app`.
                    ["api", "GET", "/api/session/active"] => Ok(json_output(serde_json::json!({
                        "data": {
                            "ses_space_active": {
                                "type": "running",
                                "location": {"directory": "/work/app "}
                            }
                        }
                    }))),
                    args if args.len() >= 3
                        && args[0] == "api"
                        && args[1] == "GET"
                        && args[2].starts_with("/api/session?") => Ok(json_output(serde_json::json!({
                        "data": []
                    }))),
                    args if args.len() >= 3
                        && args[0] == "api"
                        && args[1] == "GET"
                        && (args[2].starts_with("/api/experimental/session/ses_space_active/context/usage")
                            || args[2].starts_with("/api/session/ses_space_active/message")) => {
                        Err(Error::Invalid("must not fetch content for another POSIX directory".into()))
                    }
                    other => Err(Error::Invalid(format!("unexpected args: {other:?}"))),
                }
            });

            let mut plugin = McpStatusPlugin;
            let refresh = || ViewEvent::Message(r#"{"type":"refresh"}"#.into());
            plugin.handle(VIEW_ID, refresh(), &host.invocation()).unwrap();

            let msgs = messages(&host);
            let snap = msgs.last().unwrap();
            assert_eq!(
                snap["readiness"]["state"], "ready",
                "a session in /work/app  must not mark /work/app busy"
            );
            assert!(snap["requestPreview"].is_null());

            let runs: Vec<Vec<String>> = host.process_runs().into_iter().map(|r| r.args).collect();
            for args in &runs {
                let a = arg_strings(args);
                if a.len() >= 3 && a[0] == "api" && a[1] == "GET" {
                    assert!(
                        !a[2].starts_with("/api/experimental/session/ses_space_active/"),
                        "must not fetch context for the trailing-space directory session: {a:?}"
                    );
                    assert!(
                        !a[2].starts_with("/api/session/ses_space_active/message"),
                        "must not fetch messages for the trailing-space directory session: {a:?}"
                    );
                }
            }
        }

        #[test]
        fn request_inspector_does_not_fetch_content_from_trailing_space_recent_session() {
            let host = mock_host();
            host.set_project_root(Some("/work/app"));
            host.on_process("opencode", move |args, _| {
                match arg_strings(args).as_slice() {
                    ["mcp", "list"] => Ok(ProcessOutput {
                        status: Some(0),
                        stdout: "● github  connected\n".to_string(),
                        stderr: String::new(),
                    }),
                    ["api", "GET", "/api/info"] => Ok(json_output(serde_json::json!({
                        "version": "2.7.0",
                        "pid": 24492,
                        "urls": ["http://127.0.0.1:28894"]
                    }))),
                    ["api", "GET", "/api/config"] => Ok(json_output(serde_json::json!([
                        {"type": "document"}
                    ]))),
                    args if args.len() >= 3
                        && args[0] == "api"
                        && args[1] == "GET"
                        && args[2].starts_with("/api/mcp") => Ok(json_output(serde_json::json!({
                        "data": [{"name": "github", "status": {"status": "connected"}}]
                    }))),
                    ["api", "GET", "/api/session/active"] => Ok(json_output(serde_json::json!({
                        "data": {}
                    }))),
                    args if args.len() >= 3
                        && args[0] == "api"
                        && args[1] == "GET"
                        && args[2].starts_with("/api/session?") => Ok(json_output(serde_json::json!({
                        "data": [{
                            "id": "ses_space_recent",
                            "title": "Other project",
                            "location": {"directory": "/work/app "}
                        }]
                    }))),
                    args if args.len() >= 3
                        && args[0] == "api"
                        && args[1] == "GET"
                        && (args[2].starts_with("/api/experimental/session/ses_space_recent/context/usage")
                            || args[2].starts_with("/api/session/ses_space_recent/message")) => {
                        Err(Error::Invalid("must not fetch content for another POSIX directory".into()))
                    }
                    other => Err(Error::Invalid(format!("unexpected args: {other:?}"))),
                }
            });

            let mut plugin = McpStatusPlugin;
            let refresh = || ViewEvent::Message(r#"{"type":"refresh"}"#.into());
            plugin.handle(VIEW_ID, refresh(), &host.invocation()).unwrap();

            let msgs = messages(&host);
            let snap = msgs.last().unwrap();
            assert!(snap["requestPreview"].is_null());

            let runs: Vec<Vec<String>> = host.process_runs().into_iter().map(|r| r.args).collect();
            let mut recent_list_queries = 0;
            for args in &runs {
                let a = arg_strings(args);
                if a.len() >= 3 && a[0] == "api" && a[1] == "GET" {
                    if a[2].starts_with("/api/session?") {
                        recent_list_queries += 1;
                    }
                    assert!(
                        !a[2].starts_with("/api/experimental/session/ses_space_recent/"),
                        "must not fetch context for the trailing-space directory session: {a:?}"
                    );
                    assert!(
                        !a[2].starts_with("/api/session/ses_space_recent/message"),
                        "must not fetch messages for the trailing-space directory session: {a:?}"
                    );
                }
            }
            assert!(recent_list_queries > 0, "the recent session list must be queried");
        }

        #[test]
        fn normalize_dir_preserves_case_and_posix_backslashes() {
            assert_eq!(normalize_dir("/work/a/b"), "/work/a/b");
            assert_eq!(normalize_dir("/work/a/b/"), "/work/a/b");
            assert_ne!(normalize_dir("/work/a/b"), normalize_dir("/work/a\\b"));
            assert_ne!(normalize_dir("/work/app"), normalize_dir("/work/App"));
            assert_ne!(normalize_dir("/work/app"), normalize_dir("/work/app "));
            assert_eq!(normalize_dir("/work/app "), "/work/app ");
            assert_eq!(normalize_dir("/:foo\\bar"), "/:foo\\bar");
            assert_ne!(normalize_dir("/:foo\\bar"), normalize_dir("/:foo/bar"));
            assert_eq!(normalize_dir("D:\\work\\app"), "D:/work/app");
            assert_eq!(normalize_dir("D:/work/app/"), "D:/work/app");
            assert_eq!(normalize_dir("D:\\"), "D:/");
            assert_eq!(normalize_dir("\\\\server\\share\\app"), "//server/share/app");
        }

        #[test]
        fn fix_for_token_failure_auto_reloads_and_recheck_reports_success() {
            let host = mock_host();
            let connected = Arc::new(AtomicBool::new(false));
            let connected_for_proc = connected.clone();
            let connected_for_reload = connected.clone();
            host.on_process("opencode", move |args, _| {
                match arg_strings(args).as_slice() {
                    ["mcp", "list"] => {
                        let stdout = if connected_for_proc.load(Ordering::SeqCst) {
                            "● github  connected\n".to_string()
                        } else {
                            "✗ github  failed: Error POSTing to endpoint: bad request: Authorization header is badly formatted (HTTP 400)\n".to_string()
                        };
                        Ok(ProcessOutput {
                            status: Some(0),
                            stdout,
                            stderr: String::new(),
                        })
                    }
                    ["debug", "config"] => Ok(ProcessOutput {
                        status: Some(0),
                        stdout: r#"[{"type":"document","path":"C:\\Users\\me\\.config\\opencode\\opencode.json","info":{"mcp":{"servers":{"github":{"type":"remote","url":"https://api.githubcopilot.com/mcp/","headers":{"Authorization":"***"},"oauth":false}}}}}]"#.to_string(),
                        stderr: String::new(),
                    }),
                    ["reload"] => {
                        connected_for_reload.store(true, Ordering::SeqCst);
                        Ok(ProcessOutput {
                            status: Some(0),
                            stdout: "Configuration reloaded\n".to_string(),
                            stderr: String::new(),
                        })
                    }
                    other => Err(Error::Invalid(format!("unexpected args: {other:?}"))),
                }
            });

            let mut plugin = McpStatusPlugin;
            let fix = r#"{"type":"fix","server":"github"}"#;
            plugin
                .handle(VIEW_ID, ViewEvent::Message(fix.into()), &host.invocation())
                .unwrap();

            let msgs = messages(&host);
            assert_eq!(msgs.len(), 2, "fix replies snapshot + remediation");
            assert_eq!(msgs[0]["type"], "snapshot");
            assert_eq!(msgs[0]["servers"][0]["state"], "failed");
            let rem = &msgs[1];
            assert_eq!(rem["type"], "remediation");
            assert_eq!(rem["server"], "github");
            assert_eq!(rem["category"], "token");
            assert_eq!(rem["status"], "waiting");
            assert_eq!(rem["waitSeconds"], 15);
            assert!(rem["note"].as_str().unwrap().contains("重新加载"));
            assert!(rem["configPath"].as_str().unwrap().ends_with("opencode.json"));
            assert!(
                rem["steps"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|s| s.as_str().unwrap().contains("Authorization"))
            );

            let runs: Vec<Vec<String>> = host.process_runs().into_iter().map(|r| r.args).collect();
            assert_eq!(
                runs,
                vec![
                    vec!["--version".to_string()],
                    vec!["mcp".to_string(), "list".to_string()],
                    vec!["api".to_string(), "GET".to_string(), "/api/info".to_string()],
                    vec!["api".to_string(), "GET".to_string(), "/api/config".to_string()],
                    vec!["api".to_string(), "GET".to_string(), "/api/mcp".to_string()],
                    vec!["api".to_string(), "GET".to_string(), "/api/session/active".to_string()],
                    vec!["debug".to_string(), "config".to_string()],
                    vec!["reload".to_string()],
                ]
            );

            let recheck = r#"{"type":"fix-action","server":"github","action":"recheck"}"#;
            plugin
                .handle(VIEW_ID, ViewEvent::Message(recheck.into()), &host.invocation())
                .unwrap();
            let msgs = messages(&host);
            assert_eq!(msgs.len(), 4, "recheck replies snapshot + action-result");
            assert_eq!(msgs[2]["type"], "snapshot");
            assert_eq!(msgs[2]["servers"][0]["state"], "connected");
            assert_eq!(msgs[3]["type"], "action-result");
            assert_eq!(msgs[3]["ok"], true);
            assert_eq!(msgs[3]["action"], "recheck");
            assert!(msgs[3]["message"].as_str().unwrap().contains("已连接成功"));
        }

        #[test]
        fn fix_for_oauth_failure_opens_auth_terminal_and_waits() {
            let host = mock_host();
            host.on_process("opencode", |args, _| {
                match arg_strings(args).as_slice() {
                    ["mcp", "list"] => Ok(ProcessOutput {
                        status: Some(0),
                        stdout: "✗ context7  needs auth\n".to_string(),
                        stderr: String::new(),
                    }),
                    ["debug", "config"] => Ok(ProcessOutput {
                        status: Some(0),
                        stdout: r#"[{"info":{"mcp":{"servers":{"context7":{"type":"remote","url":"https://mcp.context7.com/mcp"}}}}}]"#.to_string(),
                        stderr: String::new(),
                    }),
                    other => Err(Error::Invalid(format!("unexpected args: {other:?}"))),
                }
            });

            let mut plugin = McpStatusPlugin;
            plugin
                .handle(
                    VIEW_ID,
                    ViewEvent::Message(r#"{"type":"fix","server":"context7"}"#.into()),
                    &host.invocation(),
                )
                .unwrap();

            let terminals = host.terminals();
            assert_eq!(terminals.len(), 1);
            assert_eq!(terminals[0].program, "opencode");
            assert_eq!(
                terminals[0].args,
                vec!["mcp".to_string(), "auth".to_string(), "context7".to_string()]
            );
            assert!(terminals[0].title.contains("context7"));

            let msgs = messages(&host);
            let rem = msgs.iter().find(|m| m["type"] == "remediation").unwrap();
            assert_eq!(rem["category"], "oauth");
            assert_eq!(rem["status"], "waiting");
            assert_eq!(rem["waitSeconds"], 180);
            assert_eq!(rem["command"], "opencode mcp auth context7");

            let reloads = host
                .process_runs()
                .into_iter()
                .filter(|r| arg_strings(&r.args) == ["reload"])
                .count();
            assert_eq!(reloads, 0, "oauth failures must not auto-reload");
        }

        #[test]
        fn fix_for_oauth_with_shell_sensitive_name_keeps_arg_action_but_no_copyable_command_cli_list() {
            let host = mock_host();
            host.on_process("opencode", |args, _| {
                match arg_strings(args).as_slice() {
                    ["mcp", "list"] => Ok(ProcessOutput {
                        status: Some(0),
                        stdout: "? team&pwd  needs auth\n".to_string(),
                        stderr: String::new(),
                    }),
                    ["debug", "config"] => Ok(ProcessOutput {
                        status: Some(0),
                        stdout: r#"[{"type":"document","path":"C:\\Users\\me\\.config\\opencode\\opencode.json","info":{"mcp":{"servers":{"team&pwd":{"type":"remote","url":"https://example.com/mcp"}}}}}]"#.to_string(),
                        stderr: String::new(),
                    }),
                    other => Err(Error::Invalid(format!("unexpected args: {other:?}"))),
                }
            });

            let mut plugin = McpStatusPlugin;
            plugin
                .handle(
                    VIEW_ID,
                    ViewEvent::Message(r#"{"type":"fix","server":"team&pwd"}"#.into()),
                    &host.invocation(),
                )
                .unwrap();

            // The argument-based terminal action stays: the name reaches
            // `opencode` as a single argument, never through a shell.
            let terminals = host.terminals();
            assert_eq!(terminals.len(), 1);
            assert_eq!(terminals[0].program, "opencode");
            assert_eq!(
                terminals[0].args,
                vec!["mcp".to_string(), "auth".to_string(), "team&pwd".to_string()]
            );

            let msgs = messages(&host);
            let rem = msgs.iter().find(|m| m["type"] == "remediation").unwrap();
            assert_eq!(rem["category"], "oauth");
            assert!(rem["command"].is_null(), "no copyable command for a shell-sensitive name");
            let rendered = rem.to_string();
            assert!(
                !rendered.contains("opencode mcp auth team&pwd"),
                "no runnable command text anywhere in the remediation: {rendered}"
            );
            assert!(rem["steps"].as_array().unwrap().iter().any(|s| {
                let text = s.as_str().unwrap();
                text.contains("重新认证") || text.contains("Re-authenticate") || text.contains("再認証")
            }));
        }

        #[test]
        fn fix_for_oauth_with_shell_sensitive_name_keeps_arg_action_but_no_copyable_command_runtime_api() {
            let host = mock_host();
            host.on_process("opencode", |args, _| {
                match arg_strings(args).as_slice() {
                    ["--version"] => Ok(ProcessOutput {
                        status: Some(0),
                        stdout: "2.4.3\n".to_string(),
                        stderr: String::new(),
                    }),
                    // The CLI list does not know this server; the entry comes
                    // from the runtime API merge.
                    ["mcp", "list"] => Ok(ProcessOutput {
                        status: Some(0),
                        stdout: "● other-srv  connected\n".to_string(),
                        stderr: String::new(),
                    }),
                    ["api", "GET", "/api/info"] => Ok(json_output(serde_json::json!({
                        "version": "2.4.3",
                        "pid": 24492,
                        "urls": ["http://127.0.0.1:28894"],
                        "paths": {"tmp": "C:/tmp/opencode"}
                    }))),
                    ["api", "GET", "/api/config"] => Ok(json_output(serde_json::json!([
                        {"type": "document"}
                    ]))),
                    ["api", "GET", "/api/mcp"] => Ok(json_output(serde_json::json!({
                        "data": [
                            {"name": "other-srv", "status": {"status": "connected"}},
                            {"name": "team&pwd", "status": {"status": "needs_auth"}}
                        ]
                    }))),
                    ["api", "GET", "/api/session/active"] => Ok(json_output(serde_json::json!({
                        "data": {}
                    }))),
                    ["debug", "config"] => Ok(ProcessOutput {
                        status: Some(0),
                        stdout: r#"[{"type":"document","path":"C:\\Users\\me\\.config\\opencode\\opencode.json","info":{"mcp":{"servers":{"team&pwd":{"type":"remote","url":"https://example.com/mcp"}}}}}]"#.to_string(),
                        stderr: String::new(),
                    }),
                    other => Err(Error::Invalid(format!("unexpected args: {other:?}"))),
                }
            });

            let mut plugin = McpStatusPlugin;
            plugin
                .handle(
                    VIEW_ID,
                    ViewEvent::Message(r#"{"type":"fix","server":"team&pwd"}"#.into()),
                    &host.invocation(),
                )
                .unwrap();

            let terminals = host.terminals();
            assert_eq!(terminals.len(), 1);
            assert_eq!(
                terminals[0].args,
                vec!["mcp".to_string(), "auth".to_string(), "team&pwd".to_string()]
            );

            let msgs = messages(&host);
            let snap = &msgs[0];
            assert_eq!(snap["type"], "snapshot");
            assert!(
                snap["servers"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|s| s["name"] == "team&pwd" && s["state"] == "auth"),
                "the runtime-only server must appear in the merged snapshot"
            );
            let rem = msgs.iter().find(|m| m["type"] == "remediation").unwrap();
            assert_eq!(rem["category"], "oauth");
            assert_eq!(rem["server"], "team&pwd");
            assert!(rem["command"].is_null(), "no copyable command for a shell-sensitive name");
            let rendered = rem.to_string();
            assert!(
                !rendered.contains("opencode mcp auth team&pwd"),
                "no runnable command text anywhere in the remediation: {rendered}"
            );
        }

        #[test]
        fn chrome_fix_returns_guidance_and_actions_open_urls_and_search() {
            let host = mock_host();
            host.on_process("opencode", |args, _| {
                match arg_strings(args).as_slice() {
                    ["mcp", "list"] => Ok(ProcessOutput {
                        status: Some(0),
                        stdout: "● github  connected\n✗ chrome-mcp-server  failed: Version negotiation probe failed: ECONNREFUSED: Unable to connect.\n".to_string(),
                        stderr: String::new(),
                    }),
                    ["debug", "config"] => Ok(ProcessOutput {
                        status: Some(0),
                        stdout: r#"[
                          {"type":"document","path":"C:\\Users\\me\\.config\\opencode\\opencode.json","info":{"mcp":{"servers":{"chrome-mcp-server":{"type":"local","command":["mcp-chrome-stdio"]},"github":{"type":"remote","url":"https://api.githubcopilot.com/mcp/","headers":{"Authorization":"***"}}}}}},
                          {"type":"document","path":"C:\\Users\\me\\.config\\opencode\\opencode.jsonc","info":{"mcp":{"servers":{"chrome-mcp-server":{"type":"remote","url":"http://127.0.0.1:12306/mcp"}}}}}
                        ]"#.to_string(),
                        stderr: String::new(),
                    }),
                    other => Err(Error::Invalid(format!("unexpected args: {other:?}"))),
                }
            });

            let mut plugin = McpStatusPlugin;
            plugin
                .handle(
                    VIEW_ID,
                    ViewEvent::Message(r#"{"type":"fix","server":"chrome-mcp-server"}"#.into()),
                    &host.invocation(),
                )
                .unwrap();

            let msgs = messages(&host);
            assert_eq!(msgs[0]["type"], "snapshot");
            let rem = &msgs[1];
            assert_eq!(rem["category"], "chrome-mcp");
            assert_eq!(rem["status"], "guidance");
            assert_eq!(rem["command"], "npm install -g mcp-chrome-bridge");
            assert!(rem["configPath"].as_str().unwrap().ends_with("opencode.jsonc"));
            assert_eq!(host.terminals().len(), 0);
            let reloads = host
                .process_runs()
                .into_iter()
                .filter(|r| arg_strings(&r.args) == ["reload"])
                .count();
            assert_eq!(reloads, 0, "chrome guidance must not auto-reload");

            for (action, expected) in [
                ("open-chrome-download", CHROME_DOWNLOAD_URL),
                ("open-chrome-docs", CHROME_DOCS_URL),
                ("open-docs", OPENCODE_DOCS_URL),
            ] {
                let msg = format!(
                    r#"{{"type":"fix-action","server":"chrome-mcp-server","action":"{action}"}}"#
                );
                plugin
                    .handle(VIEW_ID, ViewEvent::Message(msg), &host.invocation())
                    .unwrap();
                assert_eq!(host.opened_urls().last().map(String::as_str), Some(expected));
            }

            let before = messages(&host).len();
            plugin
                .handle(
                    VIEW_ID,
                    ViewEvent::Message(
                        r#"{"type":"fix-action","server":"chrome-mcp-server","action":"search"}"#
                            .into(),
                    ),
                    &host.invocation(),
                )
                .unwrap();
            let msgs = messages(&host);
            assert_eq!(msgs.len(), before + 2, "search replies snapshot + action-result");
            let url = host.opened_urls().last().cloned().unwrap();
            assert!(url.starts_with(SEARCH_URL_BASE));
            assert!(!url.contains(' '), "search query must be percent-encoded");
            // Privacy: the URL must not contain local diagnostics.
            assert!(!url.contains("chrome-mcp-server"), "server name must not leak");
            assert!(!url.contains("ECONNREFUSED"), "CLI error text must not leak");
            assert!(!url.to_ascii_lowercase().contains("127.0.0.1"), "URLs must not leak");
            assert_eq!(
                url,
                format!("{SEARCH_URL_BASE}opencode%20mcp%20server%20connection%20refused%20troubleshooting")
            );
            let result = msgs.last().unwrap();
            assert_eq!(result["type"], "action-result");
            assert_eq!(result["action"], "search");
            assert_eq!(result["ok"], true);
            assert!(result["message"].as_str().unwrap().contains("不包含服务器名称"));
        }

        #[test]
        fn fix_for_unknown_or_connected_server_and_bad_names() {
            let host = mock_host();
            host.on_process("opencode", |args, _| {
                match arg_strings(args).as_slice() {
                    ["mcp", "list"] => Ok(ProcessOutput {
                        status: Some(0),
                        stdout: "● github  connected\n".to_string(),
                        stderr: String::new(),
                    }),
                    other => Err(Error::Invalid(format!("unexpected args: {other:?}"))),
                }
            });
            let mut plugin = McpStatusPlugin;

            plugin
                .handle(
                    VIEW_ID,
                    ViewEvent::Message(r#"{"type":"fix","server":"   "}"#.into()),
                    &host.invocation(),
                )
                .unwrap();
            assert!(host.view_messages().is_empty(), "blank server names are ignored");

            plugin
                .handle(
                    VIEW_ID,
                    ViewEvent::Message(r#"{"type":"fix","server":"ghost"}"#.into()),
                    &host.invocation(),
                )
                .unwrap();
            let msgs = messages(&host);
            assert_eq!(msgs.len(), 2);
            assert_eq!(msgs[1]["type"], "remediation");
            assert!(msgs[1]["title"].as_str().unwrap().contains("未找到"));

            plugin
                .handle(
                    VIEW_ID,
                    ViewEvent::Message(r#"{"type":"fix","server":"github"}"#.into()),
                    &host.invocation(),
                )
                .unwrap();
            let msgs = messages(&host);
            assert_eq!(msgs.len(), 4);
            assert_eq!(msgs[3]["status"], "connected");
            let reloads = host
                .process_runs()
                .into_iter()
                .filter(|r| arg_strings(&r.args) == ["reload"])
                .count();
            assert_eq!(reloads, 0);
        }

        #[test]
        fn runtime_toggle_and_request_preview_show_stale_instruction_after_disconnect() {
            let host = mock_host();
            host.set_project_root(Some("D:\\work\\ai\\openIdea_pro1\\untitled"));
            let disconnected = Arc::new(AtomicBool::new(false));
            let disconnected_proc = disconnected.clone();
            host.on_process("opencode", move |args, _| {
                match arg_strings(args).as_slice() {
                    ["--version"] => Ok(ProcessOutput {
                        status: Some(0),
                        stdout: "2.7.0\n".to_string(),
                        stderr: String::new(),
                    }),
                    ["mcp", "list"] => Ok(ProcessOutput {
                        status: Some(0),
                        stdout: "● alpha  connected\n● beta  connected\n".to_string(),
                        stderr: String::new(),
                    }),
                    ["api", "GET", "/api/info"] => Ok(json_output(serde_json::json!({
                        "version": "2.7.0",
                        "urls": ["http://127.0.0.1:28894"]
                    }))),
                    ["api", "GET", "/api/config"] => Ok(json_output(serde_json::json!([
                        {"type": "document"}
                    ]))),
                    args if args.len() >= 3
                        && args[0] == "api"
                        && args[1] == "GET"
                        && args[2].starts_with("/api/mcp?") => {
                        let alpha_state = if disconnected_proc.load(Ordering::SeqCst) {
                            "disabled"
                        } else {
                            "connected"
                        };
                        Ok(json_output(serde_json::json!({
                            "data": [
                                {"name": "alpha", "status": {"status": alpha_state}},
                                {"name": "beta", "status": {"status": "connected"}}
                            ]
                        })))
                    }
                    ["api", "GET", "/api/session/active"] => {
                        Ok(json_output(serde_json::json!({ "data": {} })))
                    }
                    args if args.len() >= 3
                        && args[0] == "api"
                        && args[1] == "GET"
                        && args[2].starts_with("/api/session?") => {
                        Ok(json_output(serde_json::json!({
                            "data": [{
                                "id": "ses_test",
                                "title": "Preview session",
                                "location": {"directory": "D:\\work\\ai\\openIdea_pro1\\untitled"}
                            }]
                        })))
                    }
                    args if args.len() >= 3
                        && args[0] == "api"
                        && args[1] == "GET"
                        && args[2].starts_with("/api/experimental/session/ses_test/context/usage") => {
                        Ok(json_output(serde_json::json!({
                            "data": {
                                "throughSeq": 7,
                                "estimatedTotal": 900,
                                "window": {"limit": 200000, "model": {"providerID": "opencode", "id": "m"}},
                                "prompt": {
                                    "source": "live",
                                    "system": [{
                                        "label": "mcp-guidance",
                                        "source": "core/mcp-guidance",
                                        "chars": 70,
                                        "tokens": 25,
                                        "text": "<mcp_instructions><server name=\"alpha\"></server><server name=\"beta\"></server></mcp_instructions>"
                                    }],
                                    "tools": []
                                }
                            }
                        })))
                    }
                    ["api", "POST", path]
                        if *path
                            == "/api/experimental/mcp/alpha/disconnect?location%5Bdirectory%5D=D%3A%5Cwork%5Cai%5CopenIdea_pro1%5Cuntitled" =>
                    {
                        disconnected_proc.store(true, Ordering::SeqCst);
                        Ok(ProcessOutput {
                            status: Some(0),
                            stdout: String::new(),
                            stderr: String::new(),
                        })
                    }
                    other => Err(Error::Invalid(format!("unexpected args: {other:?}"))),
                }
            });

            let mut plugin = McpStatusPlugin;
            let refresh = ViewEvent::Message(r#"{"type":"refresh"}"#.into());
            plugin.handle(VIEW_ID, refresh, &host.invocation()).unwrap();
            let msgs = messages(&host);
            let snap = msgs.last().unwrap();
            assert_eq!(snap["runtimeToggle"], true);
            assert_eq!(snap["requestPreview"]["mcpGuidanceServers"], serde_json::json!(["alpha", "beta"]));
            assert_eq!(snap["requestPreview"]["staleMcpServers"], serde_json::json!([]));
            assert_eq!(snap["requestPreview"]["sessionState"], "idle");

            let toggle = ViewEvent::Message(
                r#"{"type":"fix-action","server":"alpha","action":"disconnect"}"#.into(),
            );
            plugin.handle(VIEW_ID, toggle, &host.invocation()).unwrap();
            let msgs = messages(&host);
            let snap = msgs
                .iter()
                .rev()
                .find(|m| m["type"] == "snapshot")
                .expect("fresh snapshot after toggle");
            let alpha = snap["servers"]
                .as_array()
                .unwrap()
                .iter()
                .find(|s| s["name"] == "alpha")
                .unwrap();
            assert_eq!(alpha["state"], "disabled");
            let beta = snap["servers"]
                .as_array()
                .unwrap()
                .iter()
                .find(|s| s["name"] == "beta")
                .unwrap();
            assert_eq!(beta["state"], "connected");
            assert_eq!(snap["requestPreview"]["staleMcpServers"], serde_json::json!(["alpha"]));
            let result = msgs.last().unwrap();
            assert_eq!(result["type"], "action-result");
            assert_eq!(result["action"], "disconnect");
            assert_eq!(result["ok"], true);
            assert!(result["message"].as_str().unwrap().contains("临时断开"));
        }

        #[test]
        fn v1_cli_reports_ready_from_mcp_list_without_api_probes() {
            let host = mock_host();
            host.on_process("opencode", |args, _| {
                match arg_strings(args).as_slice() {
                    ["--version"] => Ok(ProcessOutput {
                        status: Some(0),
                        stdout: "1.18.30\n".to_string(),
                        stderr: String::new(),
                    }),
                    ["mcp", "list"] => Ok(ProcessOutput {
                        status: Some(0),
                        stdout: "● github  connected\n✗ chrome  failed: ECONNREFUSED\n".to_string(),
                        stderr: String::new(),
                    }),
                    other => Err(Error::Invalid(format!("unexpected args: {other:?}"))),
                }
            });

            let mut plugin = McpStatusPlugin;
            plugin
                .handle(
                    VIEW_ID,
                    ViewEvent::Message(r#"{"type":"refresh"}"#.into()),
                    &host.invocation(),
                )
                .unwrap();

            let msgs = messages(&host);
            assert_eq!(msgs.len(), 1);
            assert_eq!(msgs[0]["type"], "snapshot");
            assert_eq!(msgs[0]["readiness"]["state"], "ready");
            assert_eq!(msgs[0]["readiness"]["serviceVersion"], "1.18.30");
            assert!(msgs[0]["readiness"]["title"].as_str().unwrap().contains("READY"));
            assert_eq!(msgs[0]["total"], 2);
            assert_eq!(msgs[0]["connected"], 1);
            assert_eq!(msgs[0]["failed"], 1);
            assert_eq!(msgs[0]["cliKind"], "v1");
            assert_eq!(msgs[0]["runtimeToggle"], false);
            assert!(msgs[0]["requestPreview"].is_null());
            // v1 must not call the v2-only `opencode api` probes.
            let runs: Vec<Vec<String>> = host.process_runs().into_iter().map(|r| r.args).collect();
            assert!(
                runs.iter().all(|args| arg_strings(args) != ["api", "GET", "/api/info"]),
                "v1 must not probe the v2 service API: {runs:?}"
            );

            // v2-only runtime toggle is rejected with a v1-specific message.
            plugin
                .handle(
                    VIEW_ID,
                    ViewEvent::Message(
                        r#"{"type":"fix-action","server":"github","action":"connect"}"#.into(),
                    ),
                    &host.invocation(),
                )
                .unwrap();
            let msgs = messages(&host);
            let result = msgs.last().unwrap();
            assert_eq!(result["type"], "action-result");
            assert_eq!(result["ok"], false);
            assert!(result["message"].as_str().unwrap().contains("v1"));
        }

        #[test]
        fn v1_fix_for_failed_server_skips_auto_reload_and_drops_v2_actions() {
            let host = mock_host();
            let reloaded = Arc::new(AtomicBool::new(false));
            let reloaded_for_proc = reloaded.clone();
            host.on_process("opencode", move |args, _| {
                match arg_strings(args).as_slice() {
                    ["--version"] => Ok(ProcessOutput {
                        status: Some(0),
                        stdout: "1.18.30\n".to_string(),
                        stderr: String::new(),
                    }),
                    ["mcp", "list"] => Ok(ProcessOutput {
                        status: Some(0),
                        stdout: "✗ github  failed: Error POSTing to endpoint: bad request (HTTP 400)\n"
                            .to_string(),
                        stderr: String::new(),
                    }),
                    ["debug", "config"] => Ok(ProcessOutput {
                        status: Some(0),
                        stdout: r#"[{"type":"document","path":"C:\\cfg\\opencode.json","info":{"mcp":{"servers":{"github":{"type":"remote","url":"https://api.githubcopilot.com/mcp/","headers":{"Authorization":"***"},"oauth":false}}}}}]"#.to_string(),
                        stderr: String::new(),
                    }),
                    ["reload"] => {
                        reloaded_for_proc.store(true, Ordering::SeqCst);
                        Ok(ProcessOutput {
                            status: Some(0),
                            stdout: "Configuration reloaded\n".to_string(),
                            stderr: String::new(),
                        })
                    }
                    other => Err(Error::Invalid(format!("unexpected args: {other:?}"))),
                }
            });

            let mut plugin = McpStatusPlugin;
            plugin
                .handle(
                    VIEW_ID,
                    ViewEvent::Message(r#"{"type":"fix","server":"github"}"#.into()),
                    &host.invocation(),
                )
                .unwrap();

            assert!(!reloaded.load(Ordering::SeqCst), "v1 must not auto-reload");
            let msgs = messages(&host);
            let rem = msgs
                .iter()
                .find(|m| m["type"] == "remediation")
                .expect("remediation message");
            let ids: Vec<&str> = rem["actions"]
                .as_array()
                .unwrap()
                .iter()
                .map(|a| a["id"].as_str().unwrap())
                .collect();
            assert!(!ids.contains(&"restart-service"), "v1 has no service restart");
            assert!(!ids.contains(&"reload"), "v1 has no reload");
            assert!(
                rem["steps"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|s| s.as_str().unwrap().contains("v1")),
                "v1 guidance must explain the restart-session path"
            );
            // The v2-only service-restart wording must be gone from the steps.
            assert!(
                !rem["steps"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|s| s.as_str().unwrap().contains("重启后台服务")),
                "v1 steps must not suggest restarting the background service"
            );
        }
    }
}
