# MCP Status — OpenIDEA 插件（OpenCode 专用）

[English](README.md) | 简体中文 | [日本語](README.ja.md)

**OpenCode 专用插件。** 本插件专为 [OpenCode](https://opencode.ai/docs/) 设计：通过 `opencode` CLI 及其本地服务读取 MCP 连接状态和会话就绪状态。它不会读取、管理或监控其他工具或智能体的 MCP 服务器；未安装 OpenCode 时插件不会执行任何操作。

**同时兼容 OpenCode v1 与 v2。** 插件会运行 `opencode --version`（结果缓存 10 分钟）并据此调整探测方式：v2 读取后台服务 API（`opencode api GET /api/...`），修复时使用 `opencode reload` / `opencode service restart`；v1 没有后台服务 API 和这些命令，就绪状态由 `opencode mcp list` 结果推导，修复提示改为「重启 OpenCode 会话（或 `opencode serve`）」，不会再给出不存在的命令。CLI 过旧无法探测时，横幅会说明升级路径（`opencode upgrade`）。运行期临时连接/断开按钮与「请求内容」面板依赖 OpenCode v2 的实验性 API，在 v1 上会隐藏，面板会显示提示说明这些功能需要 v2。

在 OpenIDEA 右侧栏显示 **OpenCode 会话就绪状态（READY / 加载中 / 繁忙 / 未就绪）** 与 **MCP 服务器连接状态**，并提供失败诊断与一键修复引导。

- 顶部横幅实时判断 OpenCode 是否可以提问：`READY · 可以提问` / `LOADING · 正在加载配置…` / `BUSY · 此项目有会话正在回复中` / `NOT READY · OpenCode 服务未就绪`
- 下方列出每个 MCP 服务器的连接状态、错误详情、修复步骤与自动刷新。在 OpenCode v2 上每张卡片还有**临时断开 / 临时连接**按钮：仅本次运行有效，不修改配置文件，重启或重新加载后恢复配置状态
- **请求内容**面板列出当前项目活跃或最新会话的**最近 10 次提问**（你点 submit 发送的消息，最新在前），每次提问下展开它触发的模型请求（provider step，一次提问可能因工具调用触发多轮请求）：每次模型请求显示对应的用户问题、发送给服务器的总 tokens、系统提示词/工具定义/对话上下文等拆分、模型输出与缓存命中，携带 MCP 内容的请求会带 `MCP` 标记并列出对应服务器/工具；下方还可展开当前系统提示词与工具定义原文（`core/mcp-guidance` 中嵌入的 MCP 服务器列表会标出）。尚无请求的空会话会显示下一次请求的基线内容。运行期断开**只影响之后新建的会话**：已打开的会话会保留旧指令，面板会明确标出；请新建会话重新提问，再查看这里确认被断开的 MCP 消失、其余 MCP 仍在
- 默认每 **10 分钟**自动检查一次；也可随时点「刷新」或「重检」立即检查。未就绪时（以及修复操作之后）会自动加快到每几秒复查，窗口重新获得焦点且上次检查已过期时会立即重新探测
- 面板界面支持**中文、英语、日语**：在面板顶部切换显示语言，选择会自动记住并在下次打开时沿用，之后可随时再次切换

### 运行时「临时断开 / 临时连接」的作用范围

它相当于 **当前 OpenCode 后台服务 × 当前项目目录** 的运行时开关，不绑定某个 session，也不修改配置文件。面板里也可展开「临时断开 / 临时连接的作用范围」随时查看：

| 范围 | 是否受影响 |
| --- | --- |
| 同一项目目录下之后新建的 task/session（OpenIDEA 或终端默认 `opencode`） | 受影响，不再携带该 MCP 的指令/工具 |
| 点击前已打开的 session（OpenIDEA 或终端） | 可能保留旧指令，直到新建会话 |
| 其他项目目录 | 不受影响（按 `location[directory]` 区分） |
| `opencode --standalone` 或连接到其他 server 的会话 | 不受影响 |
| OpenCode 配置文件 | 不修改 |
| 关闭/重开 OpenIDEA 窗口 | 不恢复（后台服务仍在运行） |
| 点「连接」、`opencode reload`、重启后台服务或重启 OpenCode | 恢复配置中的状态 |

## 前置条件

| 依赖 | 说明 |
| --- | --- |
| OpenIDEA | `0.1.63` 及以上（插件 API `^1.26`） |
| OpenCode | 已安装 `opencode` 并加入 `PATH`（[安装 OpenCode](https://opencode.ai/docs/)） |
| Rust（仅重新编译时需要） | 已安装 `wasm32-wasip2` target；**直接安装不需要 Rust**，仓库已附带编译好的 `dist/plugin.wasm` |

## 安装

### 从插件市场（推荐）

OpenIDEA 中打开 **设置 → 插件 → 可用**，搜索 `mcp` 或 `MCP Status`（ID：`congmingdexiong.mcp-status`，发布者：`congmingdexiong`），点击安装即可。

### 一条命令安装（PowerShell）

在 **Windows PowerShell** 中运行：

```powershell
irm https://raw.githubusercontent.com/congmingdexiong/openidea-mcp-status/main/install.ps1 | iex
```

脚本会自动：
1. 把本仓库克隆到 `%USERPROFILE%\.config\openidea\plugins\mcp-status`
2. 把该路径注册进 `%APPDATA%\ai.l0ng.openidea\plugins\links.json`（OpenIDEA 的「Linked 开发插件」机制）
3. 提示你重启 OpenIDEA

重启 OpenIDEA 后，打开右侧栏 **「MCP 状态」** 面板（或点击底部状态栏的 `MCP 状态`），首次会弹出权限确认：
- 允许 `process:opencode`（用于运行 `opencode mcp list`、只读 `opencode api GET ...`，以及仅在你点击**临时断开 / 临时连接**时运行的 `opencode api POST /api/experimental/mcp/{server}/connect|disconnect`）
- 允许 `project.read`（读取当前项目根目录路径）

在弹窗中为 `opencode` 选择本机可执行文件（通常是 `opencode.CMD` 或 `node_modules\@opencode\cli\bin\opencode.exe`）即可。若当时点了取消，可在 **设置 → 插件 → MCP Status → 权限** 中重新授权。

### 手动安装（等效步骤）

1. 克隆仓库：
   ```powershell
   git clone https://github.com/congmingdexiong/openidea-mcp-status.git "$env:USERPROFILE\.config\openidea\plugins\mcp-status"
   ```
2. 编辑 `%APPDATA%\ai.l0ng.openidea\plugins\links.json`，把上面这个路径加入 `paths` 数组（用正斜杠），例如：
   ```json
   {
     "paths": [
       "C:/Users/<你的用户名>/.config/openidea/plugins/mcp-status"
     ]
   }
   ```
3. 重启 OpenIDEA，打开面板并按提示授权。

### 卸载

从 `links.json` 的 `paths` 中删除该路径，再删除克隆目录即可。若是从插件市场安装的，在 **设置 → 插件 → 已安装** 中卸载。

## 权限说明（为什么需要这些能力）

本插件向 OpenIDEA 申请以下能力，均用于显示 OpenCode 状态与记住语言选择，无网络访问、无文件写入、无凭据读取：

| 能力 | 用途 | 执行的固定命令 |
| --- | --- | --- |
| `process:opencode` | 读取 OpenCode MCP 连接状态、会话就绪状态与请求内容；执行运行期 MCP 临时切换 | `opencode --version`（探测 v1/v2）、`opencode mcp list`、`opencode debug config`、`opencode api GET /api/info`、`/api/config`、`/api/mcp`（按项目位置）、`/api/session/active`、`/api/session/{id}`、`/api/session?limit=10&order=desc&directory=...`、`/api/experimental/session/{id}/context/usage?includeText=true`（仅 v2）；仅在用户点击修复或临时切换操作时运行 `opencode reload`、`opencode service restart` 或 `opencode api POST /api/experimental/mcp/{server}/connect|disconnect`（仅 v2；v1 的引导是重启会话），重新认证时在集成终端打开 `opencode mcp auth <server>` 由用户手动完成授权 |
| `project.read` | 读取当前项目根目录路径，用于把上述命令的工作目录设为该项目并按项目匹配 OpenCode 会话 | 不读取项目内的文件内容 |
| `storage` | 记住你在面板里选择的显示语言（中文 / English / 日本語） | 无 |

> **关于 OpenIDEA 显示的「高风险」警告：** OpenIDEA 对所有 `process:<程序>` 能力统一标为高风险，并固定显示「运行 `<程序>` — 等同于在此计算机上运行任意代码」。这是宿主针对任何会启动外部程序的插件给出的固定提示，插件本身无法调低该等级。本插件只调用上面列出的固定 `opencode` 命令，不会执行任意命令，也不会写入项目文件。源码在 MIT 协议下公开。

插件不申请任何 `network:` 能力；所有命令参数均为固定字面量或来自 `opencode mcp list` 的白名单服务器名（不接受用户输入拼接），不会读取或外传 `GITHUB_PERSONAL_ACCESS_TOKEN` 等环境变量内容。

**关于「搜索解决方法」按钮（唯一会打开外部网站的动作）：** 仅当用户主动点击时，插件会在系统浏览器打开 `https://www.bing.com/search?q=...`。搜索词来自一组**固定的通用关键词**（例如 `opencode mcp server connection refused troubleshooting`），只根据粗略错误类别选择，**绝不包含** MCP 服务器名称、CLI 错误原文、私有 endpoint URL、令牌或任何本地配置。点击后插件会明确显示即将发送的关键词与目标网站（Bing）。插件本身不发送任何网络请求，也不读取浏览器内容。

## 就绪（READY）是如何判定的

面板通过已授权的 `opencode` 执行以下命令综合判断，不需要额外权限（POST 命令仅在你点击临时切换按钮时运行）：

| 命令 | 作用 |
| --- | --- |
| `opencode api GET /api/info` | 后台服务是否存活 |
| `opencode api GET /api/config` | 配置文件是否已加载完成 |
| `opencode api GET /api/mcp?location[directory]=...` | 本项目中是否还有 MCP 处于 `pending`（初始化中） |
| `opencode api GET /api/session/active` | 是否有会话正在生成回复 |
| `opencode api GET /api/session/{id}` | 查询活跃会话所属的项目目录（OpenCode 2.7 的活跃列表不再带目录，因此按会话 ID 查询，只有同一项目的活跃会话才判定为繁忙） |
| `opencode api GET /api/session?limit=10&order=desc&directory=...` | 没有活跃会话时查找本项目最新会话（用于「请求内容」面板；跳过 `opencode-mem-capture` 等内部捕获会话） |
| `opencode api GET /api/experimental/session/{id}/context/usage?includeText=true` | 「请求内容」面板：最近 10 次请求的 token 明细、系统提示词、工具定义、MCP 内容与 token 统计 |
| `opencode api POST /api/experimental/mcp/{server}/disconnect` 或 `/connect` | 本项目的运行期临时切换；不修改配置，重启/重新加载后恢复，仅影响之后新建的会话 |
| `opencode mcp list` | 各 MCP 服务器连接状态与错误详情 |

- 服务在线 + 配置加载完成 + 无 `pending` MCP + 会话空闲 → **READY · 可以提问**
- 有 `pending` MCP 或配置尚未加载 → **LOADING**，此时先不要提问，避免配置未就绪导致报错
- 当前项目有会话正在生成 → **BUSY**
- 服务不可用 → **NOT READY**

> 提示：某个 MCP 显示 `failed`（例如本机没启动 Chrome 扩展服务）不会阻塞 READY，只会作为提示列出，不影响正常提问。

## 从源码重新编译（可选）

仓库已附带 `dist/plugin.wasm`，一般无需编译。如需修改后重新构建：

```powershell
rustup target add wasm32-wasip2
cargo test
cargo build --release --target wasm32-wasip2
Copy-Item target\wasm32-wasip2\release\openidea_plugin_mcp_status.wasm dist\plugin.wasm -Force
```

插件文件改动后 OpenIDEA 会自动热重载；若未生效，重启 OpenIDEA 即可。

## 目录结构

```
plugin.toml            插件清单（ID、名称、权限、视图、状态栏）
dist/plugin.wasm       预编译 WebAssembly 插件
web/index.html         右侧栏面板 UI
src/lib.rs             插件逻辑（Rust）
Cargo.toml / Cargo.lock
vendor/openidea-plugin OpenIDEA 插件 SDK
icon.svg / icon_dark.svg / view.svg
install.ps1            Windows 一键安装脚本
README.md              英文 README
README.zh-CN.md        中文 README（本文件）
README.ja.md           日文 README
```
