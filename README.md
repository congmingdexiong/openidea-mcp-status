# MCP Status — OpenIDEA Plugin (OpenCode-only)

English | [简体中文](README.zh-CN.md) | [日本語](README.ja.md)

**OpenCode-only plugin.** This plugin is built specifically for [OpenCode](https://opencode.ai/docs/): it queries the `opencode` CLI and its local service to report MCP connection status and session readiness. It does not read, manage, or monitor MCP servers for any other tool or agent, and it does nothing without OpenCode installed.

**Compatible with OpenCode v1 and v2.** The plugin runs `opencode --version` (cached for 10 minutes) and adapts its probes: on v2 it reads the background service API (`opencode api GET /api/...`) and uses `opencode reload` / `opencode service restart` for repairs; on v1 — which has no background service API or those commands — readiness is derived from `opencode mcp list` and repair guidance says to restart the session (or `opencode serve`) instead of dead-end v2-only commands. On a CLI too old to probe, the banner explains the upgrade path (`opencode upgrade`).

In the OpenIDEA right sidebar, it shows **OpenCode session readiness (READY / loading / busy / not ready)** and the **connection status of each MCP server**, with failure diagnosis and one-click repair guidance.

- Top banner tells you whether the current session is ready for a question: `READY · ready to ask` / `LOADING · loading configuration…` / `BUSY · the current session is replying` / `NOT READY · OpenCode service is not ready`
- Below it, every MCP server is listed with its connection status, error details, repair steps, and automatic refresh
- Automatically checks every **10 minutes** by default; click **Refresh** or **Re-check** to check immediately. While the panel is not READY (or right after a repair action) it re-probes every few seconds, and focusing the window re-probes immediately if the last check is stale
- Panel UI available in **Chinese, English, and Japanese**: pick the language from the selector in the panel toolbar; the choice is remembered for future opens and can be changed at any time

## Requirements

| Dependency | Notes |
| --- | --- |
| OpenIDEA | `0.1.63` or later (plugin API `^1.26`) |
| OpenCode | `opencode` installed and on `PATH` ([install OpenCode](https://opencode.ai/docs/)) |
| Rust (only to rebuild) | Needs the `wasm32-wasip2` target; **not needed to install** — the prebuilt `dist/plugin.wasm` is included in this repository |

## Installation

### From the marketplace (recommended)

In OpenIDEA open **Settings → Plugins → Available**, search for `mcp` or `MCP Status` (ID: `congmingdexiong.mcp-status`, publisher: `congmingdexiong`) and click Install.

### One-line install (PowerShell)

Run in **Windows PowerShell**:

```powershell
irm https://raw.githubusercontent.com/congmingdexiong/openidea-mcp-status/main/install.ps1 | iex
```

The script will:
1. Clone this repository to `%USERPROFILE%\.config\openidea\plugins\mcp-status`
2. Register that path in `%APPDATA%\ai.l0ng.openidea\plugins\links.json` (OpenIDEA's "Linked development plugin" mechanism)
3. Ask you to restart OpenIDEA

After restarting OpenIDEA, open the **MCP Status** panel in the right sidebar (or click `MCP Status` in the status bar). On first use OpenIDEA asks for permission:
- Allow `process:opencode` (used to run `opencode mcp list` and read-only `opencode api GET ...`)
- Allow `project.read` (used to read the current project's root path)

When prompted, pick your local `opencode` executable (usually `opencode.CMD` or `node_modules\@opencode\cli\bin\opencode.exe`). If you dismissed the dialog, re-grant it in **Settings → Plugins → MCP Status → Permissions**.

### Manual install (same steps)

1. Clone the repository:
   ```powershell
   git clone https://github.com/congmingdexiong/openidea-mcp-status.git "$env:USERPROFILE\.config\openidea\plugins\mcp-status"
   ```
2. Edit `%APPDATA%\ai.l0ng.openidea\plugins\links.json` and add the path above to the `paths` array (use forward slashes), for example:
   ```json
   {
     "paths": [
       "C:/Users/<your-username>/.config/openidea/plugins/mcp-status"
     ]
   }
   ```
3. Restart OpenIDEA, open the panel, and grant permissions when prompted.

### Uninstall

Remove the path from `links.json`'s `paths` array and delete the cloned directory. If installed from the marketplace, uninstall it from **Settings → Plugins → Installed**.

## Permissions (why each capability is requested)

This plugin asks OpenIDEA for the following capabilities, all used only to display OpenCode status and remember your language choice. It has no network access, no file writes, and reads no credentials.

| Capability | Purpose | Fixed commands it runs |
| --- | --- | --- |
| `process:opencode` | Read OpenCode MCP connection status and session readiness | `opencode --version` (detect v1/v2), `opencode mcp list`, `opencode api GET /api/info`, `/api/config`, `/api/mcp`, `/api/session/active` (v2 only); additionally `opencode debug config`, `opencode reload`, `opencode service restart` only when you trigger a repair action (v2 only; on v1 the guidance is to restart the session instead), and `opencode mcp auth <server>` opened in the integrated terminal for you to complete authorization |
| `project.read` | Find the current project root path so commands run in that project directory and sessions can be matched per project | No file contents are read |
| `storage` | Remember the panel language you choose (中文 / English / 日本語) | None |

> **About the "High risk" warning shown by OpenIDEA:** OpenIDEA labels every `process:<program>` capability as High risk with the fixed text "Run `<program>` — equivalent to running arbitrary code on this machine". That warning comes from the host for any plugin that launches an external program; it cannot be lowered by a plugin. This plugin only invokes the fixed `opencode` commands listed above, never arbitrary commands, and never writes to your project. Its source is public under the MIT license.

The plugin requests no `network:` capability. All command arguments are fixed literals or whitelisted server names from `opencode mcp list` (never raw user input), and it never reads or transmits environment variables such as `GITHUB_PERSONAL_ACCESS_TOKEN`.

**About the "Search for a solution" button (the only action that opens an external website):** only when clicked by you, the plugin opens `https://www.bing.com/search?q=...` in your system browser. The query is one of a set of **fixed generic keywords** (for example `opencode mcp server connection refused troubleshooting`), chosen only from a coarse failure category. It **never contains** MCP server names, raw CLI error text, private endpoint URLs, tokens, or any local configuration. Before opening the browser the plugin shows the exact keywords and destination site (Bing). The plugin itself makes no network requests and never reads anything from your browser.

## How readiness (READY) is determined

The panel combines these read-only commands, using the already-approved `opencode` executable:

| Command | Purpose |
| --- | --- |
| `opencode api GET /api/info` | Whether the background service is alive |
| `opencode api GET /api/config` | Whether configuration finished loading |
| `opencode api GET /api/mcp` | Whether any MCP server is still `pending` (initializing) |
| `opencode api GET /api/session/active` | Whether a session in this project is currently generating a reply |
| `opencode mcp list` | Connection status and error details for each MCP server |

- Service online + config loaded + no `pending` MCP + session idle → **READY · ready to ask**
- Any `pending` MCP or config not yet loaded → **LOADING** — wait before asking, to avoid errors from unready configuration
- A session is generating → **BUSY**
- Service unavailable → **NOT READY**

> Note: an MCP server shown as `failed` (for example because a local Chrome extension bridge is not running) does not block READY; it is listed as a hint and does not prevent asking questions.

## Rebuild from source (optional)

The repository includes `dist/plugin.wasm`, so rebuilding is usually unnecessary. To rebuild after changes:

```powershell
rustup target add wasm32-wasip2
cargo test
cargo build --release --target wasm32-wasip2
Copy-Item target\wasm32-wasip2\release\openidea_plugin_mcp_status.wasm dist\plugin.wasm -Force
```

OpenIDEA hot-reloads linked plugins when files change; restart OpenIDEA if the change does not appear.

## Repository layout

```
plugin.toml             Plugin manifest (ID, name, permissions, view, status bar)
dist/plugin.wasm        Prebuilt WebAssembly plugin
web/index.html          Right-sidebar panel UI
src/lib.rs              Plugin logic (Rust)
Cargo.toml / Cargo.lock
vendor/openidea-plugin  OpenIDEA plugin SDK
icon.svg / icon_dark.svg / view.svg
install.ps1             Windows one-line installer
README.md               English README (this file)
README.zh-CN.md         Chinese README
README.ja.md            Japanese README
```
