# 本机 Lead 目录（`lead/AGENTS.md`）

Peerly 在状态目录的 `lead/AGENTS.md` 读取本机项目视图和合作分工，默认路径为 `~/.peerly/lead/AGENTS.md`。已经有文件时，启动和重新加载配置会同步更新「注册项目」，并清理已取消注册项目的合作分工行。

> 执行权限不再写在 `lead/AGENTS.md` 中，已统一收口到 `config.toml` 的 `execution_mode` 开关。详见 [执行权限与审批设计](permissions.md)。

## 文件格式

```markdown
# Lead AGENTS.md

## 注册项目

| 项目 | project_path | 简介 |
|---|---|---|
| warehouse | /work/warehouse | 数仓、指标和商业化分析 |

## 合作同事

| team_id | person | project_path | 合作内容 |
|---|---|---|---|
| TEAM_A | rayxu | /work/warehouse | 和我一起负责商业化分析 |
```

示例中的团队、账号和目录用本机实际值替换。项目名称和简介在 Peerly 的项目设置里维护，项目路径使用 daemon 生成的真实路径。项目改名后合作分工沿用该路径，daemon 观察到项目删除时清理对应行。

合作分工由本人维护。整机来信需要模型选项目时，Lead 只向模型提供该发件账号在当次候选项目中的合作说明。合作分工仅留在本机，不对外广播。旧版本遗留的 `## 权限管理` 段落会被忽略，不影响读取。
