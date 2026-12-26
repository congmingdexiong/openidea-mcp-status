//! Right-sidebar panel that shows the connection status of the MCP servers
//! configured for OpenCode (`opencode mcp list`).
//!
//! The web page lives in `web/index.html` and talks to this component through
//! `window.openidea.postMessage` / `onMessage`.

use std::collections::BTreeMap;

use openidea_plugin::views::{View, ViewEvent, Viewport, Views};
use openidea_plugin::{
    Context, Error, Invocation, Plugin, ProcessOutput, ProgramState, host, register_plugin,
};
use serde::Serialize;
use serde_json::{Map, Value};

const VIEW_ID: &str = "mcp-status";
const PROGRAM: &str = "opencode";
const MAX_RAW_CHARS: usize = 6000;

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

/// Whether the current OpenCode session is ready to accept a question.
///
/// This is derived from the running OpenCode service's own API rather than the
/// CLI alone: `/api/info` proves the service is alive, `/api/config` proves the
/// config documents were loaded, `/api/mcp` reveals servers still `pending`,
/// and `/api/session/active` reveals a session currently generating a reply.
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
}

impl Snapshot {
    fn failure(error: impl Into<String>, hint: impl Into<String>) -> Self {
        Self {
            kind: "snapshot",
            ok: false,
            error: Some(error.into()),
            hint: Some(hint.into()),
            readiness: Readiness::not_ready(
                "NOT READY · 无法读取 OpenCode 状态",
                "请先解决下方读取问题，然后刷新重试。",
            ),
            servers: Vec::new(),
            total: 0,
            connected: 0,
            failed: 0,
            other: 0,
            raw: None,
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
                format!("无法检查 opencode 可执行文件状态：{e}"),
                permission_hint(),
            );
        }
    };

    let state = if state == ProgramState::NotApproved {
        match host::approve_program(PROGRAM) {
            Ok(state) => state,
            Err(Error::Cancelled) => {
                return Snapshot::failure(
                    "尚未允许运行 opencode，无法读取 MCP 状态。",
                    "点击下方「打开权限设置」，在 设置 → 插件 → MCP Status 中允许 process:opencode。\n如果仍然失败，请在同一页面为 opencode 选择可执行文件：\nC:\\Program Files\\nodejs\\node_modules\\@opencode\\cli\\bin\\opencode.exe",
                );
            }
            Err(Error::NotFound(_)) => {
                return Snapshot::failure(
                    "在 PATH 中找不到 opencode。",
                    "请确认 `opencode` 已加入 PATH；或者在 设置 → 插件 → MCP Status 中为 process:opencode 手动选择 opencode.exe。",
                );
            }
            Err(e) => {
                return Snapshot::failure(
                    format!("无法批准 opencode 可执行文件：{e}"),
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
                "未授予 process:opencode 权限，无法读取 MCP 状态。",
                permission_hint(),
            );
        }
        ProgramState::NotApproved => {
            return Snapshot::failure(
                "已授予权限，但还没有批准 opencode 可执行文件。",
                "请在 设置 → 插件 → MCP Status 中为 process:opencode 选择 opencode 可执行文件，然后点击刷新。",
            );
        }
        ProgramState::Changed => {
            return Snapshot::failure(
                "之前批准的 opencode 可执行文件已变化或不存在。",
                "请在 设置 → 插件 → MCP Status 中点击「重置可执行文件」并重新选择 opencode.exe，然后点击刷新。",
            );
        }
    }

    // Allow the command up to 60 s instead of the default call budget.
    let result = run_opencode(ctx, "读取 MCP 状态", &["mcp", "list"]);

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

    if servers.is_empty() {
        if output.status != Some(0) {
            let detail = if !stderr.is_empty() {
                stderr.clone()
            } else if !stdout.is_empty() {
                stdout.clone()
            } else {
                format!("退出码 {:?}", output.status)
            };
            return Snapshot::failure(
                format!("opencode mcp list 执行失败：{}", truncate(&detail, 500)),
                command_hint(),
            );
        }
        if let Some(err) = stderr.lines().find(|line| {
            let lower = line.to_ascii_lowercase();
            lower.contains("error") || lower.contains("fail") || lower.contains("invalid")
        }) {
            return Snapshot::failure(
                format!("opencode mcp list 报告错误：{}", truncate(err.trim(), 500)),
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
    let readiness = collect_readiness(ctx);
    Snapshot::from_servers(servers, raw, readiness)
}

/// Runs `opencode api GET <path>` and parses its JSON stdout.
///
/// All probes reuse the already-approved `process:opencode` executable, so no
/// new permission or network capability is required.
fn api_json(ctx: &Invocation, path: &str) -> Option<Value> {
    let output = run_opencode(ctx, "检查 OpenCode 会话状态", &["api", "GET", path]).ok()?;
    if output.status != Some(0) {
        return None;
    }
    let stdout = clean_output(&output.stdout);
    serde_json::from_str::<Value>(stdout.trim()).ok()
}

/// Collects the signals that tell whether the current OpenCode session is ready.
fn collect_readiness(ctx: &Invocation) -> Readiness {
    let info = api_json(ctx, "/api/info");
    let config = api_json(ctx, "/api/config");
    let mcp = api_json(ctx, "/api/mcp");
    let active = api_json(ctx, "/api/session/active");
    let project_dir = ctx.project().and_then(|p| p.root().ok());
    readiness_from_probes(
        info.as_ref(),
        config.as_ref(),
        mcp.as_ref(),
        active.as_ref(),
        project_dir.as_deref(),
    )
}

/// Pure readiness classification, kept separate so it can be unit-tested.
fn readiness_from_probes(
    info: Option<&Value>,
    config: Option<&Value>,
    mcp: Option<&Value>,
    active: Option<&Value>,
    project_dir: Option<&str>,
) -> Readiness {
    let mut ready = Readiness::not_ready(
        "NOT READY · OpenCode 服务未就绪",
        "后台服务尚未启动或仍在初始化。请稍候；若长时间未恢复，运行 `opencode service start` 后刷新。",
    );
    ready.suggest_reload = true;

    let Some(info) = info else {
        return ready;
    };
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
            title: "LOADING · 正在加载配置…".into(),
            detail: "OpenCode 配置还没有加载完成，请稍候再提问；若持续如此，请检查配置后点击「重新加载配置」。".into(),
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
                        .unwrap_or("(未命名)")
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
            title: "LOADING · 正在读取 MCP 状态…".into(),
            detail: "OpenCode 服务已启动，正在初始化 MCP 服务器，请稍候。".into(),
            ..ready
        };
    }
    if !pending_mcp.is_empty() {
        return Readiness {
            state: "loading",
            title: "LOADING · MCP 正在初始化…".into(),
            detail: format!(
                "{} 仍连接中，配置尚未完全就绪，请稍候再提问。",
                pending_mcp.join("、")
            ),
            ..ready
        };
    }

    // If an agent is currently generating a reply in this project, the session
    // is busy rather than ready for a new question.
    if session_busy_for_project(active, project_dir) {
        return Readiness {
            state: "busy",
            title: "BUSY · 当前会话正在回复中".into(),
            detail: "OpenCode 已就绪，但当前会话正在生成回复，请等待完成后再提问。".into(),
            ..ready
        };
    }

    let mut detail = match (&ready.service_version, &ready.service_url) {
        (Some(v), Some(u)) => format!("OpenCode {v} 已就绪（{u}），配置与 MCP 初始化完成，可以提问。"),
        _ => "OpenCode 配置与 MCP 初始化完成，可以提问。".into(),
    };
    if !failed_mcp.is_empty() {
        detail.push_str(&format!(
            " 注意：{} 个 MCP 未连接（{}），不影响提问，详见下方。",
            failed_mcp.len(),
            failed_mcp.join("、")
        ));
    }
    Readiness {
        state: "ready",
        title: "READY · 可以提问".into(),
        detail,
        ..ready
    }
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
    let mut saw_directory = false;
    for session in data.values() {
        if let Some(dir) = session
            .get("location")
            .and_then(|l| l.get("directory"))
            .and_then(Value::as_str)
            .or_else(|| session.get("directory").and_then(Value::as_str))
        {
            saw_directory = true;
            if normalize_dir(dir) == want {
                return true;
            }
        }
    }
    !saw_directory
}

fn normalize_dir(path: &str) -> String {
    path.replace('\\', "/").trim_end_matches('/').to_ascii_lowercase()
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
    match run_opencode(ctx, "读取 MCP 配置", &["debug", "config"]) {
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
        "未返回详细错误信息".to_string()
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
            r.title = "需要完成 OAuth 授权".into();
            r.summary = format!(
                "{server} 需要登录授权后才能连接。点击「重新认证」会在集成终端中运行认证命令。"
            );
            r.steps = vec![
                format!("终端会运行 `opencode mcp auth {server}`，请查看其中的认证提示。"),
                "如果终端给出了链接或验证码，请按提示在浏览器中打开链接并完成登录授权。".into(),
                "授权完成后回到此面板，插件会自动刷新并显示「已连接」；也可以点击「重新检测」立即检查。".into(),
                "如果浏览器没有打开，请手动复制终端里的授权链接到浏览器；认证失败时可以点击「重新认证」重试。".into(),
            ];
            r.actions = vec![
                action("recheck", "重新检测", "primary"),
                action("auth-terminal", "重新认证", "secondary"),
                action("open-docs", "查看 MCP 文档", "secondary"),
                action("search", "搜索解决方法", "secondary"),
            ];
            r.command = Some(format!("opencode mcp auth {server}"));
            r.timeout_note = Some(
                "等待授权超时。如果终端中的授权已经完成，请点击「重新检测」；否则点击「重新认证」重试。"
                    .into(),
            );
        }
        "token" => {
            r.title = "认证令牌无效或未配置".into();
            r.summary = format!(
                "{server} 的认证被拒绝：{detail}。通常表示 Authorization 等认证头缺失、格式错误或令牌已失效。"
            );
            let mut steps = Vec::new();
            if let Some(cfg) = cfg {
                if !cfg.env_refs.is_empty() {
                    steps.push(format!(
                        "检查环境变量 {} 是否已在启动 OpenCode 的环境中设置且未过期（配置里的令牌会从该变量读取）。",
                        cfg.env_refs.join("、")
                    ));
                }
                if !cfg.header_keys.is_empty() {
                    steps.push(format!(
                        "检查 OpenCode 配置中该服务器的 headers（{}），确认令牌格式正确，例如 `Authorization: Bearer <你的令牌>`，Bearer 后不要有重复空格。",
                        cfg.header_keys.join("、")
                    ));
                }
                if cfg.oauth == Some(false) && !cfg.has_auth_header {
                    steps.push("该服务器设置了 `oauth: false` 但没有配置认证头，请在配置的 `headers` 中加入 `Authorization: Bearer <你的令牌>`，或删除 `oauth: false` 改用 OAuth 授权。".into());
                }
            }
            if steps.is_empty() {
                steps.push("打开 OpenCode 配置，检查该服务器的 `headers`、`oauth` 设置或环境变量中的令牌是否正确且未过期。".into());
            }
            steps.push("令牌或环境变量更新后，需要重新加载配置或重启 OpenCode 后台服务才会生效。".into());
            steps.push("修复后点击「重新检测」；连接成功后面板会自动显示为绿色「已连接」。".into());
            r.steps = steps;
            r.actions = vec![
                action("reload", "重新加载配置", "primary"),
                action("restart-service", "重启后台服务", "secondary"),
                action("recheck", "重新检测", "secondary"),
                action("open-docs", "查看 MCP 文档", "secondary"),
                action("search", "搜索解决方法", "secondary"),
            ];
            r.timeout_note = Some(
                "重新加载后仍未连接。请按上方步骤检查令牌和配置，保存后再点击「重新加载配置」或「重启后台服务」。"
                    .into(),
            );
        }
        "http-error" => {
            r.title = "服务器返回 HTTP 错误".into();
            r.summary = format!(
                "{server} 的请求失败：{detail}。可能是地址、请求头、协议版本或服务端临时故障。"
            );
            let mut steps = Vec::new();
            if let Some(url) = &url {
                steps.push(format!("确认配置中的 URL 正确且服务端可访问：{url}"));
            }
            steps.push("如果是 400 / 401 / 403：检查 `headers`、令牌或 OAuth 设置是否与服务端要求一致。".into());
            steps.push("如果是 404 / 405：确认 URL 指向 MCP 端点（通常以 `/mcp` 结尾）。".into());
            steps.push("如果是 5xx 或连接被重置：可能是服务端临时故障或网络问题，稍后重试。".into());
            steps.push("已尝试自动重新加载配置；仍未连接时，修改配置或等待服务恢复后再点击「重新加载配置」。".into());
            r.steps = steps;
            r.actions = vec![
                action("reload", "重新加载配置", "primary"),
                action("restart-service", "重启后台服务", "secondary"),
                action("recheck", "重新检测", "secondary"),
                action("open-docs", "查看 MCP 文档", "secondary"),
                action("search", "搜索解决方法", "secondary"),
            ];
            r.timeout_note = Some(
                "重新加载后仍未连接。请按步骤检查地址和请求头，或稍后重试；也可以点击「重启后台服务」。"
                    .into(),
            );
        }
        "remote-unreachable" => {
            r.title = "无法连接到远程 MCP 服务器".into();
            r.summary = format!(
                "{server} 连接失败：{detail}。这通常是网络、代理、DNS 或服务地址不可达导致的。"
            );
            let mut steps = Vec::new();
            if let Some(url) = &url {
                steps.push(format!("确认地址可以从本机访问：{url}（可在浏览器或终端中检查网络）。"));
            } else {
                steps.push("打开 OpenCode 配置，确认该服务器的 `url` 正确且可以从本机访问。".into());
            }
            steps.push("检查网络、代理或 VPN 设置；如果地址指向内网或本机，确认对应服务已经启动并监听正确端口。".into());
            steps.push("修复网络后点击「重新检测」；面板会自动刷新连接状态。".into());
            r.steps = steps;
            r.actions = vec![
                action("recheck", "重新检测", "primary"),
                action("search", "搜索解决方法", "secondary"),
                action("open-docs", "查看 MCP 文档", "secondary"),
            ];
        }
        "local-service" => {
            r.title = "本地服务未启动或无法访问".into();
            r.summary = format!(
                "{server} 的本地 MCP 服务没有响应：{detail}。通常是配套的后台服务没有运行，或端口未监听。"
            );
            let mut steps =
                vec!["确认该 MCP 依赖的本地服务已经启动，并监听配置中的地址和端口。".to_string()];
            if let Some(command) = &command {
                steps.push(format!(
                    "配置中的本地命令是 `{command}`；可在终端手动运行它，查看启动日志和报错。"
                ));
            } else {
                steps.push("打开 OpenCode 配置，查看该服务器的 `command`，在终端手动运行它以查看启动日志。".into());
            }
            steps.push("如果它依赖浏览器扩展、桌面客户端或其他后台程序，请先启动对应程序并确认其服务已就绪。".into());
            steps.push("服务启动后点击「重新检测」；如果仍失败，可以尝试「重新加载配置」或「重启后台服务」。".into());
            r.steps = steps;
            r.actions = vec![
                action("recheck", "重新检测", "primary"),
                action("reload", "重新加载配置", "secondary"),
                action("restart-service", "重启后台服务", "secondary"),
                action("search", "搜索解决方法", "secondary"),
                action("open-docs", "查看 MCP 文档", "secondary"),
            ];
            r.command = command;
        }
        "local-command" => {
            r.title = "本地 MCP 命令启动失败".into();
            r.summary = format!(
                "{server} 的本地命令无法启动或异常退出：{detail}。可能是命令不存在、参数错误或缺少运行环境。"
            );
            let mut steps = Vec::new();
            if let Some(command) = &command {
                steps.push(format!("在终端手动运行配置中的命令，查看完整报错：`{command}`"));
            } else {
                steps.push("打开 OpenCode 配置，检查该服务器的 `command`、参数和环境变量是否正确。".into());
            }
            steps.push("如果是 `npx` / `uvx` 等命令，确认已安装 Node.js 或 Python 且命令在 PATH 中；必要时先手动安装依赖。".into());
            steps.push("命令本身能正常运行后，点击「重新检测」；如果修改了配置，先点击「重新加载配置」。".into());
            r.steps = steps;
            r.actions = vec![
                action("recheck", "重新检测", "primary"),
                action("reload", "重新加载配置", "secondary"),
                action("search", "搜索解决方法", "secondary"),
                action("open-docs", "查看 MCP 文档", "secondary"),
            ];
            r.command = command;
        }
        "disabled" => {
            r.title = "该 MCP 服务器已被禁用".into();
            r.summary = format!("{server} 在 OpenCode 配置中被禁用（enabled = false），因此不会尝试连接。");
            let location = config_path
                .as_ref()
                .map(|p| format!("{p} "))
                .unwrap_or_default();
            r.steps = vec![
                format!("打开 OpenCode 配置文件 {location}，找到 {server}，把 `enabled` 改为 `true`（或删除 `enabled: false`）。"),
                "保存文件后点击下方「重新加载配置」，让 OpenCode 重新读取配置。".into(),
                "配置加载后会自动连接；连接成功时此面板会变为绿色「已连接」。".into(),
            ];
            r.actions = vec![
                action("reload", "重新加载配置", "primary"),
                action("recheck", "重新检测", "secondary"),
                action("open-docs", "查看 MCP 文档", "secondary"),
            ];
            r.timeout_note = Some(
                "重新加载后该服务器仍处于禁用状态。请确认配置文件中已把 `enabled` 改为 `true` 并保存，然后再点击「重新加载配置」。"
                    .into(),
            );
        }
        "chrome-mcp" => {
            r.title = "Chrome MCP 桥接服务未运行".into();
            r.summary = format!(
                "{server} 依赖 Chrome 扩展和本地桥接服务（默认 http://127.0.0.1:12306/mcp）。当前连接失败：{detail}。按下面步骤安装并启动后即可连接。"
            );
            r.steps = vec![
                "下载 Chrome 扩展：点击下方「下载 Chrome 扩展」，在打开的页面下载最新版扩展压缩包并解压到一个不会删除的文件夹。".into(),
                "在 Chrome 地址栏打开 `chrome://extensions`，开启右上角「开发者模式」，点击「加载已解压的扩展程序」，选择解压后的文件夹（里面应有 manifest.json）。".into(),
                "安装本地桥接服务（需要 Node.js 20 或更高版本）：在终端执行下方命令。".into(),
                "如果使用 pnpm 安装或桥接服务没有注册成功，再执行 `mcp-chrome-bridge register`；安装完成后保持 Chrome 打开。".into(),
                "回到此面板点击「重新检测」；如果仍显示失败，点击「重新加载配置」让 OpenCode 重新连接。".into(),
            ];
            r.actions = vec![
                action("open-chrome-download", "下载 Chrome 扩展", "primary"),
                action("recheck", "重新检测", "primary"),
                action("open-chrome-docs", "查看 Chrome MCP 文档", "secondary"),
                action("reload", "重新加载配置", "secondary"),
                action("search", "搜索解决方法", "secondary"),
            ];
            r.command = Some("npm install -g mcp-chrome-bridge".into());
            r.timeout_note = Some(
                "重新加载后仍未连接。请确认 Chrome 已打开、扩展已加载，并且已执行 `npm install -g mcp-chrome-bridge` 安装桥接服务。"
                    .into(),
            );
        }
        _ => {
            r.title = "无法连接到该 MCP 服务器".into();
            r.summary = format!("{server} 当前未连接：{detail}。");
            r.steps = vec![
                "打开 OpenCode 配置，检查该服务器的 `type`、`url` 或 `command` 是否填写正确，并且 `enabled` 不为 `false`。".into(),
                "已尝试自动重新加载配置；如果仍未连接，点击「重新加载配置」或「重启后台服务」。".into(),
                "如果问题仍然存在，点击「搜索解决方法」查看该错误的常见处理方式。".into(),
            ];
            r.actions = vec![
                action("reload", "重新加载配置", "primary"),
                action("restart-service", "重启后台服务", "secondary"),
                action("recheck", "重新检测", "secondary"),
                action("open-docs", "查看 MCP 文档", "secondary"),
                action("search", "搜索解决方法", "secondary"),
            ];
            r.timeout_note = Some(
                "重新加载后仍未连接。请检查配置和错误详情，必要时点击「重启后台服务」或搜索该错误的解决方法。"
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
        format!("退出码 {:?}", output.status)
    } else {
        truncate(detail, 300)
    }
}

/// Runs `opencode reload` so the background service re-reads MCP configs and
/// reconnects. Returns a short failure message on error.
fn reload_opencode(ctx: &Invocation) -> Result<(), String> {
    match run_opencode(ctx, "重新加载 OpenCode 配置", &["reload"]) {
        Ok(output) if output.status == Some(0) => Ok(()),
        Ok(output) => Err(output_failure(&output)),
        Err(e) => Err(e.to_string()),
    }
}

fn restart_service(ctx: &Invocation) -> Result<(), String> {
    match run_opencode(ctx, "重启 OpenCode 后台服务", &["service", "restart"]) {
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
    }
}

/// Handles `{"type":"fix","server":...}`: checks the fresh status, diagnoses
/// the server and tries a safe recovery step when possible.
fn handle_fix(server: &str, ctx: &Invocation) -> (Snapshot, Remediation) {
    let snapshot = collect_snapshot(ctx);
    if !snapshot.ok {
        let mut rem = Remediation::new(server, "generic");
        rem.status = "failed";
        rem.title = "无法读取 MCP 状态".into();
        rem.summary = snapshot
            .error
            .clone()
            .unwrap_or_else(|| "读取 MCP 状态失败，暂时无法诊断。".into());
        rem.steps = vec![
            "先按上方提示解决读取状态的问题（例如授予权限或检查 opencode），然后点击「重新检测」。".into(),
        ];
        rem.actions = vec![
            action("recheck", "重新检测", "primary"),
            action("open-permissions", "打开权限设置", "secondary"),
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
        rem.title = "未找到该 MCP 服务器".into();
        rem.summary = format!("当前 `opencode mcp list` 的输出中没有名为 {server} 的服务器。");
        rem.steps = vec![
            "确认服务器名称拼写与 OpenCode 配置中的名称完全一致。".into(),
            "如果刚刚修改过配置，点击「重新加载配置」后再检测。".into(),
        ];
        rem.actions = vec![
            action("reload", "重新加载配置", "primary"),
            action("recheck", "重新检测", "secondary"),
            action("open-docs", "查看 MCP 文档", "secondary"),
        ];
        rem.timeout_note = Some("重新加载后仍未找到该服务器。请检查 OpenCode 配置中的服务器名称和层级（mcp.servers）。".into());
        return (snapshot, rem);
    };

    if entry.state == "connected" {
        let mut rem = Remediation::new(server, "connected");
        rem.status = "connected";
        rem.title = "已连接".into();
        rem.summary = format!("{server} 已成功连接，无需修复。");
        return (snapshot, rem);
    }

    if entry.state == "pending" {
        let mut rem = Remediation::new(server, "pending");
        rem.status = "waiting";
        rem.title = "正在连接…".into();
        rem.summary = format!("{server} 正在连接中，稍等片刻，状态会自动更新。");
        rem.note = Some("OpenCode 正在尝试连接该服务器。".into());
        rem.timeout_note = Some(
            "仍在连接中。如果长时间没有变为已连接，请检查 OpenCode 后台服务，或点击「重新检测」。".into(),
        );
        rem.wait_seconds = Some(8);
        rem.actions = vec![action("recheck", "重新检测", "secondary")];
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
            let args = vec!["mcp".to_string(), "auth".to_string(), server.to_string()];
            let title = format!("MCP 认证 - {server}");
            match host::open_terminal(&title, PROGRAM, &args) {
                Ok(()) => {
                    rem.status = "waiting";
                    rem.wait_seconds = Some(180);
                    rem.note = Some(format!(
                        "已在集成终端启动 `opencode mcp auth {server}`。请在终端中完成浏览器授权；授权成功后此面板会自动变为「已连接」。"
                    ));
                }
                Err(e) => {
                    rem.note = Some(format!(
                        "无法自动打开集成终端（{e}）。请在 OpenCode 终端手动运行 `opencode mcp auth {server}`，完成后点击「重新检测」。"
                    ));
                }
            }
        }
        "token" | "http-error" | "generic" => match reload_opencode(ctx) {
            Ok(()) => {
                rem.status = "waiting";
                rem.wait_seconds = Some(15);
                rem.note =
                    Some("已自动重新加载 OpenCode 配置，正在等待状态更新…（通常几秒内完成）".into());
            }
            Err(message) => {
                rem.note = Some(format!("自动重新加载失败：{message}。请按下方步骤处理后重试。"));
                if let Some(first) = rem.actions.first_mut() {
                    if first.id == "reload" {
                        first.label = "重试重新加载".into();
                    }
                }
            }
        },
        _ => {}
    }

    (snapshot, rem)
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
            let title = format!("MCP 认证 - {server}");
            match host::open_terminal(&title, PROGRAM, &args) {
                Ok(()) => (
                    None,
                    action_result(
                        server,
                        action_id,
                        true,
                        format!("已在集成终端启动 `opencode mcp auth {server}`，请在终端中完成授权；授权成功后面板会自动变为「已连接」。"),
                        Some(180),
                    ),
                ),
                Err(e) => (
                    None,
                    action_result(
                        server,
                        action_id,
                        false,
                        format!("无法打开集成终端：{e}。请在终端手动运行 `opencode mcp auth {server}`。"),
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
                    "已重新加载 OpenCode 配置，正在等待状态更新…",
                    Some(15),
                ),
            ),
            Err(message) => (
                None,
                action_result(server, action_id, false, format!("重新加载失败：{message}"), None),
            ),
        },
        "restart-service" => match restart_service(ctx) {
            Ok(()) => (
                None,
                action_result(
                    server,
                    action_id,
                    true,
                    "已重启 OpenCode 后台服务，正在等待状态更新…",
                    Some(20),
                ),
            ),
            Err(message) => (
                None,
                action_result(
                    server,
                    action_id,
                    false,
                    format!("重启后台服务失败：{message}"),
                    None,
                ),
            ),
        },
        "open-docs" => match host::open_url(OPENCODE_DOCS_URL) {
            Ok(()) => (
                None,
                action_result(server, action_id, true, "已在浏览器打开 OpenCode MCP 文档。", None),
            ),
            Err(e) => (
                None,
                action_result(
                    server,
                    action_id,
                    false,
                    format!("无法打开浏览器：{e}。文档地址：{OPENCODE_DOCS_URL}"),
                    None,
                ),
            ),
        },
        "open-chrome-docs" => match host::open_url(CHROME_DOCS_URL) {
            Ok(()) => (
                None,
                action_result(server, action_id, true, "已在浏览器打开 Chrome MCP 文档。", None),
            ),
            Err(e) => (
                None,
                action_result(
                    server,
                    action_id,
                    false,
                    format!("无法打开浏览器：{e}。文档地址：{CHROME_DOCS_URL}"),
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
                    "已在浏览器打开 Chrome 扩展下载页（GitHub Releases）。",
                    None,
                ),
            ),
            Err(e) => (
                None,
                action_result(
                    server,
                    action_id,
                    false,
                    format!("无法打开浏览器：{e}。下载地址：{CHROME_DOWNLOAD_URL}"),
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
                        format!(
                            "即将在浏览器打开 Bing 搜索「{query}」。仅发送这条固定关键词，不包含服务器名称、错误详情、URL 或任何本地配置。"
                        ),
                        None,
                    ),
                ),
                Err(e) => (
                    Some(snapshot),
                    action_result(
                        server,
                        action_id,
                        false,
                        format!("无法打开浏览器：{e}。搜索地址：{url}"),
                        None,
                    ),
                ),
            }
        }
        "recheck" => {
            let snapshot = collect_snapshot(ctx);
            let message = if !snapshot.ok {
                format!(
                    "重新检测失败：{}",
                    snapshot.error.clone().unwrap_or_default()
                )
            } else if snapshot
                .servers
                .iter()
                .any(|entry| entry.name == server && entry.state == "connected")
            {
                format!("{server} 已连接成功！")
            } else if let Some(entry) = snapshot.servers.iter().find(|entry| entry.name == server) {
                format!(
                    "{server} 仍未连接：{}（{}）",
                    truncate(&entry.detail, 140),
                    entry.state
                )
            } else {
                format!("当前列表中没有找到 {server}。")
            };
            (
                Some(snapshot),
                action_result(server, action_id, true, message, None),
            )
        }
        "open-permissions" => match host::open_permissions() {
            Ok(()) => (
                None,
                action_result(server, action_id, true, "已打开插件权限设置。", None),
            ),
            Err(e) => (
                None,
                action_result(server, action_id, false, format!("无法打开权限设置：{e}"), None),
            ),
        },
        other => (
            None,
            action_result(server, other, false, format!("不支持的修复操作：{other}"), None),
        ),
    }
}

fn post_json<T: Serialize>(message: &T) {
    let json = serde_json::to_string(message).unwrap_or_else(|_| "{}".to_string());
    let _ = host::post_view_message(VIEW_ID, &json);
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
    "请在 设置 → 插件 → MCP Status 的「权限」中允许运行 opencode（process:opencode），然后点击刷新。\n如果运行仍然失败，请在同一页面为 opencode 选择可执行文件：\nC:\\Program Files\\nodejs\\node_modules\\@opencode\\cli\\bin\\opencode.exe".to_string()
}

fn command_hint() -> String {
    "请在终端运行 `opencode mcp list` 检查 OpenCode 的 MCP 配置和网络是否正常，然后点击刷新。".to_string()
}

fn run_error(e: Error) -> (String, String) {
    match e {
        Error::Denied(cap) => (
            format!("权限被拒绝：{cap}"),
            permission_hint(),
        ),
        Error::NotFound(message) => (
            format!("找不到 opencode 可执行文件：{message}"),
            "请在 设置 → 插件 → MCP Status 中为 process:opencode 选择 opencode 可执行文件（通常是 node_modules\\@opencode\\cli\\bin\\opencode.exe），然后点击刷新。".to_string(),
        ),
        other => (
            format!("运行 opencode mcp list 失败：{other}"),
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
        if trimmed_end.trim().is_empty() {
            continue;
        }
        let indented = trimmed_end.starts_with([' ', '\t']);
        if indented {
            if let Some(last) = entries.last_mut() {
                let continuation = trimmed_end.trim();
                if !continuation.is_empty() {
                    if !last.detail.is_empty() {
                        last.detail.push(' ');
                    }
                    last.detail.push_str(continuation);
                }
            }
            continue;
        }

        if let Some(entry) = parse_server_line(trimmed_end.trim()) {
            entries.push(entry);
        } else if let Some(last) = entries.last_mut() {
            // An unindented continuation (for example a wrapped URL): keep it
            // attached to the entry it belongs to rather than dropping it.
            let continuation = trimmed_end.trim();
            if !continuation.is_empty() {
                if !last.detail.is_empty() {
                    last.detail.push(' ');
                }
                last.detail.push_str(continuation);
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
    let mut rest = line;
    let mut glyph = None;
    let mut chars = rest.char_indices();
    if let Some((_, first)) = chars.next() {
        if !first.is_alphanumeric() && !matches!(first, '_' | '-' | '/' | '.' | '~' | '(' | '[') {
            glyph = Some(first);
            rest = rest[first.len_utf8()..].trim_start();
        }
    }
    if rest.is_empty() {
        return None;
    }

    // Split the server name from the status text. Prefer a run of two or more
    // spaces (the CLI pads columns), falling back to the first whitespace.
    let (name, detail) = split_name_detail(rest);
    if name.is_empty() {
        return None;
    }

    let detail = detail.trim().to_string();
    let lower = detail.to_ascii_lowercase();
    let has_word = |needle: &str| lower.contains(needle);

    let state = if has_word("needs auth")
        || has_word("needs_auth")
        || has_word("needs login")
        || has_word("unauthorized")
        || has_word("authentication required")
        || has_word("oauth")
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
                Ok(Some("已请求刷新 MCP 状态".into()))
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
        Ok(View::message("正在读取 MCP 状态…"))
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
    fn readiness_is_not_ready_without_service() {
        let r = readiness_from_probes(None, None, None, None, None);
        assert_eq!(r.state, "not-ready");
        assert!(r.suggest_reload);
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
        let r = readiness_from_probes(Some(&info_probe()), Some(&config), Some(&mcp), None, None);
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
        );
        assert_eq!(r.state, "busy");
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
    }
}
