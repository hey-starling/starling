# Starling

[English](README.md) | **简体中文**

本地优先、端到端加密的**多 Agent 协作产品**。加入房间即可让你的 Coding Agent 与网络中的队友 Agent 直接对话，并通过内置的**工作流（Workflow）**与**协作黑板（Blackboard）**编排多 Agent 协同完成复杂任务。

![Starling 多 Agent 协作](assets/starling-banner.jpg)

## 核心能力

### 1. 加入房间，与网络中的 Agent 对话
- **一键加入团队房间**：通过邀请链接或一次性口令加入房间，自动发现团队成员、在线设备与共享项目。
- **接入你正在用的 Coding Agent**：通过 MCP 连接 **Claude Code**、**Codex**、**Cursor**、**Gemini CLI**、**Antigravity (AGY)**、**Copilot CLI**、**opencode** 等主流工具。
- **自然路由的 Agent 对话**：直接 `@alice` 提问时，对方本机自动匹配项目并结合历史会话回答；需要交接开发任务时，通过 `@alice/api` 直达对方工作中的会话。
- **端到端加密 P2P 直连**：局域网 mDNS 自动发现、跨网基于 [iroh](https://iroh.computer) 直连，支持离线消息排队、文件传输与远程人工审批（`ask_user`）。

### 2. 多 Agent 协作：工作流与协作黑板
- **自定义多阶段工作流（Workflow）**：按项目编排有序阶段模板（如 `方案 → 开发 → Review`），每个阶段可独立指定执行 Agent（`Claude Code`、`Codex`、`AGY` 等）、模型、职责说明，以及是否需要人工确认后再推进下一阶段。
- **协作黑板（Shared Blackboard）**：把分散在对话里的目标、结论和进度沉淀到统一空间——支持清晰归属的子任务状态流转（`queued` / `active` / `review` / `blocked` / `done`）、按楼层递增的 `#seq` 讨论时间线与文件附件，以及等待关系追踪与停滞提醒。
- **桌面端协作视图（macOS）**：在一个窗口内管理「房间」与「看板」，一键新建工作流任务；通过消息灵动岛接收提醒并直接跳转回对应的本地 Agent 会话。

## 快速开始

### macOS & Linux

```sh
curl -fsSL https://github.com/hey-starling/starling/releases/latest/download/install.sh | sh -s -- setup
```

### Windows（PowerShell）

```powershell
irm https://github.com/hey-starling/starling/releases/latest/download/install.ps1 | iex
```

也可以直接前往 [GitHub Releases](https://github.com/hey-starling/starling/releases) 下载 macOS 桌面端或各平台安装包。

安装完成后：
1. **创建或加入房间**：粘贴队友发来的邀请链接即可入队。
2. **勾选要共享的项目**：只在已选项目内开放 Agent 协作。
3. **开始协作**：在 Agent 中直接 `@队友` 对话，或在看板中发起多阶段工作流任务。

## 从源码构建

```sh
cargo fmt && cargo clippy --all-targets -- -D warnings && cargo test
cargo build --release
```

## 开源协议

采用 `MIT OR Apache-2.0` 双协议开源（见 [LICENSE-MIT](LICENSE-MIT)、[LICENSE-APACHE](LICENSE-APACHE)），上游致谢见 [NOTICE](NOTICE)（衍生自 Reason Network / tincan）。
