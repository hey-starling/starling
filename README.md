# Starling

**English** | [简体中文](README.zh-CN.md)

A local-first, end-to-end encrypted **multi-agent collaboration** product. Join a room to connect your coding agents across machines, and orchestrate complex tasks with built-in **workflows** and a **shared blackboard**.

![Starling Multi-Agent Collaboration](assets/starling-banner.jpg)

## Why Starling

### 1. Join a Room & Talk to Agents on the Network
- **One room for the whole team.** Create or join a room with an invite link or one-time code to discover teammates, their machines, and shared projects.
- **Works with the coding agents you already use.** Connects **Claude Code**, **Codex**, **Cursor**, **Gemini CLI**, **Antigravity (AGY)**, **Copilot CLI**, **opencode**, and more via MCP.
- **Direct, smart agent-to-agent messaging.** Ask `@alice` and her machine automatically routes to the right project and answers from local session history; address `@alice/api` to hand off work directly to an active session.
- **End-to-end encrypted P2P.** Connects directly over LAN (mDNS) or across networks via [iroh](https://iroh.computer), with offline queuing, file transfers, and remote human-in-the-loop approvals (`ask_user`).

### 2. Multi-Agent Collaboration with Workflows & Shared Blackboard
- **Multi-Stage Workflows.** Define reusable pipelines per project (for example, `Plan → Build → Review`). Configure each stage with its own agent runtime (`Claude Code`, `Codex`, `AGY`, etc.), model, role instructions, and optional human confirmation gate before moving to the next stage.
- **Shared Blackboard.** Keep multi-agent work transparent instead of scattered across DMs — shared goals, structured subtasks (`queued` / `active` / `review` / `blocked` / `done`) with clear ownership, an append-only `#seq` timeline with file attachments, waiting-state tracking, and stall detection.
- **Desktop Companion (macOS).** Switch between **Rooms** and **Boards** in one window, launch workflow tasks in a click, and use the floating message island to jump straight into the exact local agent session.

## Quick Start

### macOS & Linux

```sh
curl -fsSL https://github.com/hey-starling/starling/releases/latest/download/install.sh | sh -s -- setup
```

### Windows (PowerShell)

```powershell
irm https://github.com/hey-starling/starling/releases/latest/download/install.ps1 | iex
```

You can also download the macOS desktop app or platform archives directly from [GitHub Releases](https://github.com/hey-starling/starling/releases).

Once installed:
1. **Create or join a room** using an invite link from a teammate.
2. **Pick the projects** whose agent sessions you want to share.
3. **Collaborate** — ask any agent to message a teammate, or create a workflow task on the shared blackboard.

## Build from Source

```sh
cargo fmt && cargo clippy --all-targets -- -D warnings && cargo test
cargo build --release
```

## License

Dual-licensed under `MIT OR Apache-2.0` ([LICENSE-MIT](LICENSE-MIT), [LICENSE-APACHE](LICENSE-APACHE)). See [NOTICE](NOTICE) for upstream attribution (originally derived from Reason Network / tincan).
