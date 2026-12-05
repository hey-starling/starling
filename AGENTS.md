# Reason Network
这是一个本地多 agent 协作的应用，它本身并没有自己的agent，他可以连接你的claude code，codex，支持成员在一个局域网内互相发现，互相对话。


## 先读

- 术语以 `docs/glossary.md` 为准。沿用已有术语；新增术语或发现冲突时，更新术语表。
- 结构见 `docs/architecture.md`。贡献约束见 `CONTRIBUTING.md`。
- 非琐碎的功能、跨模块修改、重构、依赖或模块边界、设计评审：先读 `.agents/skills/dev-principles/SKILL.md`，再动手。
- 单点修复：先复现，再修，再验证。
- 改代码前读 `LESSONS.md`：最近合并的改动出过的错，以及能拦住它的规则。合并前按 `.agents/rules/acceptance.md` 逐项交代验证。两份都由 `nightly-review`（`.agents/skills/nightly-review/`）维护：同一条教训在 3 个不同的日子出现，就升级成验收规则。

@LESSONS.md
@.agents/rules/acceptance.md

## 目录职责

| 路径 | 职责 |
| --- | --- |
| `src/main.rs` | CLI 入口与组装。根目录还保留 MCP、hook、IPC 入口及共享配置和工具。 |
| `src/network/` | 团队成员、邀请凭据和链接、中继选择、节点通信。`http` 提供短链接需要的有限 HTTP 请求。 |
| `src/hosts/` | Claude Code、Codex 等宿主适配，以及会话发现和活动读取。 |
| `src/desktop/` | Peerly 启动、桌面窗口 URL 入口、托盘和灵动岛。 |
| `src/daemon/` | 生命周期、团队和消息流程、并发协调。`gui/` 仅保留 Peerly 桌面窗口资源（`projects.{html,css,js}`、`feishu.js`、`grok.js`）。 |
| `src/store.rs`、`src/store/` | 本地数据持久化。 |
| `src/history/` | 宿主历史读取、检索和脱敏。 |
| `src/setup.rs`、`src/setup/` | 安装、宿主集成配置和诊断。 |
| `services/` | 独立部署的邀请服务、中继与反向代理配置。 |

邀请 URL 由 `network::invite::join_url` 生成，中继策略集中在 `network::relay`。Codex 目录由 `hosts::codex::home` 定位，读取会话不依赖安装模块。目录迁移保留现有 `net → Daemon` 回调；未拆分 daemon 的共享状态。

## 开发原则

1. 实现功能逻辑时，优先考虑复用已有函数，或者新增函数注意逻辑抽象。禁止类似逻辑多处实现。
2. 对接第三方 agent，如 Claude Code 或 Codex 时，要尽可能考虑其接口是否官方对外，考虑多版本的兼容性问题。
3. 禁止新增状态或者增加什么拦截配置之类的，不要增加系统复杂度，有需要必须给owner来review
4. 一条规则只有一条代码路径。owner 定的规则对谁都一样，就不要按来源拆分支：会话是 Reason 开的还是用户自己开的、从哪个入口进来，走同一套判断。Codex 和 Claude Code 只在接口不同的地方分开（怎么恢复、怎么读归档状态），判断本身只写一份。改行为时把旧路径并进新规则，不要留"X 照旧按原来的规则"这种例外；确实要分开，先问 owner。
   - 反例：#230 定的规则是"会话没归档就恢复原会话，归档了就新开会话"，实现却只用在用户自己开的会话上，Reason 开的会话照旧走原来的恢复逻辑，不看归档。Reason 开的会话被归档后，回信去恢复它，Codex 报"已归档"，消息进了收件箱（#236 修复）。

## 保持不变

`src/network/net.rs`、`src/network/team.rs`、`src/network/invite.rs` 里的 wire identifier。每台 peer 都在说这些标识。

`src/skill.md` 是发给队友 agent 的 Reason Network 用法。

## 验证

- **不在本地跑单测**：不要在本地执行 `cargo test`，单测与集成测试统一交由 GitHub Actions CI 运行。
- 本地仅做格式化与静态检查：

```sh
cargo fmt && cargo clippy --all-targets -- -D warnings
```

PR 的 macOS job 跑 fmt 和 clippy；macOS 的 `cargo test` 在发布工作流里跑。改了打包或签名脚本时，再跑：

```sh
python3 -B scripts/test-package-macos-app.py
python3 -B scripts/test-sign-peerly.py
python3 -B scripts/test-release-control.py
```
