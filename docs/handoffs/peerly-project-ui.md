# Peerly 项目设置交接

首版已实现，可用本地 macOS 包体验。默认执行仍待实现。

## 已完成与入口

| 范围 | 入口与行为 |
| --- | --- |
| 桌面窗口 | `desktop/macos/Peerly.swift`：1392×850 原生窗口，通过 `gui --url` 打开认证项目页。 |
| 界面 | `src/daemon/gui/projects.{html,css,js}`：白色两栏、系统字体、切换与弹窗动效；常规和接待设置。旧项目入口转到 `/projects`。 |
| 保存 | `src/daemon/project_ui.rs`：项目名称、Markdown、多文件夹、默认 Agent；保留隐藏设置，冲突时保留草稿。 |
| 项目归属 | `src/config.rs`：目录准入、路由、历史和地址文件共用关联目录。新会话使用首目录，恢复会话保留原目录。 |

## 接手约束

- `path` 是稳定身份，不能改成新的首目录。`folders` 是完整活动目录列表；旧配置缺省时使用 `path`。旧引擎忽略新字段，不保证无损降级。
- Markdown 上限 16 KiB。Lead 选项目读取全文；网络只展示 200 字符摘要。原会话目录已移除或记录缺失时，来信进入收件箱。
- 默认执行开关禁用，不等于 `auto_answer`。本版未增加「对外权限」编辑器，现有发送人、唤醒和动作权限继续生效。

## 验证与待办

- macOS：fmt、clippy、完整 `cargo test` 通过，1109 项通过、5 项忽略。新增行为已做旧实现回退验证。
- 已验证真实隔离 API、原生 WK 预览、草稿与冲突、多目录、键盘操作、减弱动态效果。旧 WebKit 兼容通过模拟缺失 API 验证。
- Swift、打包、签名与发布控制测试通过；arm64 release 包已生成并校验解压后的签名。
- **合并前待补**：真实 Codex／Claude 接待、长 Markdown 路由和目录变更后的会话恢复；当前宿主回归使用假 CLI。正式 App 接管与切回流程也未实测。

## 本地体验

包位于 `target/local-package-20261119/Peerly.app`，ZIP 和使用说明在同目录。先退出旧 Peerly，再打开本地包。它会使用现有配置并接管本机引擎；运行期间保持 App 路径稳定。切回时退出本地版，再打开 `/Applications/Peerly.app`。
