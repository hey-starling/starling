<!-- reviewed-through: 25d235a (2026-12-06 21:43 +0800) -->
# 合并后的教训

大部分改动由 agent 写、agent 合。每天合进 main 的改动都会复盘一遍（`nightly-review`），找出返工的、不该合的、验证太薄的，结论记在这里。改代码前先读。每条是一句规则，后面是证据；Seen 记它出现过的日子。同一条在 3 个不同的日子出现，就升级到 [验收规则](.agents/rules/acceptance.md)。

2026-12-05 到 2026-12-06（`240dccb..25d235a`，含 #13、#14、#15、#16、#19、#22、#23、#21、#20 共 9 个业务/工程 PR，及上轮复盘 PR #12）：#13 将 macOS 断言修复与 `AGENTS.md`「不在本地跑单测」绑在一个 PR 且省略验证一节，也未同步修订 `.agents/rules/acceptance.md` 第 2 条造成两份规则口径冲突；#16 清理 GUI 品牌文案时因 `web.rs`/`acceptance.py` 写死 `<title>Peerly</title>` 触发 CI 失败，经 `d7715f7` 删除标题断言后通过，且未写 `fmt/clippy` 与实机验证；#23 在 `test (windows-latest)` 与 `test (ubuntu-24.04)` 完成前 23–24 秒提前合并；#21 仅手动信任主目录自测而未在看板 linked worktree 实测，漏掉 `git.root` 指向工作树自身导致仍只读（引发 #24）；做得好的是 #14 补回 `.team` 签名校验使 `v1.0.45` 发版成功，#19、#20、#22 均写清去掉改动会失败的测试、本地检查及未跑项去处。

## Peerly 与灵动岛

**改 Peerly 更新、重启或系统工具调用时，在真实 LaunchAgent 环境（最小 `PATH`、正式包原地替换）里走完完整更新链路。**
- 94525e5（#290）：v1.0.34 窗口「检查更新」安装 v1.0.35 报 `ENOENT`——macOS LaunchAgent 的 `PATH` 不含 `/usr/sbin`，按名调用 `spctl` 找不到，改为 `/usr/sbin/spctl`。
- 25c38a5（#300）：Peerly 原地更新自动重启后主界面报「未连接」且重试无用——旧 daemon 在 `net.shutdown()` 排空 2.5–3.1s 期间仍保留 `network.sock` 响应 `Request::Gui`，新窗口抢先连上即将退出的旧端口。
- Seen 2×（2026-11-24, 2026-11-25）

## 测试

**用假 CLI 的测试要接住代码会发出的每条命令，删临时目录前等后台任务做完。改了会调外部命令的路径，把用到这个假 CLI 的测试都找出来一起改。**
- 783451c（#236）漏改 2 条接待测试的假 Codex `QUEUES`，后台 `queue --help` 探测在已删目录里卡死，1.0.26 发版 `Test (macOS)` 卡 20 多分钟取消。Fixed in 93053f1（#239）。
- Seen 1×（2026-11-05）

**异步测试的轮询循环必须同时检查任务是否已结束或设超时，跨平台测试不能假设无头环境都有本地弹窗命令。**
- 63c6dae（#327）：`daemon::update::tests::update_peerly_in_review_mode_requires_approval_even_without_about` 在无头 `ubuntu-24.04` 上因无 `notify-send` 且 `about=None` 导致被测任务直接报错退出，测试 `loop` 死等 `d.asks` 永不返回，将 PR（run `46277599130`）与 `main`（run `46281026356`）的 Ubuntu CI 拖卡 6 小时取消。Fixed in b42ddbb（#330）。
- Seen 1×（2026-11-29）

**新增测试套件时同步接入 `.github/workflows/ci.yml`，不让未进 CI 的测试在 `main` 上静默腐烂。**
- 72b5070（#307）弄坏 `tests/room_projects_gui.test.cjs` 2 条用例、41ac4d8（#312）弄坏 `tests/feishu_gui.test.cjs` 9 条用例，因 `.github/workflows/ci.yml` 当时只跑部分前端套件而直接合进 `main`。
- 做得好：d8d1a0f（#321）修好回归并把全部 6 套前端测试与 `scripts/test-peerly-message-links.py` 接入 CI。
- Seen 2×（2026-11-25, 2026-11-26）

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

## 已升级为规则

在三个以上不同的日子出现过；规则和证据在 [验收规则](.agents/rules/acceptance.md)，每次评审都查。

- **CI 在当前 head 上跑完、全绿再合**（10-27, 10-28, 10-29, 11-02, 11-05, 11-23, 11-24, 11-25, 11-26, 11-27, 11-29, 12-01, 12-04, 12-05, 12-06）
- **改了 Claude Code、Codex 或 AGY 看到、显示的东西，在真实宿主里跑过再合**（10-27, 10-29, 11-02, 11-23, 12-05）
- **同一条规则只有一条代码路径：改判断时 grep 出所有调用点一起改，不留"X 照旧"的例外**（10-28, 11-03, 11-04, 11-23, 11-24）
- **列为"没跑"的检查要有人接：能在合并前跑的跑完再合；写明的合并前提核实了再合**（10-28, 11-03, 11-04, 11-06, 12-05）
- **改 Peerly 桌面端或灵动岛的共用控件与交互时，在真实界面里把用到它的每种情形都点一遍、停一遍**（11-02, 11-04, 11-29）
- **一个 PR 一件事：搬目录、改名或大跨度功能拆开合，不把多件独立改动或重构与改行为绑在一起；合 main 解过冲突后重跑验证并改正文**（11-06, 11-29, 12-04, 12-05）
- **测试断言行为、状态与协议结构，不断言展示文案、品牌名、HTML 标题、图标或动画参数**（11-02, 11-25, 12-06）
- **验证写到别人能复查：会失败的测试写出失败时的现象，跑了什么、没跑什么及原因与去处逐条写全**（11-03, 12-04, 12-05, 12-06）
