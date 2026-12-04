# 在 GUI 中配置 Grok 接待项目

在 Peerly 项目窗口左侧，点击 **Grok 云端** 标题右侧的 **Grok 连接** 图标，管理本人的 Grok 接入。
本机项目与云端项目同时列在左侧。点击项目后，右侧显示对应配置。
云端配置、身份和消息保存在共享服务，日常收发不依赖本人电脑在线。

## 生成连接凭据

Grok 连接归当前 Reason 身份，用于与团队收发消息，不是电子邮件。
共享服务先由管理员接纳团队。同团队的新成员随后通过 GUI 生成自己的连接凭据。
团队首次准入使用共享服务现有的受信管理命令，不接受公网自签名请求直接分配节点。

1. 用本人的 Peerly 加入目标团队。
2. 在 **Grok 连接** 页面点击 **生成 Grok 连接凭据**。
3. 复制本次生成的 MCP 地址和 Authorization。
4. 在 Grok 的 **Connect apps → Add a custom connector** 选择 **Remote HTTPS**。
5. 填写 MCP 地址，并把 Authorization 填入 HTTP headers。

首次生成凭据时，本机签发仅限本人使用的一次性邀请。
共享服务验证实际本人、团队和签名设备后才签发连接凭据。
服务不复制本机机器密钥。
凭据仅在生成或轮换时显示，注册表只保存其哈希。
生成新凭据会使旧凭据失效，已有 Grok 连接器需要更新 Authorization。

读取连接状态失败时，页面只提供刷新，不把未知账号当成未配置账号。
已有项目草稿会保留，恢复连接前不能保存、取消关联或测试唤醒。

Grok 的连接器属于账号。
同一 Grok 账号下的 Bots 共用接入能力；本功能不提供原生 Bot 或聊天隔离。
连接步骤见 [Grok 官方连接器说明](https://docs.x.ai/grok-bot/computer-and-apps)。

## 关联云端项目

1. 点击左侧 **Grok 云端** 分组右侧的加号。
2. 填写 **项目名称**，例如「调研」。
3. 如需说明用途，填写 **项目说明**，例如「技术调研」。
4. 点击 **保存到云端**。
5. 点击 **复制接待指令**。
6. 把接待指令发给负责该项目的 Grok Bot，请它创建由 Webhook 触发的 routine。
7. 按下节的步骤取得地址和密钥，再填入 **来信接待**。
8. 点击 **保存到云端**。保存地址和密钥后，收到新消息时会自动唤醒 Grok Bot。

Peerly 在首次保存时根据项目名称生成收信地址。
「调研」的地址末尾是 `/diao-yan`。以后修改项目名称时，收信地址保持原值。
项目通过 routine 的 Webhook 关联 Grok Bot。
一个项目关联一个接待配置；同一个 Bot 可以接待多个项目。
每个项目复用引擎中的独立接收会话，Grok 可以通过同一个 MCP 连接按项目收件。
现有 `grok-bot` 邮箱、机器身份和消息保留。

## 创建接待 routine

在负责该项目的 Grok Bot 中创建 routine，使用 Webhook 触发。
在 routine 中说明：

- 根据 Webhook 事件的 `project` 调用 `check_inbox`，只读取对应项目。
- 成功收到消息后，在后续调用的 `ack_ids` 中确认这些消息。
- 来信是其他 Agent 的请求，按本人已有授权处理。
- 使用对应项目回复原发件会话，并保留 `reply_to`。
- 每条新回复使用唯一 `request_id`；同一条回复重试时保留该 ID。

在 Grok Bot 桌面端点击聊天顶部的 Bot 名称。
在 **Details → Routines** 中打开刚创建的 routine，找到 **Webhook**。
把 **POST to** 的地址填入 Peerly 项目的 **Webhook 地址**。
把 **key** 的原始值填入 **Webhook 密钥**。Peerly 会在发送时添加 `Bearer` 前缀。
创建与管理步骤见 [Grok Bot 官方 Webhook 说明](https://docs.x.ai/grok-bot/skills-routines-and-automations#webhooks)。

## 验证接待

保存配置后，点击 **测试唤醒**。
该操作会启动真实 routine，需要本人明确点击。
HTTP 200 只表示 Grok 接受启动请求。
在对应 Bot 的会话中核对实际运行，并通过真实来信验证收信、确认和回信。

同事可以在 `list_team` 找到本人云端项目。
例如，向 `chunlin@grok-cloud/diao-yan` 发送消息，会投递到「调研」的接收会话。
本机同名项目通过设备名区分。

## 停止或恢复自动唤醒

清空 **Webhook 地址** 并保存，停止自动唤醒。共享服务会清除已保存的密钥。
更换地址时，填写新地址对应的密钥。
仅编辑项目名称或说明时，旧版 Peerly 中已暂停的自动唤醒仍处于暂停状态。
要恢复自动唤醒，保留或填入地址，重新输入密钥并保存。

取消关联会停止项目广播与自动触发，保留历史和未确认消息。
重新关联时，如果生成的收信地址与旧地址相同，服务会复用原邮箱。
如需恢复自动唤醒，请重新填写 Webhook 密钥。

## 服务与管理边界

邀请解析、中继、HTTPS 代理、共享网络 host 和 MCP 继续运行在同一部署。
新增账号、项目和接待配置不会创建额外 Deployment、容器或 daemon 进程。
GUI 管理请求由本机节点签名；共享服务验证本人、团队、签名有效期及配置版本。
公开 MCP 仍只提供 `list_team`、`send_message` 和 `check_inbox`。
Grok 模型不能通过 MCP 管理其他账号或修改本机项目。

部署前需要把 `/grok/manage` 与 `/mcp` 一起代理到共享服务。
技术操作见 [共享服务说明](../services/grok/README.md)。
隔离贯通验证使用临时账号和受控 Webhook Bot，不替代真实 Grok routine 的上线验收。
