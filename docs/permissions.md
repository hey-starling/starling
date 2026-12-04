# 执行权限与审批设计

本文说明 Peerly 如何控制队友发来的任务在本机执行写操作和常规动作的权限，以及本人如何通过本机弹窗或飞书卡片审批。

## 解决什么问题

之前存在三个问题：

1. **没有统一的执行开关**：以前把 `read_zentor_retention`、`modify_online_dashboard`、`update_peerly` 硬编码成 `LeadAction` 枚举，并在 `lead/AGENTS.md` 里单独写表；这既覆盖不了日常协作（比如改代码、跑测试、升级 Peerly），又留下很多特例代码路径。
2. **飞书只能看、不能批**：人不在电脑前时，飞书卡片只能提醒或跳转到原电脑，无法直接在飞书里点「批准 / 拒绝」。
3. **外部写任务容易和本机分支撞车**：队友发来改代码任务时，新开会话如果直接在主工作区改文件，容易把本人正在写的代码弄乱。

## 权限模型：一个开关，不留特例

Peerly 只保留一个执行权限开关 `execution_mode`，不按动作名或来源拆特例：

- **只读查询**：始终放开，不经过开关（查代码、查进度、查项目历史、读文档）。
- **写操作与本机常规动作**（在项目目录内改代码、跑测试、建分支/提 PR、通过 `update_peerly` 升级本机 Peerly）：统一走 `execution_mode`：
  - `auto`（默认）：直接执行，不再每次弹窗打断。
  - `review`：执行前先请本人确认（本机弹窗 + 飞书审批卡片），批准后再执行。
- **高危操作**：无论开关是 `auto` 还是 `review`，都要求先请本人批准。高危操作包括：
  - 访问项目目录以外的文件，或读取 `.env`、密钥、令牌、凭证；
  - 强推 `main`、线上发布、修改生产数据库；
  - 不可逆删除数据或目录；
  - 修改 Peerly 权限、团队成员或配置。

## 实际强制边界（如实说明）

Peerly 不代理 Agent 在宿主内运行的每一条 shell 命令，因此当前分为**代码/宿主硬拦截**、**工作区隔离**和**提示词约束**三部分：

- **代码 / 宿主硬拦截（模型无法绕过）**：
  1. **宿主自身沙箱**：Codex / Claude Code / AGY 的目录和命令沙箱由宿主执行（包括 Codex `workspace-write` 对 `.git` 的只读保护），Peerly 只自动放行自身的 MCP 工具和 `send` 命令，不放宽任意 shell 或 `.git` 写权限。
  2. **`update_peerly` 审批门禁**：由 daemon 直接检查全局 `execution_mode`；`review` 模式下，任何会话调用 `update_peerly`（无论是否传入 `about`）都必须经本人点「批准」（`Answer::Approved`）才会触发更新。
  3. **自动接待会话（`reception`）**：代码硬禁止调用 `ask_user` 和 `update_peerly`。
- **工作区隔离（防误碰主分支，非安全沙箱）**：
  - 外部来信新开的非接待项目会话默认在独立 `git worktree` 中运行，避免直接改动主工作区正在开发的分支。但 worktree 与主仓库共用 `.git`，它不是安全沙箱，实际写权限边界仍由宿主沙箱决定。
- **提示词约束（依赖接收会话的模型遵守）**：
  - 项目内改代码、跑命令在 `review` 模式下先问本人，以及上述高危操作在任意模式下先调用 `ask_user`，目前通过来信来源说明告知模型，daemon 尚未对宿主内的每条 bash 命令做拦截。如需对高危 bash 命令做代码级硬拦截，后续需通过宿主 `PreToolUse` hook 接入。

## 数据怎么存

权限配置保存在 `~/.peerly/config.toml`：

```toml
# 全局默认执行权限：auto（默认，可省略）或 review
execution_mode = "auto"

[[project]]
path = "~/code/my-app"
# 可选的项目级覆盖：不写表示跟随全局；也可设为 "auto" 或 "review"
execution_mode = "review"
```

- `Config::execution_mode_for(project)`：有项目级设置就用项目级的，否则用全局 `execution_mode`。
- 本机级动作（如 `update_peerly` 升级本机 Peerly）不设专门配置，直接读取全局 `execution_mode`。
- 桌面端在「设置 → 通用 → 执行权限」修改全局开关，在每个项目的「设置 → 执行权限」里设置项目级覆盖。
- 原 `lead/AGENTS.md` 中的 `## 权限管理`、`LeadAction`、`propose_lead_rule` 和 `reply_lead_retention` 已移除；`lead/AGENTS.md` 仅保留 `## 注册项目` 和 `## 合作同事`（用于 Lead 选项目）。旧磁盘文件里残留的 `## 权限管理` 段落读取时会被忽略，不会报错。

## 审批怎么流转

1. 当需要本人确认时（`review` 模式下的写操作/升级，或任意模式下的高危操作），Agent 调用 `ask_user`（或 `update_peerly` 内部调用 `ask`）。
2. daemon 创建一条带唯一 `request_id` 的待审批记录：
   - 本机有屏幕时，弹出原生审批面板；
   - 如果飞书已就绪且开启回调（`ready && callback_ready`），同时发出一张带「批准」和「拒绝」两个签名按钮的飞书卡片（`CardOperation::ApproveAsk` / `CardOperation::DenyAsk`）。
3. 飞书回调沿用现有的 BLAKE3 签名校验（核对 `app_id`、`open_id`、`team`、`operation`、`request_id`）。本人点击「批准」或「拒绝」后：
   - daemon 通过统一的 `finish_ask` 路径把结果写回 `asks`，自动关闭本机还没关的原生弹窗，防止重复处理；
   - 如有 `about` 关联消息，照旧向原发件方回传签名的 `Approval`；
   - 等待中的 `ask_user` / `update_peerly` 立即拿到结果继续执行或中止。

## 默认 Worktree 隔离

当本机为外部来信新开非接待项目会话时（`resume.is_none() && conversation.is_none()`）：

- 如果项目目录是 Git 仓库，daemon 默认在 `<state_home>/worktrees/<project>-<short-id>` 创建独立 worktree，优先从默认远端分支（`origin/HEAD` → `origin/main` → `origin/master`，都没有时再看本地 `main` → `master` → `HEAD`，不触发联网 `fetch`）切出新分支 `peerly/<short-id>`。该 worktree 基于分支提交创建，**不包含**主工作区尚未提交的本地改动，也不会碰本人当前分支。
- 启动提示词会告知 Agent 当前处于独立 worktree 以及主工作区路径：遇到「进展怎么样」等只读问题时，优先查项目历史（`history_overview` / `history_search`）并只读查看主工作区状态；改代码时在当前 worktree 内修改。如果宿主沙箱将 `.git` 设为只读（例如 Codex `workspace-write`）导致无法 `git commit`，Agent 会把改动留在 worktree 中并回报路径与改动摘要，由本人审阅后提交或提 PR。
- 同一条消息重试时，如果对应的 worktree 目录已存在且属于同一仓库，直接复用该 worktree，不会悄悄回退到主工作区。
- 该 worktree 路径会写入会话记录（`Started.cwd`），同一往来的后续消息恢复会话时继续留在同一个 worktree。
- Peerly 原有的项目归属判断（`config::spots`）会自动把 worktree 归回主仓库对应的已注册项目；Codex 信任目录判断也会同时认可主仓库的信任状态。
- **自动清理**：创建新 worktree 时，daemon 会先收集所有活跃会话（`live`、`starting` 及 24 小时内新建的 `Started` 会话）占用的目录并跳过它们；仅回收不在占用列表、超过 24 小时、工作区完全干净且相对本地默认分支没有新增提交的旧 `peerly/*` worktree 与分支。有未提交改动或未合并提交的 worktree 绝不会被清理。
- 如果项目目录不是 Git 仓库，或者创建 worktree 失败（例如刚 `git init` 还没有 commit），则回退到原项目目录。
