<!-- reviewed-through: 5d913d3 (2026-12-11 19:03 +0800) -->
# 合并后的教训

大部分改动由 agent 写、agent 合。每天合进 main 的改动都会复盘一遍（`nightly-review`），找出返工的、不该合的、验证太薄的，结论记在这里。改代码前先读。每条是一句规则，后面是证据；Seen 记它出现过的日子。同一条在 3 个不同的日子出现，就升级到 [验收规则](.agents/rules/acceptance.md)。

2026-12-09 晚至 2026-12-11（`7d4a45a..5d913d3`，含 #56、#57、#58、#59、#60、#61、#62 共 7 个业务/发版 PR，以及上轮复盘与清理 PR #54、#55）：全窗口 9 个 PR 在合并前均等完 4 项 CI 且全绿，#56 将 `tests/board_gui.test.cjs` 接入 `.github/workflows/ci.yml`，`v1.0.53`（#57）与 `v1.0.54`（#62）两次发版均一次通过；主要问题是 #56、#58、#59、#60（以及 #61 的新建按钮点击）在未完成真实桌面端目测/点击或真实宿主派发核销前即合入并发版，#58、#59 仍仅引用内部黑板楼层而省略可复查的失败现象与本地命令清单，且 #59 在 `tests/board_gui.test.cjs` 再次写死英文展示文案；此外 #61 在真实工作流看板揭露了 Codex `app-server --managed-daemon` 缓存窗口漏传 `--resume` 及多阶段工作流「按已建任务全 `Done`」误判完工两处隐患；做得好的是 #56、#60、#61，其中 #61 在真实 Codex CLI `0.177.0`/`0.177.1` 跑通 `5/5` 阶段并给出逐项可复查的失败断言与回归测试。

## 宿主与工作流

**对接第三方 Agent CLI 后台守护与缓存机制时，按真实进程与队列消费模型区分交互端与无界面守护进程，不凭 PID 与锁文件存活即省略恢复参数。**
- d3ff53c（#61）：Codex CLI `0.177.0` / `0.177.1` 的共享 `app-server --managed-daemon` 在回合结束后将线程缓存 1–2 分钟且保留 `{id}.lock`，`mail.rs` 3 处旧路径仅用 `codex::still_live` 判定即省去 `--resume`，导致多阶段看板前两阶段快速完成后发往 Lead 的唤醒消息滞留 `queue_1.sqlite` 无人消费；#61 抽出 `codex::interactive_live` 统一区分交互端与 `--managed-daemon`。
- Seen 1×（2026-12-11）

**多阶段按需建任务的工作流不能用「当前已建任务全为 `Done`」推断整体完工，且完工判定必须收成单一函数供所有检测复用。**
- d3ff53c（#61）：`compute_waiting_and_stall` 与 `detect_board_auth_error` 各自以 `!tasks.is_empty() && tasks.iter().all(|t| t.state == BoardTaskState::Done)` 判定完工，导致 5 阶段工作流在前 2 阶段完成（`2/2`）后停滞时既不显示停滞横幅也不提示认证异常；#61 抽出共用 `is_board_work_complete` 统一检查阶段总数与 Lead 收尾楼层。
- Seen 1×（2026-12-11）

## Peerly 与灵动岛

**新增或改造桌面端按钮卡片与自适应栅格时，显式覆写全局 `button` 默认样式（`white-space`、`font-weight`、对齐）并在窄/宽真实视口验证换行、首行对齐与选择器作用域。**
- f771e64（#35）：决策选项按钮继承全局 `button` 的 `nowrap`/加粗且使用 `minmax(220px, 1fr)` 与无作用域 `.board-decision-rec-badge` 样式，合并发版 `v1.0.48` 后导致文案不换行、描述加粗、窄窗溢出及时间线徽章串扰。Fixed in b9a4be4（#37）。
- Seen 1×（2026-12-07）

## 测试

**用假 CLI 的测试要接住代码会发出的每条命令，删临时目录前等后台任务做完。改了会调外部命令的路径，把用到这个假 CLI 的测试都找出来一起改。**
- 783451c（#236）漏改 2 条接待测试的假 Codex `QUEUES`，后台 `queue --help` 探测在已删目录里卡死，1.0.26 发版 `Test (macOS)` 卡 20 多分钟取消。Fixed in 93053f1（#239）。
- Seen 1×（2026-11-05）

**异步测试的轮询循环必须同时检查任务是否已结束或设超时，跨平台测试不能假设无头环境都有本地弹窗命令。**
- 63c6dae（#327）：`daemon::update::tests::update_peerly_in_review_mode_requires_approval_even_without_about` 在无头 `ubuntu-24.04` 上因无 `notify-send` 且 `about=None` 导致被测任务直接报错退出，测试 `loop` 死等 `d.asks` 永不返回，将 PR（run `46277599130`）与 `main`（run `46281026356`）的 Ubuntu CI 拖卡 6 小时取消。Fixed in b42ddbb（#330）。
- Seen 1×（2026-11-29）

**Rust 单元测试创建可执行假脚本时通过子进程（`sh -c`）写入与 `chmod`，不直接在测试进程 `std::fs::write` 后立即执行，避免多线程 `fork` 触发 Linux `ETXTBSY`。**
- a08b07a / 572bbf9（#42 合并后 `main` run `47974759150`）：`src/hosts/codex/app_server.rs` 仍在测试进程直接 `std::fs::write` + `chmod` 写假 `codex` 脚本，导致 `hosts::codex::app_server::tests::what_the_model_alone_is_told_stays_out_of_the_turns_input` 在 `ubuntu-24.04` 报 `Text file busy (os error 26)` 失败（`src/daemon/board.rs` 4 处假 `codex` 脚本亦未改用子进程）。
- 做得好：d4edb5d（#11）在 `src/agy_sidecar.rs` 改用 `sh -c 'cat > "$1" && chmod 755 "$1"'` 消除同类 `ETXTBSY`（`src/daemon/reason.rs` 与 `src/daemon/board.rs` 假 `gh` 脚本亦同）。
- Seen 2×（2026-12-05, 2026-12-08）

**改了只在 macOS 编译或只在发版工作流执行的路径（`#[cfg(target_os = "macos")]`、桌面端、发布与安装脚本及其上游产物格式）时，本地跑完 macOS `cargo test` 与全套发布脚本测试，并核对上下游消费方契约。**
- 4c92720（#6）：将 `brand!()` 切到 `Starling` 并让 macOS CLI 签名回退 Developer ID（`sign-macos.sh` 输出 `team=`），但 PR CI 不跑 macOS `cargo test` 且未同步更新 `scripts/release-control.py`，合并后两次打断 `v1.0.45` 发版：先在 run `47334800316` 红在 `Test (macOS)`（`src/daemon/notify.rs` 与 `src/desktop/tray.rs` 3 处 `Peerly` 断言，Fixed in f52b9d0（#8）），后在 run `47338533003` 红在 `release`（`missing legacy CLI signing evidence`，Fixed in 59b8e02（#9））。
- 240dccb（#11）：修改 `desktop/macos/*.swift` 与 `src/desktop/peerly.rs` 后只跑局部单测并写“待 PR CI 全量跑完”，未在本机跑完整 macOS `cargo test`，遗漏因 `main` 重写而恢复失败的 `notify.rs`/`tray.rs` 3 处断言。
- Seen 2×（2026-12-04, 2026-12-05）

## 验证

**复现和验证必须在真实故障拓扑（如 linked worktree、真实安装形态）中跑通，不能用手动等价配置代替端到端路径。**
- 3b0957d（#21）：为解决看板共享工作树（`.peerly-worktrees/*`）触发 Codex `--read-only`，仅在保存项目时同步主目录到 `~/.codex/config.toml` 并手动信任主目录自测，未在看板 linked worktree 实际跑过，漏掉 `git.root` 在 worktree 内指向工作树自身而非主仓的问题（引发后续修复 PR #24）。
- Seen 1×（2026-12-06）

**修改规则、技能或流程约定文档时，grep 全仓库关联规范与引用并同步更新，不留互相矛盾的两套口径。**
- 769bcbd（#13）：在 `AGENTS.md` 新增「不在本地跑单测，统一交由 GitHub Actions CI 运行」，但未同步更新 `.agents/rules/acceptance.md` 第 2 条（「改了只在 macOS 编译的代码……在本机 macOS 跑 `cargo test` 并写明」），导致两份每次会话必读的规范互相冲突，后续 PR #15、#19、#20、#21、#22、#23 均依 `AGENTS.md` 跳过本地 `cargo test`。
- Seen 1×（2026-12-05）

**禁止在已有 PR 合入后直接强推重写 `main` 历史；若确需重写主干，必须逐一核对重写点之后已合入 PR 的改动是否全部找回。**
- 944c6d6（2026-12-04 23:59 +0800 前后重写 `main` 历史）将 `main` 强推回 #7，导致此前已合入 `main` 的 #8（f52b9d0，修复 3 处 macOS `Peerly` 断言）与 #9（59b8e02，支持 Developer ID `.team` 签名证据）静默丢失，合入 #11（240dccb）并重打 `v1.0.45` 时仍未找回。
- Seen 1×（2026-12-04）

**PR 合并后停止向原分支追加提交；漏合或续改的提交必须基于最新 `origin/main` 重开新 PR。**
- 4e73750（#35）/ ec45338（#43）：逐题拆解评审问题的提交 `f66ccbe` 在 PR #35 合入后才推到原分支，从未进入 `main`，导致 `v1.0.48` 与 `v1.0.49` 持续发出旧版「打回/放行」兜底卡片，直到次日重开 #43 补合。
- Seen 1×（2026-12-07）

## 已升级为规则

在三个以上不同的日子出现过；规则和证据在 [验收规则](.agents/rules/acceptance.md)，每次评审都查。

- **CI 在当前 head 上跑完、全绿再合**（10-27, 10-28, 10-29, 11-02, 11-05, 11-23, 11-24, 11-25, 11-26, 11-27, 11-29, 12-01, 12-04, 12-05, 12-06, 12-07, 12-09）
- **改了 Claude Code、Codex 或 AGY 看到、显示的东西，在真实宿主里跑过再合**（10-27, 10-29, 11-02, 11-23, 12-05, 12-06, 12-07, 12-08, 12-11）
- **同一条规则只有一条代码路径：改判断时 grep 出所有调用点一起改，不留"X 照旧"的例外**（10-28, 11-03, 11-04, 11-23, 11-24）
- **列为"没跑"的检查要有人接：能在合并前跑的跑完再合；写明的合并前提核实了再合**（10-28, 11-03, 11-04, 11-06, 12-05, 12-06, 12-07, 12-09, 12-11）
- **改 Peerly 桌面端或灵动岛的共用控件与交互时，在真实界面里把用到它的每种情形都点一遍、停一遍**（11-02, 11-04, 11-29, 12-06, 12-07, 12-08, 12-09, 12-11）
- **一个 PR 一件事：搬目录、改名或大跨度功能拆开合，不把多件独立改动或重构与改行为绑在一起；合 main 解过冲突后重跑验证并改正文**（11-06, 11-29, 12-04, 12-05, 12-06）
- **测试断言行为、状态与协议结构，不断言展示文案、品牌名、HTML 标题、图标或动画参数**（11-02, 11-25, 12-06, 12-11）
- **验证写到别人能复查：会失败的测试写出失败时的现象，跑了什么、没跑什么及原因与去处逐条写全**（11-03, 12-04, 12-05, 12-06, 12-07, 12-08, 12-09, 12-11）
- **改 Peerly 更新、重启或系统工具调用时，在真实 LaunchAgent 环境（最小 `PATH`、正式包原地替换）里走完完整更新链路**（11-24, 11-25, 12-05）
- **新增或拆分测试套件时同步接入 `.github/workflows/ci.yml`，不让未进 CI 的测试在 `main` 上静默腐烂**（11-25, 11-26, 12-09）
