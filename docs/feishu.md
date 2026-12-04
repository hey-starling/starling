# 飞书通知（内部试用）

在 Peerly 窗口的左栏，打开「通知」，点击飞书一行的「连接」。用大陆飞书扫码并确认创建本人专用机器人。本机通过飞书设备码注册接口取得 App ID、Secret 和本次扫码人的应用内 open_id，自动写入当前状态目录的 `config.toml`。注册请求只申请 `im:message:send_as_bot`，不申请通讯录、应用信息、收消息或用户身份权限；没有用户 OAuth 回调、长连接或 CLI 凭证导入。

二维码在本机生成，不调用第三方二维码服务。Secret、设备码及应用 token 不返回页面，也不放入日志、进程参数或 P2P。配置以原子替换方式写入，保留其他字段和注释，Unix 文件权限为 `0600`。失败或取消的注册不会替换现有绑定；返回完整有效凭证后才保存新绑定，新绑定尚未就绪。

凭证保存后会自动给本次扫码本人发一张无敏感内容的测试卡。只有飞书确认发送成功，且本人在本地页点击「我已收到测试卡，启用通知」，才会标记通知就绪。页面不能代替企业审批：机器人能力须启用并发布，本人须在可用范围内，发信权限和应用状态须生效；企业要求审批时，按飞书和管理员的要求处理，再回来点「发送测试卡」。不根据注册成功推断这些前提已经满足。

取消会停止本次轮询或测试；已被飞书接受的创建或发信不能撤回。「断开本机飞书通知」删除本机绑定并停止后续通知，飞书应用仍由本人在开发者后台管理。重连产生新应用，旧应用不自动迁移或删除。

## 通知和原线程

daemon 在线且绑定就绪时，通知本机当前团队内等待本人处理的消息、有关联 Reason 消息的未答提问，以及显式 `notify`。未答提问使用实际提问会话，不依赖桌面 `interrupt`。桌面已看过或已提醒不抑制飞书；采集不调用带心跳和桌面历史边界副作用的 Attention 入口，也不写 `desktop_reminders`。

消息只发经过现有脱敏处理的短摘要，并标明源电脑。每次进程内按事项原因去重；同一待办同时带显式通知只发送一张，提问也覆盖它当时的消息提醒原因。失败只记固定脱敏日志，不排离线队列，不重试该事项；daemon 重启可能再次提醒仍有效的事项。通知不阻塞 Reason 的原消息投递。

在源 Mac 上启用通知后，点「启用单击跳转」，用飞书扫码为同一个机器人添加 `card.action.trigger` 卡片回传交互。已在飞书启用该回调时，可以直接点「发送跳转测试卡」。点收到的测试卡后，Peerly 收到本人点击才会记为跳转就绪。测试卡不会打开会话。企业若要求审批或启用长连接回调，请在开发者后台完成再测试。

启用后，Peerly 发出的卡片带有消息入口。飞书通过长连接把点击交给源 Mac。后台核对当前绑定、本人身份、团队与消息归属后，使用本机消息入口解析会话。消息还在交接时，Peerly 等待接收会话就绪。已有原会话时打开原会话，未分配的收件箱消息按现有规则交给 Codex，需要时在源 Mac 选择项目。手机和电脑的点击均在在线的源 Mac 执行。飞书不会打开网页。打开会话不会批准、回复或完成原消息。

旧卡片仍使用发出时的按钮。独立命令行安装可继续使用已定位的桌面原会话按钮。回调只接收本人对通知按钮的点击，不订阅飞书聊天消息。

## 隔离试用

保留已有安装和 daemon，另用源码二进制及临时目录；不要运行 setup、init 的宿主安装步骤或安装发布版。以下命令不使用真实 `~/.peerly`、Codex 或 Claude 配置：

```sh
CARGO_TARGET_DIR=/tmp/reason-feishu-build/target cargo build
trial_dir=$(mktemp -d /tmp/reason-feishu.XXXXXX)
mkdir -p "$trial_dir/codex" "$trial_dir/claude"
printf 'person = "feishu-trial"\nauto_update = false\ntray = false\nlan = false\n' > "$trial_dir/config.toml"
chmod 600 "$trial_dir/config.toml"
env REASON_NETWORK_HOME="$trial_dir" CODEX_HOME="$trial_dir/codex" \
  CLAUDE_CONFIG_DIR="$trial_dir/claude" REASON_NETWORK_NO_SERVICE=1 \
  REASON_NETWORK_NO_TRAY=1 REASON_NETWORK_NO_MDNS=1 \
  /tmp/reason-feishu-build/target/debug/reason-network daemon
```

另一个终端使用同一个 `trial_dir` 和同样的隔离环境运行该二进制的 `gui --url` 命令，获取一次性本地链接后在 Peerly 窗口打开 `/projects` 并进入左栏「通知 › 飞书」。链接 60 秒内单次有效；已打开窗口的本地会话有效期为 12 小时。

这个空目录可验证扫码、自动保存和测试卡，不会接入真实团队。真实事项和线程按钮的验收需要在获准的试用团队/宿主上进行，不能把空目录中的协议或替身验证当成完整租户验收。完成试用后停止这一个源码 daemon；后续由本人决定是否保留临时目录和飞书应用。

## 协议依据

- [官方 oapi-sdk-go v3.12.2 注册实现](https://github.com/larksuite/oapi-sdk-go/tree/db9f52d0a88e3f5e4ed81bb34d71a28e3f5608fa/scene/registration)：`PersonalAgent` begin/poll、`request_user_info=open_id`、`expire_in`、`interval`、`slow_down` 加 5 秒、`AppPreset`、`AppAddons.Preset=false`、`CreateOnly`、`UserInfo`。本实现仅大陆飞书，不按国际租户提示切换域名。
- [发送消息及机器人/发布/可用范围前提](https://open.feishu.cn/document/server-docs/im-v1/message/create.md)：应用身份发卡、`receive_id_type=open_id`、发送去重 `uuid`、业务错误码。
- [当前应用 token 协议](https://open.feishu.cn/document/uAjLw4CM/ukTMukTMukTM/authentication-management/access-token/tenant_access_token.md)：`client_credentials`、`client_secret_post`、请求最小 scope、读取 `access_token` 和 `expires_in`，不读取用户 token。
- [飞书卡片回调](https://open.feishu.cn/document/event-subscription-guide/callback-subscription/receive-and-handle-callbacks)：使用长连接接收 `card.action.trigger` 并在 3 秒内响应。WebSocket 帧和心跳按 [Go SDK v3.12.2](https://github.com/larksuite/oapi-sdk-go/tree/db9f52d0a88e3f5e4ed81bb34d71a28e3f5608fa/ws) 实现。

通知模块只依赖已有有界 HTTPS（系统 curl），额外运行时依赖只有本地 QR 编码库 `qrcode`；不安装 lark-cli 或新增 HTTP 库。模板 addons 为固定最小 JSON 的 gzip/base64url 编码，不继承平台默认权限和事件。

## 页面状态回归

用 Node 内置测试执行真实 `projects.js` 与 `feishu.js` 的请求与渲染函数，DOM 使用最小替身，HTTP 只访问本地随机端口，不连接飞书或读取凭据：

```sh
node --test tests/feishu_gui.test.cjs
node --check src/daemon/gui/projects.js
node --check src/daemon/gui/feishu.js
```

覆盖操作和轮询乱序：旧就绪状态不得覆盖新断开，旧测试结果不得覆盖新失败或恢复过时的确认按钮与请求 ID，过时错误不得影响新操作；当前错误仍须展示。它不代替真实飞书收件验收。
