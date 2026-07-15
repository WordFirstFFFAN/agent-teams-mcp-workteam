<p align="right">
  <a href="README.md">English →</a>
</p>

<p align="center">
  <em>一个用 Rust 写的 MCP server，让 Claude Code 或 Codex 担任 AI worker 团队的 Leader——worker 回复实时推送，自带 Web UI 观察整支团队。</em>
</p>

<p align="center">
  <a href="https://github.com/jessepwj/agent-teams-mcp/blob/main/LICENSE"><img alt="License: MIT" src="https://img.shields.io/badge/license-MIT-blue.svg"></a>
  <img alt="Rust" src="https://img.shields.io/badge/rust-1.85%2B-orange.svg">
  <img alt="MCP" src="https://img.shields.io/badge/protocol-MCP-purple.svg">
  <img alt="Tests" src="https://img.shields.io/badge/tests-350%2B%20passing-brightgreen.svg">
  <img alt="Push" src="https://img.shields.io/badge/worker--reply%20%E2%86%92%20lead-%7E50ms-brightgreen.svg">
</p>

# agent-teams-mcp

一个 [MCP](https://modelcontextprotocol.io) server，让 Claude Code 或 Codex session **领导**一支持久化 AI worker 团队。Worker 回复通过 Leader 客户端 Hook 自动注入当前会话；Hook 不可用时消息仍会持久化，可用 `inbox_read` 读取。MCP 与 Web UI 共用单例服务端口，默认团队地址为 `http://127.0.0.1:8786/teams/<teamId>`。

## 本分支修改项

> **二次开发声明**：本仓库基于
> [`jessepwj/agent-teams-mcp`](https://github.com/jessepwj/agent-teams-mcp)
> 的 MIT 开源代码修改，改造基线为上游 `main` 的 `383604c`。本仓库不是上游官方分支；
> 原项目及作者信息见[致谢](#致谢)和 [LICENSE](LICENSE)。

开发分支：`feature/workteam-durable-codex-leader`。相对上游 `main`，本分支完成了以下改造：

- **Leader 角色客户端中立**：Leader 不再绑定 Claude Code；Claude Code 与 Codex 均可担任 Leader，支持自动识别和显式配置覆盖。
- **Codex 中文与 UTF-8 防护**：为受管 Codex Worker 和 Windows 命令 Hook 统一 UTF-8 环境及执行边界，降低中文路径、文件和终端输出乱码。
- **固定端口全局单例**：Team Mode 只使用配置端口（默认 `8786`），禁止失败后扫描或切换备用端口，并提供带进程身份校验的 doctor/repair。
- **以 `teamId` 持久绑定团队**：项目路径、PID、端口和 `projectId` 不再作为持久身份；Leader 客户端或机器重启后仍能找回原团队。
- **Leader 重连与显式接管**：原 `leaderClient + leaderSessionId` 自动重连；其他会话必须通过 generation-checked `team_adopt` 显式接管。
- **Worker 精确恢复**：服务重启把 Worker 标记为 `dormant`，只允许使用已保存的 Claude/Codex 后端 session ID 恢复，拒绝静默创建一份新记忆。
- **Worker 异常退出通知**：意外退出持久化为 `crashed`，向 Leader 报告 team、worker、run ID、时间、原因、日志和恢复动作，且不自动重启。
- **Web 协作界面增强**：三栏顺序调整为“成员｜单 Agent 输出｜主聊天室”；成员按钮与底部 `@` 收件人联动，普通点击单选，Ctrl/Cmd 点击追加或移除。
- **文档与 Agent 提示词同步**：更新 README、AGENTS/CLAUDE、插件 skills、团队生成模板、架构/API/invariant/ADR 和实现计划，确保 Claude/Codex Leader 与 Worker 都能读取新规则。
- **回归验证扩充**：覆盖单例端口、全局路由、Leader 重连、Worker 生命周期、UTF-8、Web 收件人联动和面板重排；完整 Rust CI 与 48 项 Web smoke 测试通过。

## 安装

前提：Rust 1.85+、Node.js 14+。

```bash
git clone https://github.com/jessepwj/agent-teams-mcp
cd agent-teams-mcp
cargo install --path .
team_mode_service install-global
```

然后完全重启要作为 Leader 的客户端。Claude Code 用 `/mcp` 检查 `team-mode connected`；Codex 需要信任当前项目，并重新启动以加载 `~/.codex/config.toml` 和 `~/.codex/hooks.json`。

默认本地运行路径是 `scripts/team-mode-service.ps1 start`，它会启动一个全局 `team_mode_service`，MCP 地址为 `http://127.0.0.1:8786/mcp`。端口由 `--port` 或 `TEAM_MODE_PORT` 固定配置，明确禁止自动换端口。

`install-global` 会把已知的旧 Codex 配置（直接启动 `team_mode_mcp`）迁移成受管的 `team_mode_service relay` 配置块。如果发现无法识别的自定义 `mcp_servers.team-mode` wrapper，它会拒绝覆盖；请先手工删除或合并该配置，再重新安装。从源码目录开发时，还应在重启 Codex Worker 前运行 `cargo install --path . --force --offline --bin team_mode_service`，确保 `PATH` 上的 Relay 与当前代码一致。

> **唯一要记的坑**：改了 `.mcp.json` 或 `.claude/settings.json` 后必须完全重启 CC。`/mcp reconnect` 不会重新加载 hooks。见 [故障排查](#故障排查)。

## 为什么有这个项目

Claude Code 暴露了 MCP tool 调用，但**不**会自动响应 MCP `resources/updated` 通知。官方的 [Channels API](https://code.claude.com/docs/en/channels) 能解决但需要 claude.ai OAuth——很多人用的是 API key。

本项目使用 Claude Code / Codex 的 `Stop` 与 `PostToolUse` Hooks，把 worker 回复推回当前 Leader session：

```
Worker 回复或崩溃
  → service 追加到 .agent-teams/<team>/lead_pending.jsonl
  → Leader 客户端的 Stop/PostToolUse Hook 触发
  → hook 原子排空 per-team 文件,写 stderr,exit 2
  → Leader 收到持久化通知
```

端到端延迟中位数 ~50 ms，不轮询、不烧 token。

## 架构

```
┌───────────────────────────────────────────────────┐
│  Claude Code 或 Codex — LEADER                    │
│  client-neutral relay ──► 127.0.0.1:8786/mcp     │
│  .claude/ 或 .codex/ ──► lifecycle Hooks         │
└──────────────┬────────────────────────────────────┘
               │ Streamable HTTP
┌──────────────▼────────────────────────────────────┐
│  team_mode_service (常驻 localhost daemon)        │
│   • 9 个 MCP tool                                 │
│   • TeamService / MessageService / InboxService   │
│   • Worker 子进程编排器                           │
│   • MCP + Web UI 共用 :8786                       │
│   • 数据存 .agent-teams/<team>/                   │
└──────────────┬────────────────────────────────────┘
               │ spawn
   ┌───────────┼───────────┬──────────────┐
   ▼           ▼           ▼              ▼
 alice       bob        carol         lead-pending
(claude)   (codex)    (gemini)      (per-team 队列)
```

Service 跨 Leader 客户端重连不死，所有 Worker 状态归它管。团队只按全局 `teamId` 绑定，不再绑定临时进程或端口。原 Leader 会话可自动重连；其他会话必须用当前 binding generation 显式调用 `team_adopt`。

## 功能清单

- **9 个 MCP tool** —— `team_create / team_list / team_adopt / team_delete / worker_add / worker_list / worker_remove / send_message / inbox_read`。
- **推送到 lead 终端** —— 回复自动作为 `<system-reminder>` 到达,无轮询。
- **实时 Web UI** (`127.0.0.1:8786/teams/<teamId>`) —— “成员｜单 Agent 输出｜主聊天室”三栏布局、成员与底部 `@` 收件人联动、按发送者着色、`@mention` 高亮、完整 Claude Code / Codex JSONL session 转录、底部 sticky 输入框允许人类介入。
- **Leader 客户端中立** —— Claude Code 和 Codex 都能担任 Leader；自动识别，也可用 `TEAM_MODE_LEADER_CLIENT=claude|codex` 覆盖。
- **多 backend worker** —— `claude-code` / `codex` / `gemini-cli`。
- **严格路由** —— `@mention` 校验、sender 由 caller 身份决定、worker 只能往绑定的 team 发,不可伪造。
- **全局团队身份** —— 一个常驻 service 服务多个项目，所有团队请求统一通过全局 `teamId` 注册表路由。
- **Worker 精确恢复** —— Service 重启把运行中 Worker 标记为 `dormant`；原 Leader 重连时只恢复已保存的后端会话。精确恢复失败会进入 `needs_attention`，绝不静默创建一份新记忆。
- **持久崩溃通知** —— Worker 意外退出会进入 `crashed`，带 run ID、原因和日志写入 Leader 队列，并且不会自动重启。
- **Mid-turn 投递** —— lead 在执行工具时,回复通过 `PostToolUse` hook 在 ~3s 内浮现,无需等 turn 结束。
- **完整 Rust 单测、集成测试和 doctest 回归。**

## MCP tool

| Tool | 必填 | 可选 | 作用 |
|---|---|---|---|
| `team_create` | `name` | `cwd` | 建团,lead member 自动加入。自动开 Web UI。 |
| `team_list` | — | — | 列出全局注册团队、Leader session 状态和 binding generation。 |
| `team_adopt` | `team`, `expected_generation` | — | 把休眠团队显式转交给另一个 Leader 会话。 |
| `team_delete` | `name` | — | 停所有 worker + 删团。返回 `shutdown_failures`。 |
| `worker_add` | `team`, `name` | `adapter`, `model`, `cwd`, `system_prompt`, `env`, `on_existing` | 启 worker。如果 profile 已存在 `on_existing` 必填。 |
| `worker_list` | `team` | — | 列出 `running/dormant/crashed/needs_attention/stopped` 生命周期状态。 |
| `worker_remove` | `team`, `name` | — | 软删,profile 保留。 |
| `send_message` | `team`, `text` | — | 向 team 发消息。`sender` 由 caller 决定。`@mention` 必填。 |
| `inbox_read` | `team` | `limit`, `unread_only`, `auto_ack` | 拉模式 fallback,仅审计用,不是主通道。 |

完整 schema 见 [`.plans/agent-teams-v2/docs/api-contracts.md`](.plans/agent-teams-v2/docs/api-contracts.md)。

## Backend 能力对比

| | `claude-code` | `codex` | `gemini-cli` |
|---|---|---|---|
| 常驻进程 | ✓ | ✓ | — (按 turn 重启) |
| `session_id` 捕获 | ✓ | ✓ (thread.id) | — |
| Web UI 转录 | ✓ | ✓ | — |
| Full-access 模式 | ✓ (`bypassPermissions`) | ✓ (`danger-full-access`) | n/a |
| 多轮记忆 | 原生 | 原生 | 滚动 50 轮窗口 |

Service 重启后的精确恢复支持 Claude Code 和 Codex。Gemini CLI 无法保证后端 session 身份，因此 reuse 会 fail closed 并进入 `needs_attention`。

Windows 上 Claude Code worker 需要 `CLAUDE_CODE_GIT_BASH_PATH`(从常见 Git 路径自动检测,非常规位置请手工设)。Windows MSVC 用户启动 service 前 source `vcvars64.bat` 让 worker 继承链接器,最简单的办法是用 `scripts/team-mode-service.ps1 start`。

受管 Codex worker 默认设置 `PYTHONUTF8=1`、`PYTHONIOENCODING=utf-8`、`LANG/LC_ALL=C.UTF-8`。Windows Codex 的 `PreToolUse` Hook 会把 PowerShell/CMD 命令送入 `utf8-exec`，显式配置控制台和文件命令的 UTF-8 默认值。可用 `TEAM_MODE_CODEX_UTF8_HOOK=0` 禁用命令改写。

## 故障排查

`send_message` 返回成功但 `<system-reminder>` 没到。按顺序排查:

1. **修改 Hook 后完全重启客户端了吗？** Claude 检查 `.claude/settings.json`；Codex 检查 `.codex/hooks.json` 或 `~/.codex/hooks.json`，并确认项目已信任。
2. **Worker 真的回复了吗?** `tail -f ~/.team-mode/runtime/service.log` 应该看到追加到 `lead_pending`。没有 → backend CLI 可能不在 PATH 里。
3. **Stop hook 触发了吗?** `tail -f .agent-teams/.lead-pending-wake.log` 应该有 injection 行。完全无 → hook 没加载 → 回 step 1。
4. **还是不行?** 查看当前 [API/错误契约](.plans/agent-teams-v2/docs/api-contracts.md) 和 [运行时不变量](.plans/agent-teams-v2/docs/invariants.md)，再运行 `team_mode_service --project-root . doctor`。

遇到重复端口、陈旧 runtime 文件、注册表冲突、旧项目 daemon 或 `dormant/crashed` Worker 时，运行 `team_mode_service --project-root . doctor`。`doctor --repair` 会先把旧 daemon 管理的 Worker 迁移为可精确恢复的 `dormant`，再清理已验证或已过期的 Team Mode 元数据；只有同时通过健康响应、runtime 元数据和进程身份校验的活动进程才会被停止，绝不结束无关或身份不明的进程。

## Codex 当 Leader

已支持。`install-global` 会安装 Codex MCP Relay 和 `Stop` / `PostToolUse` / Windows `PreToolUse` Hooks。Leader 客户端识别优先级为命令行参数、`TEAM_MODE_LEADER_CLIENT`、进程树；识别失败时团队仍可运行，但实时推送降级为持久化 inbox。

每次 Codex Hook 成功调用都会写入 `.agent-teams/runtime/leader-hooks/codex-<pid>.json` 心跳。没有心跳不代表消息丢失，Worker 回复仍保留在队列中，可用 `inbox_read` 审计。

## Agent 与维护者上下文

AI Agent 修改 Team Mode 前必须读取根目录中保持字节一致的 `AGENTS.md` / `CLAUDE.md`。当前运行事实以 `.plans/agent-teams-v2/docs/{architecture,api-contracts,invariants}.md` 为准；ADR-033 已取代旧的 PID/项目路径 ownership。项目团队生成提示词的源文件在 `.claude/skills/agent-teams-mcp-setup/`，Leader、team identity、恢复、Hook 或 Worker 行为变更时必须同步更新。

## 开发

```bash
git clone https://github.com/jessepwj/agent-teams-mcp
cd agent-teams-mcp
bash scripts/setup.sh    # 或: powershell -ExecutionPolicy Bypass -File scripts\setup.ps1
cargo test --offline
cargo build --release --bin team_mode_service
```

加新 backend 看 `src/backend/{claude_code,codex,gemini}.rs` 的实现。`AgentLoop` 统一驱动所有 backend。约定见 [`CONTRIBUTING.md`](CONTRIBUTING.md)。

设计文档:
- [`.plans/agent-teams-v2/decisions.md`](.plans/agent-teams-v2/decisions.md) —— 当前 HTTP service + async wake 的 ADR
- [`.plans/agent-teams-v2/docs/architecture.md`](.plans/agent-teams-v2/docs/architecture.md) —— 当前协调器、Hook、身份与恢复架构

## 致谢

本项目派生自 [`github.com/ZhangHanDong/agent-teams-rs`](https://github.com/ZhangHanDong/agent-teams-rs)(MIT, © 2025 Zhang Han Dong),原项目提供核心 runtime、backend、领域模型。本 fork 在其基础上加了:

- Stop hook + `asyncRewake` 推送架构
- 全局单端口 localhost service（跨 Leader 重连不死）
- 实时 Web UI(按发送者着色、session 转录、人类介入)
- per-team 数据布局、统一 `members.json` v=1、caller 身份的 sender
- 全局 `teamId` 路由、后端会话精确恢复、崩溃 Hook、显式 Leader adoption 和 Windows Codex UTF-8 防护

## 许可

MIT —— 见 [`LICENSE`](LICENSE)。
