# Reason 桌面端术语

桌面端展示新的 Reason 内容和本机未处理的事项，不监控无关的 agent 任务。

| 术语 | 含义 | 代码 |
|---|---|---|
| 默认中继（Default relay） | 未设置其他团队中继时使用的 `https://relay.maxgent.cc`。客户端不查询公共中继列表，也不使用 n0 DNS/pkarr 地址发现。 | `relay::DEFAULT`, `relay::url` |
| 短邀请链接（Short invite link） | 由团队所选中继旁的邀请服务解析的 HTTPS 链接。服务保存加密的邀请凭据；解密密钥放在链接的 `#` 后面。链接默认有效 30 天。客户端解析后沿用原有加入协议。 | `join_link`, `services/invites` |
| 统一中继部署（Relay stack） | 通过仓库根目录的 Docker Compose 一起运行中继、邀请解析服务和 Caddy HTTPS 代理。只有代理公开端口，邀请数据库和证书保存在持久卷中。 | `compose.yaml`, `services/relay` |
| 灵动岛（Message island） | 由现有菜单栏进程承载的 macOS 面板。 | `island`, `Attention` |
| Peerly 内的引擎（Peerly's engine） | Peerly.app 内的 reason-network。装了 Peerly 的 Mac 上只有这一个：命令行链接到它，登录服务运行它，Peerly 开着时显示灵动岛，升级会替换整个应用。 | `peerly::app`, `peerly::start`, `peerly::install` |
| 飞书通知（Feishu notifications） | 本机 daemon 用本人扫码创建的专用应用，向本次扫码本人发送 Reason 待处理事项短摘要。所有 `notify=true` 消息优先用飞书，包括处理或审批请求；成功后不再挂本地收件箱，原消息保留在历史。发送失败、30 秒发送超时或未配置时回落 Peerly。通知送达不表示已读、回复或批准。只有测试卡发送成功且本人确认收到才就绪。 | `config::Feishu`, `feishu`, `daemon::feishu`, `NotificationChannel` |
| 飞书单击跳转（Feishu click-to-open） | 本人点击飞书卡片后，飞书通过长连接把回调送到源 Mac。消息卡片会通过本机消息入口打开经过校验的原会话；审批卡片（`ApproveAsk` / `DenyAsk`）经签名校验后直接回写 `ask_user` 结果并关闭本机弹窗。手机点击也在源 Mac 执行。收到本人点击测试卡后，现有绑定才记为跳转就绪。 | `callback_ready`, `card.action.trigger`, `CardOperation::OpenMessage`, `CardOperation::ApproveAsk`, `CardOperation::DenyAsk` |
| 本机消息链接（Local message link） | `peerly://messages/<ULID>` 仅定位当前团队属于本机的既有消息，不携带登录信息。通知保留该入口，点击时有可靠关联则复用宿主导航；正在交接的消息暂缺关联或原线程后台暂忙时，一次点击等待既有交接并继续导航。本人点击仍未关联的收件箱消息时，可选择允许的已注册项目并交接给 Codex；已处理历史消息缺关联时可新建 Codex 查看会话。打开不等于批准、回复或完成。 | `message_link`, `Request::MessageOpen` |
| 消息查看会话（Message viewing session） | 本人查看没有可验证原宿主映射的既有消息时，新建的普通 Codex 对话。完整原文和消息 ID 进入普通用户输入，模型仅确认载入并等待下一步；这项说明不等于技术上禁用宿主工具。它不是原投递的实际接收会话，不改变原消息或建立 Reason 持久映射；可验证原映射始终优先。 | `MessageOpen`, `app_server::view` |
| 状态目录（State folder） | 本引擎存放一台电脑的团队、身份（`machine.key`）、消息和配置的地方：`~/.peerly`，或 `REASON_NETWORK_HOME`。早期版本把它放在上游引擎的目录里（之前的位置，`~/.reason/network`）；那里的状态属于本引擎时，会一次性搬到这里。 | `paths::home`, `paths::migrate`, `previous_is_ours` |
| 上游引擎（Upstream engine） | Reason Machines 的 reason-network，Reason CLI 把它装在 `~/.reason/bin`，状态在 `~/.reason/network`，登录服务为 `com.reasonmachines.network`。它可以和本引擎并存，两者都不使用对方的状态目录或登录服务。不是 Peerly 内的引擎。 | `paths::PREVIOUS_SERVICE` |
| 共享 MCP 服务（Shared MCP service） | 与邀请解析、中继及 HTTPS 代理组成一个镜像、一个部署的 MCP 服务。多个账号共用一个 HTTPS MCP 入口和网络 host 进程。每个账号的逻辑节点保存独立机器密钥、团队与项目邮箱；新增账号不增加服务部署。同一 Grok 账号下的 Bots 共享连接器，不提供原生 Bot 或聊天隔离。 | `daemon::hosted`, `services/grok` |
| 云端接待配置（Cloud receiver） | 本人在 GUI 中为云端项目保存的接收邮箱和 Webhook 配置。首次保存时，引擎根据项目名称生成收信地址。Webhook 启动其所属 Grok Bot 的 routine。每个项目关联一个接待配置，一个 Bot 可以接待多个项目。 | `services/grok/registry.py`, `services/grok/control.py`, `daemon::grok` |
| Webhook 唤醒（Webhook wake） | 保存 Webhook 地址和密钥后，接待配置启用自动唤醒。消息持久化后，共享服务调用该 HTTPS Webhook。HTTP 200 表示 Grok 接受启动请求。读取由后续 `ack_ids` 确认，回复沿用消息记录。 | `services/grok/webhooks.py` |
| 登录服务（Login service） | 用户登录时启动本引擎 daemon 的服务：`com.maxgent.peerly.daemon`（macOS 上是 launchd，Linux 上是 systemd 用户服务，Windows 上是 Run 项）。此前它用过上游引擎的名字，更早还用过 tincan 的名字：这些服务运行的是本程序时，daemon 会把它们换过来。 | `setup::service_name`, `legacy_service_names`, `migrate::run` |
| 签名来源（Signing source） | 产出未签名 App 的那个固定的 Reason 仓库、workflow、提交、版本、运行（run）和尝试（attempt）。签名任务在解包前，于同一次运行内校验来源和 App 归档的哈希。 | `source.json`, `release-control::source_plan`, `release-control::prepare_app` |
| 签名元数据（Signing metadata） | 记录签名后的产品、版本、架构、Apple 团队、bundle identifier、公证提交和最终产物哈希。发布前 Reason 会检查两种架构。 | `signing.json`, `sign-peerly`, `release-control::check_assets` |
| 通知渠道（Notification channel） | 向本人发送 Reason 提醒的方式。Peerly「通知」页管理本机的外部通知渠道，目前支持飞书。飞书未启用或发送失败时，Peerly 自动在本机提醒。 | `NotificationChannel`, `projects.html` |
| 浮层面板（Overlay panel） | 容纳灵动岛的透明窗口。展开和收起时尺寸保持不变。 | `Panel`, `Geometry.panel` |
| 灵动岛镜像（Island mirror） | 在每块开着、但不是灵动岛本体所在的显示器上，收起状态的灵动岛：有外形、消息气泡图标、文案和状态点/徽标，不接收输入。指针指向它，灵动岛就移到那里。 | `Mirror`, `home_display` |
| 外形（Surface） | 浮层面板中可见的形状。过渡期间其宽、高和圆角会变化。 | `Motion`, `mask_surface` |
| 灵动岛细条（Island line） | 在没有刘海、顶部也没有显示菜单栏的显示器上（如全屏应用隐藏了菜单栏的外接显示器），收起的灵动岛或镜像贴着屏幕顶边的一条 4 pt 细条：只有灵动岛信号的颜色和动法，没有计数；即将过期时长度随剩余时间缩短。它不是灵动岛点击的位置，点在上面的点击照常交给下方的标签页或标题栏。指针停留 300 ms 它升起为胶囊（升起的细条），再停 150 ms 打开列表；有新提醒时也会短暂升起为 32 pt 横向轻提示，结束后落回细条。 | `Geometry::line`, `Shape::Risen`, `Presentation::risen`, `Display::menu_bar`, `screen::menu_bars`, `mac::line` |
| 打开原因（Opening reason） | 灵动岛是被悬停还是点击打开的。它决定灵动岛如何关闭。提醒不再自动下拉打开大面板。 | `OpenReason` |
| 会话卡片（Session card） | 一张卡片对应一个经过验证的本地 agent 和对话 ID。它合并 Reason 消息，只显示一个当前主状态。未分配的消息在实际交接前使用其 Reason 线程。 | `AttentionItem`, `session_cards` |
| 对话标题（Conversation title） | Codex 或 Claude Code 记录的原始标题，保留中文。Reason 新建的会话先用“发送人的来信”作为占位名。Codex 支持时，由首轮 agent 概括来信主题并更新标题；命名失败则保留占位名。恢复会话保留原名，用户已修改的标题也保留。Claude Code 当前保留占位名。daemon 在卡片数据中保留标题，灵动岛列表中的来信仍显示发送人。 | `doing::title`, `AttentionItem.title`, `render::mail_title`, `codex::app_server` |
| 发送人（Sender） | 卡片当前正文对应消息中记录的人名。来信在列表标题中显示该人名，不显示会话地址、机器或项目。合并多条消息时，发送人随当前正文变化。用户提问显示“某人的消息”，指其关联消息的发送人。旧版 daemon 未提供时，普通来信显示“收到消息”，用户提问显示“等待你的决定”。 | `AttentionItem.sender`, `display_title` |
| 通信地址（Communication address） | Reason 路由地址。卡片使用接收会话地址定位跳转目标，界面不展示该地址。发件箱条目沿用其收件目标标题。 | `AttentionItem.session`, `AttentionItem.recipient` |
| 卡片时间（Card time） | 卡片消息的发送时间，按本机时区：无论卡片处于什么状态，列表行和通知卡片都显示这个时间。提问使用其关联消息的发送时间。卡片仍按当前状态的时间（`AttentionItem.at`）排序，所以刚失败的消息排在最上面。详情会写出发送时间，失败的还写出失败时间（过期时间、拒绝时间）。来自旧版 daemon 的卡片没有发送时间，显示其状态的时间。 | `AttentionItem.sent_at`, `card_time`, `shown_time`, `time_lines` |
| 消息列表（Message list） | 可滚动的会话卡片集合。除发件箱汇总条目外，每行在状态行下方展示一行消息摘要。点击收到消息的行，可用时打开它的会话或批准窗口。选择项、失败、不可达的目标和单条发出的消息显示详情。发件箱条目打开其二级列表。 | `Rows`, `row_click`, `go`, `row_has_summary` |
| 消息摘要（Message summary） | 面向本人的一句话纯文本摘要，优先使用发件侧提供的 `summary` 字段；缺省时由本机剥离 Markdown 标记、代码块与深层路径后提取首条有意义的句子，有附件时附带附件数。灵动岛通知卡片、列表行、Peerly 横幅、会话提醒与飞书通知共用同一套摘要生成逻辑。 | `Message.summary`, `AttentionItem.summary`, `render::human_summary`, `card_summary` |
| 消息详情（Message details） | 某行的内联文本，通过箭头或无法跳转的行点击来展开、收起。详情保留正文段落换行、折叠过长代码块并列出附件名，超长时在限定高度内滚动；同时显示状态、时间及无法定位时的原因，不列发送人、来源或会话信息。只看详情不会确认任何修订。 | `Rows.expanded`, `Event::Details`, `message_details`, `render::human_details` |
| 横向轻提示（Horizontal toast） | 由符合条件的 Reason 提醒触发的收起态单行横向提示：高度保持 32 pt（刘海屏保持刘海高度）不遮挡下方工作区，横向拉宽约 3.5 秒显示简短提醒（如「你有 1 条新消息 · 发送人」）后自动缩回常态胶囊；悬停 150 ms 打开消息列表，点击直接处理该消息。 | `Toast`, `Presentation::toasting`, `Presentation::toast_text` |
| 收件箱（Inbox） | 需要人工处理的本地消息：分配给某个会话、由本人开启会话、回复，或忽略。打开会话不会消耗它。按名字发给某个会话、但该会话不收的消息也会落到这里：会话已消失一天，或已在 Claude 桌面应用中归档；离线的 Codex 会话既没能恢复、也没能新开代替会话时，立即落到这里并提醒。原项目仍已注册，且原会话的 worktree 或会话记录已清理时，经原发送记录验证的回复也进入收件箱。 | `inbox`, `unread_to_inbox`, `reply_inbox` |
| 忽略提醒（Ignore reminder） | 本人从收件箱清除待处理提醒，消息记录仍保留。不表示拒收、已读或回复。发送端显示“对方已忽略”，不计为发送失败。已有回复时，主状态仍为“已回复”，忽略只追加到时间线。Lead 自动判断无需处理时，同样保留记录，原因明确标为 Lead 判断。旧接收端没有回传忽略原因时，不能据此推断为忽略。 | `ignored`, `ignored_by_person`, `lead_no_action`, `peer_ignored` |
| 离线会话来信（Mail for an offline session） | 按名字发给本机某个离线会话、回复它发出的消息、或它所开启的往来中的后续消息，不再等它回来。不管会话是本人开的还是本机为来信开启的，规则都一样；本人从收件箱点“继续”恢复它也一样。Codex 会话：没归档且目录还在，就重新挂上并用 `codex queue --resume`（Codex 0.166 起）把来信排进它的队列，由 Codex 的共享 app-server 后台恢复运行，桌面应用不必开着；轮次结束后本人可在桌面应用里接着聊。Codex 拒收（已归档）、目录已不在或是 `codex exec` 一次性运行时，新开一个代替会话。都做不到时立即进收件箱并提醒。不看项目的 `wake`，不限次数，只受防循环上限约束（同一对 agent 10 分钟 12 条）。FYI 照旧等它回来。Claude Code 还没有可以排队恢复的接口：本人开的 Claude Code 会话照旧等它回来，本机开启的照旧由本机再跑一轮（待后续）。卡片说明自动做了什么。 | `Daemon::to_offline`, `offline::queued_into`, `wake_offline`, `resume_by_person`, `Live::resuming`, `session_resumed`, `agent::codex_queue_resumes` |
| 代替会话（Stand-in session） | 离线会话已归档、目录不在或不能恢复时，为发给它的来信新开的会话：同一项目、同一 agent，提示里说明代替的是谁、往来中之前说过什么，以及在历史里读原会话的 ref（`codex:<id>`）。原会话保持归档。不受按发送者每小时的限额和同时运行数限制，项目设置 `[new_session] off` 时不开。它是本机开启的会话，这段往来的后续消息交给它。 | `stand_in`, `launch_instead`, `start_instead`, `Instead`, `session_instead`, `render::earlier_in_exchange` |
| Lead 规则（Lead rules） | 本机 `lead/AGENTS.md` 里的已注册项目视图和合作分工，供 Lead 选项目时参考。执行权限已迁至 `config.toml` 的 `execution_mode`。 | `lead_rules`, [文件格式](lead-rules.md) |
| 执行权限（Execution mode） | 控制外部任务执行项目写操作和本机常规动作的单一开关：`auto`（默认）或 `review`（执行前请本人通过本机弹窗或飞书卡片确认），支持全局配置和项目级覆盖。`update_peerly` 由 daemon 硬拦截；项目内改代码与高危操作红线目前通过来源说明约束模型，并配合宿主沙箱与独立 `git worktree` 隔离。 | `config::ExecutionMode`, `Config.execution_mode`, `Project.execution_mode`, `Request::ExecutionMode`, [权限设计](permissions.md) |
| 项目（Project） | 本人注册到网络的工作范围。本机项目关联实际文件夹；云端接待项目绑定消息接收会话和接待配置。项目沿用首次注册的 `path` 作为所在节点内的稳定身份；云端的该值是服务生成的内部目录。消息、合作分工和动作权限按项目判断。 | `config::Project`, `ProjectRef` |
| 无项目来信（Projectless mail） | 本机尚未注册任何有效项目时，队友发往整台电脑（`<person>/-lead`）的消息不再直接拒收，而是自动在内置隔离空目录（`<state home>/no-project`，内部保留名 `-no-project`，不写入 `config.toml`、不对外广播、不能被队友按项目名直发）中启动无项目只读接待会话（Codex 优先，在 Codex 桌面端归入「无项目」，其次 Claude Code 或 AGY；跳过项目历史搜索）。本机有已注册项目但 `senders` 拒绝发送方时照旧拒收；之后注册了正式项目时，新来信切回正式项目，已开始的无项目对话仍可通过回复继续。无可用 Agent 或带 `notify` 时落入收件箱，并可在无项目工作区手动开启会话。 | `config::NO_PROJECT_NAME`, `paths::State::no_project`, `Daemon::no_project`, `Daemon::folder_admitted` |
| 关联文件夹（Associated folder） | 项目的实际工作范围，至少一个。Git worktree 归入其主 checkout。同一文件夹不能同时属于两个项目；嵌套项目仍按包含会话真实目录的最深文件夹匹配。新开会话使用列表第一项，已有会话保留原目录。旧配置没有列表时使用项目的 `path`。 | `Project.folders`, `folder_paths`, `Config::project_for`, `working_directory` |
| 项目说明（Project description） | 说明项目用途的多行 Markdown，最多 16 KiB。本机项目的说明保存在本机配置，云端项目的说明保存在共享服务。Lead 选项目时读取完整说明；团队目录和向发件人列出的项目选项只显示最多 200 个字符的单行摘要。 | `Project.description`, `description_summary` |
| 待批准消息（Held message） | 等待许可进入 Reason 投递路径的消息。这并不批准它所请求的操作。 | `held`, `Settle` |
| 宿主暂扣消息（Host-held message） | 在 Claude Code 内等待批准的 Reason 消息。 | `held_by_host` |
| 用户提问（User question） | agent 的提问，在 Reason 原有的批准面板中回答。只有该面板返回决定。 | `Ask`, `Asking` |
| 实际接收会话（Actual receiving session） | 记录为接收了这条消息的会话。缺失表示未知。 | `delivered_session` |
| 本地宿主对话（Local host conversation） | 发送或交接时记录的 agent 和不可变的对话 ID。显示名称变化不会改变它。 | `StoredHostSession` |
| 本机收到 / 本机发出（Received here / sent here） | 在本机发给本机用户的消息，或本机用户在本机发出的消息。只有 `team` 中本机收到或发出的记录（本地记录）才会进入灵动岛。 | `received_here`, `sent_here`, `local_record` |
| 待处理事项（Pending item） | 本机收到、等待本人而不是某个会话处理的消息：在收件箱中且没有会话，或被 Reason 或 Claude Code 暂扣。用户提问也算待处理。查看从不消耗它。不同于未查看内容。 | `waits_for_person`, `AttentionItem.pending` |
| 失败消息（Failed message） | 不会送达的消息：已过期，或被接收方拒收。 | `failed` |
| 被动更新（Passive update） | 灵动岛只在列表中显示的状态变化：不弹卡片，不发 Peerly 横幅，也没有会话提醒。 | `interrupt = false` |
| 灵动岛提醒（Island reminder） | 会弹出卡片的事项，每种状态一次，限其提醒窗口内；灵动岛在线时它取代 Peerly 横幅：本机收到的待处理事项，或带 `notify` 发送且尚未结束的事项；本机自动拒收的来信；本机发出但失败的消息。本人手动拒收（`person_rejected`）不再弹卡片。用户提问从不弹卡片：它自己的面板已经弹过了。由最先展示它的渠道（灵动岛、横幅、会话提醒）展示一次，且真正展示过才算已展示。 | `AttentionItem.interrupt`, `ReminderKey` |
| 灵动岛在线（Island presence） | 灵动岛是否在线：在 macOS 上，托盘在最近 6 秒内轮询过 `Attention`。在线时灵动岛提醒不再发横幅；否则走 Peerly 横幅，或会话提醒。不同于桌面查看状态，也不同于 Peerly 在线。 | `notify::Presence`, `presence.up()` |
| 提醒窗口（Reminder window） | 事情发生后，提醒还能弹出多久：待处理事项（收件箱、待批准、宿主暂扣）24 小时，其余 15 分钟。 | `attention::due`, `WAITING_MS`, `INTERRUPT_MS` |
| Peerly 在线（Peerly presence） | Peerly 是否开着：其托盘在最近 6 秒内请求过横幅（`Banners`）。Peerly 可能开着但灵动岛不在线。 | `notify::Peerly`, `Peerly::up`, `Request::Banners` |
| Peerly 横幅（Peerly banner） | Peerly 开着且系统允许时，告知本机用户灵动岛没展示的内容（灵动岛不在线，或没有对应卡片）的方式：一条以 Peerly 自己名义发出的通知。daemon 把它排入队列，Peerly 托盘在下次请求时取走；Peerly 报告已展示后，其提醒才算已展示；30 秒内没展示的，改为会话提醒。每个发送者每分钟最多一条。Reason Network 自己不发系统通知（不用 Script Editor、notify-send 或 toast）。在系统设置中关闭了 Peerly 的通知时，灵动岛会提示一次。 | `Banner`, `BannerPosted`, `Daemon::tell`, `Daemon::banners`, `BANNERS_OFF` |
| 横幅文案（Banner copy） | Peerly 横幅和会话提醒共用的标题和正文，用中文，与灵动岛一致：标题说谁、怎么了，正文先说要本人做什么（不用做就说不用管）；引用队友原文时只取开头 80 字。不出现消息 ID、命令或 Claude Code 的设置项，细节点开横幅在卡片里看。 | `Notice`, `notify::excerpt`, `EXCERPT` |
| 状况通知（Notice） | 接收方电脑告诉发件人“你那条消息怎么了”的系统消息：运行失败待重送、放弃投递、已改投、等对方批准、被拒收、过期。正文是英文固定句式，也给发件人的 agent 看，任何版本都这样措辞；本机弹横幅时按其中的固定短语认出是哪种，换成横幅文案，认不出的照原文截短。不同于投递确认，后者只说对方电脑收到了。 | `watch::is_notice`, `NoticeKind`, `watch::notice_kind`, `Daemon::notify_notice` |
| 横幅点击（Banner click） | 点击 Peerly 横幅后去哪：只有新内容的卡片去其会话，与在灵动岛上点击一样；有选择项的会在灵动岛上展开它（横幅没有批准或拒绝）；灵动岛里没有对应卡片或与任何消息无关的，打开列表。因这次点击而启动的 Peerly 会先最多等 10 秒，等它的灵动岛就绪。 | `BannerClick`, `Island::reveal`, `Revealed`, `CLICK_WAIT` |
| 会话提醒（Session reminder） | Peerly 没能展示的内容（Peerly 没开、通知被关闭、从未展示该横幅）会等本人下一次在本机 Claude Code 或 Codex 中亲自发起的一轮（本人输入的 prompt，而不是来信帧、其他会话的消息或自动轮次），并在那里告知一次：该 prompt hook 在 `Peerly 提醒：` 下追加几行，交给模型在回复开头转达。它不唤醒任何会话，也不发送任何东西。每条消息一次，限其提醒仍有效期间；与消息无关的内容限 15 分钟内。不同于 Codex 来信气泡，后者是把消息投递给会话。 | `Daemon::session_reminders`, `Untold`, `render::person_reminders`, `HookCall.typed`, `hook::typed` |
| 冷却（Cooldown） | 每 60 秒最多自动展示一次横向轻提示。期间到来的提醒让消息气泡轻弹一下，并记为欠下的提醒，冷却结束后补上；轻提示展示期间到来的提醒会并入计数。 | `COOLDOWN`, `owed`, `retry_at`, `more`, `take_bounce` |
| 灵动岛信号（Island signal） | 收起的灵动岛的消息气泡、文案和状态点/徽标所表达的内容，一次一种，最紧急的优先：连接中、即将过期（最后两分钟内的宿主暂扣消息，带倒计时）、待处理（小红点）、失败、未查看（蓝点）、待发（发件箱里还没送出的消息）、空闲（仅淡化消息气泡）。颜色和点/徽标表示是哪一种；开启“减弱动态效果”后只保留颜色。 | `Signal`, `Presentation::signal`, `Bars` |
| 行徽标（Row badge） | 灵动岛列表中每行开头的图标：表示这张卡片要本人做什么，颜色和动效与灵动岛信号表示同一件事时一致。即将过期（随剩余时间缩小的圆环，该行的时间倒数）、决定用户提问、批准待批准消息（被 Reason 或 Claude Code 暂扣）、分配收件箱消息、失败、未查看、待发（发件箱里还没送出的消息）、正在创建由本人开启的会话。既无需处理也没有新内容的卡片没有徽标。开启“减弱动态效果”后只保留颜色和形状。 | `Badge`, `badge`, `expiring`, `Icon` |
| 轻提示时长（Toast lifetime） | 横向轻提示自己停留多久：3.5 秒，之后缩回常态胶囊并继续等待；悬停期间保持直到打开列表。 | `TOAST` |
| 卡片操作（Card action） | daemon 告诉卡片它能做什么：打开其会话、回到其用户提问、放行或拒收待批准消息、为收件箱消息开启会话或忽略它，或仅作告知（在等谁、为什么没送达、为什么找不到或打不开其会话）。当前做不了的会说明原因，按钮置灰：无法开启会话的收件箱消息、在本机开启且其轮次正在本机运行的会话（Codex、Claude Code 或 AGY）。 | `AttentionAction`, `card_action`, `primary_enabled`, `opens` |
| 灵动岛点击（Island click） | 点击收起的灵动岛，或点击悬停打开的列表顶部灵动岛所在的位置时做什么：处理灵动岛信号最先指出的那张卡片（最快会被丢弃的待批准消息，否则按列表顺序第一个待处理事项、失败消息或有未查看内容的卡片）。只有一个去处的就去那里，与其查看按钮一样：其会话（查看，或在 Claude Code 中批准），或发起询问的批准窗口；因此未查看的卡片一次点一张，最新的优先。有两个选择、无处可去（目前指暂时无法打开的会话），或不会送达的消息（只有它的卡片能说明原因）时，打开列表并展开其详情；没有需要处理的卡片时，打开列表。悬停则打开列表供浏览。 | `Tap`, `go`, `Presentation::first`, `Presentation::click` |
| 交互（Interaction） | 一次点击要托盘做的事。收到消息的行遵循灵动岛的跳转规则；箭头展开、收起详情。单条发出的消息显示详情；发件箱条目打开其二级列表。显式按钮执行卡片操作。已归档会话的卡片，其详情打开后再关上时，由 `Read` 确认。有两个选择的卡片（待批准消息、收件箱消息）在点击行时显示这两个选择。 | `Interaction`, `primary`, `refusal`, `go`, `row_click`, `details_click`, `read_on_close` |
| 拒绝（Refusal） | 卡片的第二个选择，把消息拒之门外：拒收待批准消息（“拒收”，会告知发送方），忽略收件箱消息（“忽略”）。 | `refusal` |
| 由本人开启的会话（Person-started session） | 本人从收件箱接过消息时开启的会话：同一往来已有会话且未归档时恢复它，否则新开一个。Codex 会话按离线会话来信的方式恢复（消息回到它的信箱，排进它的队列），Codex 拒收（已归档）时新开代替会话。是否归档只看宿主：Claude 桌面应用的记录，或 Codex 已因归档拒收过这条消息（`codex_archived`）。消息从指定会话转入收件箱后，新开时沿用原目标的 agent；原会话保持归档状态。既无原目标、也无已有会话时，使用项目默认的 agent；所选 agent 不可用时，消息留在收件箱，按钮置灰并说明原因。只有本人点击才会这样做：项目的 `[new_session] off`、FYI、按发送者的限额和每小时恢复限额都不会阻止它，同时最多运行 3 个。它从这段往来中同项目、同 agent 的待处理消息开始，最早的在前；没能开启时，这些消息回到收件箱并说明原因。在不自动开启会话的项目里，会话结束后再来的回复不会自行恢复它；不同于不需要点击的自动开启会话。 | `InboxStart`, `person_start`, `archived`, `start_by_person`, `manual_new_session`, `manual_resumed` |
| Codex 轮次运行（Codex turn run） | 本机新开的会话在 Codex 中如何运行（恢复它时与任何离线 Codex 会话一样，见离线会话来信）：通过 Codex 的 app-server 跑一轮，与 Codex 桌面应用运行一个线程的方式相同，这一轮结束即结束。桌面应用会把该线程列为自己的线程，轮次结束后，会话卡片就在那里打开它（运行期间 Codex 的写锁使桌面应用无法接管，卡片显示“后台处理中”，按钮置灰）；没有桌面应用时，可用 `codex resume <id>` 在其中继续。不是 `codex exec`，桌面应用不会列出后者的线程。 | `codex-turn`, `codex::app_server`, `ORIGINATOR`, `TRIGGER`, `SessionWindow.started`, `AttentionAction::Session::blocked` |
| Claude 桌面接收（Claude desktop take-in） | 本机开启的 Claude Code 会话（`claude -p`）没有自己的窗口：其轮次结束后，卡片的“查看 CC”用 Claude Code 自己的 `claude --desktop --resume <id>`（2.1.285 起）让 Claude 桌面应用接收并打开它。该命令只在终端里运行，托盘在 `script` 提供的终端里运行它。接收后它就是该应用的对话，按应用为它分配的 ID 打开；本人在那里归档后不会再被接收。轮次运行期间 CLI 不移交仍被进程占用的会话，卡片显示“后台处理中”，按钮置灰。 | `claude::open_in_desktop`, `Opens::App`, `SessionWindow.started`, `RUNNING_HERE_CLAUDE` |
| Codex 来信气泡（Codex mail bubble） | `codex queue` 交给 hooks 正常运行的 Codex 线程的内容，Codex 把它显示为本人自己发的消息：头部 `📨 **Peerly 来信** · <from>`、一条分隔线，以及原样的消息正文和附件名。消息 ID 保存在不渲染的 Markdown 引用定义中，供 hook 关联回复及确认已读，兼容旧版头部中的 ID。支持 queue 的交互式线程，即使正忙，普通的可唤醒来信也走这条路径；模型在当前轮次结束后处理它。queue 或内部元数据保存失败时，来信保持待投递以便重试。模型从来信说明中读取来源、回复规则和附件路径，这些内容不显示在气泡中。 | `render::codex_bubble`, `BUBBLE_HEAD`, `bubble_ids`, `uses_codex_queue`, `context_mail` |
| 文件清单（File manifest） | 消息里对每个文件的记录：文件名、字节数和内容的 BLAKE3 哈希。内容不在消息里，由接收方的电脑按哈希另取。旧引擎只认「信封内文本」：文件的文本直接放在消息里。不要和「附件」混用：附件指人和 agent 看到的、已保存在本机的文件。 | `proto::Attachment`（`size`、`hash`），`files::check` |
| 在途内容（Blobs） | 按哈希命名、存放在 `<state home>/inbox/blobs/` 的文件内容：发送方发出前复制的那一份，和接收方取到、还没保存到消息文件夹的那一份。取了一半的是 `<hash>.part`。没有消息再点名就清掉。 | `files::BLOBS`, `files::blob`, `files::part`, `Store::blobs` |
| 取文件（Fetch） | 接收方的电脑在同一条连接上另开一条流，向发送方要一个哈希的内容，从已有的字节数接着取，取完校验。文件到齐之前消息不入库。 | `net::fetch`, `net::serve`, `FileRequest` |
| 来信说明（Mail note） | 以来信气泡排入 Codex 线程的消息中，只有该线程的模型能读到的部分：这些消息不是本人发的、该做什么以及如何回复、来自哪里。它不重复经 queue 投递的正文。由这些消息开启的那一轮的 prompt hook 添加一次；该 hook 没有触发时，由该轮的第一次工具调用添加。待处理的元数据在入队 24 小时后过期，daemon 重启后仍保留，且不会重发正文。 | `render::codex_note`, `bubble_note`, `saved_bubbles`, `Inner::bubbled` |
| 桌面查看状态（Desktop view state） | 本机记录的、用户在灵动岛中确认过或在宿主中查看过的消息更新。它不改变模型已读状态、投递或批准。 | `desktop_seen_seq`, `desktop_attention_baseline` |
| 宿主内查看（Host view） | 消息的本人在消息到达的对话中、于模型看到消息之后亲自发起的一轮：本人输入的（Claude Code 的 `origin.kind` 为 `human`；Codex 的 `turn_trigger` 为 `composer` 或 `remote_ios`），或本人对 agent 提问的回答。它与灵动岛点击一样，算作查看了消息正文。其他会话的消息、hook、定时任务或自动审查发起的轮次都不算；模型的阅读或回复也不算。在模型看到消息后的 24 小时内持续检测。 | `Viewing`, `seen::person_turn`, `check_viewed`, `viewed_in_host` |
| 内容修订（Content revision） | 消息正文的创建序号，或其当前终止性失败的首个序号。投递回执不改变这个修订。 | `AttentionRevision`, `message_status.seq` |
| 查看快照（View snapshot） | 点击卡片时其中包含的各条消息 ID 和内容修订。批量确认不会消耗之后到达的内容。 | `AttentionItem.updates` |
| 未查看内容（Unviewed content） | 尚未通过本机灵动岛确认、也未在宿主中查看过的显式提醒（`notify=true`）来信、由本人从收件箱手动交接/开启的会话消息，或终止性失败结果。普通 agent 间自动往来（含接待会话自动问答与 FYI）、发出进度和系统通知不算，也不进入灵动岛。 | `AttentionItem.updates` |
| 发件箱（Outbox） | 灵动岛根列表中的一个条目。其二级列表显示等待投递确认的单条发出消息，以及未确认的终止性失败。每条消息可展开查看其操作。成功打开其源对话即确认所显示的失败；源对话已离线或已归档时没有查看按钮，点“知道了”确认。 | `AttentionAction::Outbox`, `Interaction::Outbox` |
| 手动重发（Manual resend） | 用户以新 ID 重新发送一条失败的发出消息，保留原发送方和接收方。daemon 接受重发后，确认原来的失败。等待中的消息会自动重试，不提供重发按钮。 | `Interaction::Resend`, `Request::MessageResend` |
| 投递确认（Delivery confirmation） | 接收方电脑的确认回执。发出的消息排队 5 秒仍未收到确认时，灵动岛才显示它。确认会移除等待条目，与模型已读或回复状态无关。失败会一直保留，直到用户确认。 | `outbox`, `attention_outbox`, `outbox_waiting` |
| 界面语言（Desktop language） | 桌面端（Peerly 窗口、灵动岛、托盘、原生弹窗、审批面板、横幅提醒）的显示语言，支持中文（`zh`）与英文（`en`）。`config.toml` 的 `language` 未设置时自动跟随系统语言；在 Peerly 侧边栏切换后写入配置并同步生效到桌面各组件。 | `i18n::Lang`, `Config.language`, `Request::Language`, `i18n.js` |
| 品牌名称（Brand name） | 面向用户与宿主模型的展示名称统一读取 `brand::BRAND`（当前为 `Peerly`），历史兼容前缀保留在 `brand::PAST_BRANDS`（`Reason Network`）以识别既有对话记录、地址文件与已安装技能；底层二进制、MCP 服务名与跨节点状况通知前缀暂保持不变并标记 `TODO(brand)`。 | `brand::BRAND`, `brand::PAST_BRANDS`, `brand!` |
| 协作黑板（Board） | 本机按一次多 agent 协作任务保存的公共记录：包含标题、目标、按楼层号顺序排列的帖子列表和子任务列表。所有参与会话都可以往黑板上发帖；只写黑板不会唤醒任何 agent，需要对方行动时仍通过 `send_message` 发消息。 | `boards`, `board_events`, `Request::Board` |
| 协作看板（Board view） | Peerly 桌面端左侧栏中的「看板」页面，用来查看当前团队的所有协作黑板与详情并在需要时提交决策：按活跃、沉寂（24 小时无更新，仅界面分组，不写库）和已归档分类展示黑板，在详情里展示子任务进度、实时运行状态、同目录冲突提示、等待关系、停滞提醒、待决策卡片、本机待处理事项以及按楼层号排列的帖子时间线。 | `board.js`, `Request::Boards`, `Request::BoardDetail`, `Request::BoardDecide` |
| 决策卡片（Board decision） | 调度者（或参与会话）通过 `board(action: "post", decision: ...)` 发布到协作黑板上的结构化决策请求，仅用于产品/交互/需求范围取舍、工作流显式确认节点或自动修改无法推进的真正死结（纯工程实现细节不弹卡打扰主人）。每道题必须用直白人话自包含写清具体问题与各选项实际效果，角标指向发起该决策的本楼 `#seq`；主人点选方案或提交自定义指示后，daemon 在黑板记录 `decision_reply` 事件并自动唤醒调度者继续推进，不再弹出 `ask_user` 弹窗。 | `BoardDecision`, `BoardDecisionReply`, `BoardPendingDecision`, `Request::BoardDecide`, `Daemon::board_decide` |
| 子任务（Board task） | 协作黑板里拆分出的单项任务，记录标题、负责人（`assignee`）、状态（`queued`、`active`、`review`、`blocked`、`done`）和备注。发起人可以创建任务、改派负责人、把 `review` 改成 `done` 或退回 `active`；已有负责人的任务只能由负责人（或其代替会话）修改执行状态和备注；未指定负责人的任务任何会话都可以认领。 | `board_tasks`, `BoardTask`, `BoardTaskState` |
| 楼层号（#seq） | 协作黑板里每条事件从 1 开始连续递增的顺序号（显示为 `#1`、`#2` 等）。帖子正文和任务备注里可以直接写 `#3` 来引用对应楼层，看板里点击楼层引用可跳转到该条记录。 | `board_events.seq`, `boards.head_seq` |
| 编号机器（Orderer） | 负责为某块协作黑板分配连续楼层号的机器（以机器公钥 `orderer_key` 标识）。阶段 2 为单机本地黑板，编号机器就是创建黑板的本机。 | `boards.orderer_key` |
| 自动化（Automation） | 本机保存的看板调度规则。保存时指定项目、可选工作流模板、Prompt 和触发时间。每次触发时用 Prompt 创建一块看板，作为各阶段的原始需求。 | `Automation`, `AutomationTrigger`, `Request::AutomationSave` |
| 工作流（Workflow） | 本机共享的协作模板，可独立创建，在任一本机项目启动看板时复用。每个阶段可指定宿主、模型、职责和完成后的确认条件。宿主选「跟随项目」时使用目标项目的默认 Agent。不要称为「技能（Skill）」，避免与 `SKILL.md` 混淆。 | `Workflow`, `WorkflowStage`, `BoardWorkflowRun`, `Request::BoardStart`, `Request::BoardAdvance` |

## 灵动岛术语所在的模块

`src/desktop/island/` 按各部分需要知道什么来拆分。除 `mac` 外都是纯 Rust，不依赖 AppKit 即可测试。

| 模块 | 术语 |
|---|---|
| `card` | 灵动岛提供的卡片操作、交互、灵动岛点击的去向（`go`）、查看快照（`can_mark_viewed`）、卡片显示什么（`display_title`、`card_summary`、`row_has_summary`、`status_line`、`message_details`、`shown_time`、`time_lines`）、行徽标（`badge`、`expiring`） |
| `time` | 卡片时间（`card_time`、`full_time`）、倒计时（`countdown`） |
| `presentation` | 打开原因、灵动岛点击（`Tap`、`first`）、横向轻提示（`Toast`、`toast_text`）、冷却、轻提示时长、欠下的提醒、内容淡入淡出（`content_alpha`、`keeps_content`）、灵动岛信号（`Signal`） |
| `geometry` | 浮层面板和外形的尺寸、刘海、胶囊或细条（`Shape`）、灵动岛本体在哪块显示器上（`home_display`） |
| `motion` | 外形动效 |
| `tip` | 提示：说明某个操作为什么没执行，停留到足够读完为止（`Tip::alpha`、`Tip::gone`） |
| `mac` | AppKit 面板；`mac::rows` 是消息列表和消息详情，`mac::bars` 用 Core Animation 绘制灵动岛信号，`mac::icon` 绘制行徽标，`mac::screen` 读取开着的显示器、其刘海和哪些显示着菜单栏，`mac::line` 绘制灵动岛细条，`mac::mirror` 在其他显示器上绘制收起的灵动岛，`mac::tip` 绘制提示，`mac::style` 存放颜色和按钮 |

## 实现与验证

原生托盘向本地 daemon 轮询 `Attention`。daemon 选出当前团队的 Reason 内容和待处理的提问，再按经过验证的本地对话 ID 分组。
不同对话保持分开。没有经验证宿主的消息使用其 Reason 线程 ID，绝不会共用一张兜底的“未知”卡片。
发出中等待的消息和失败都留在发件箱内，与收到的对话卡片分开。
发件箱没有批量确认。每条失败消息保留各自的内容修订和确认按钮。
面板会打开准确的 Codex 或 Claude 对话、聚焦已有的批准进程，或定位到已有的终端标签页。
没有经验证对话 ID 的消息会说明为什么无法跳转。灵动岛没有浏览器兜底。
Claude 桌面应用中已不再运行的 Claude Code 会话，按该应用为其对话分配的 ID 打开，这个 ID 读自应用对它的记录（`claude-code-sessions`）。本人在那里归档的会话什么都不打开：归档停止了它，而应用不会通过链接打开已归档的对话。其卡片会说明这一点，且没有按钮。
原会话不在本机运行、不是本机开启的会话、Claude 桌面应用也没有它的记录时，它已离线，同样什么都不打开：卡片说明这一点，没有查看按钮；发送失败的消息仍可重发，或点“知道了”确认。卡片给不给查看按钮和点了去哪，用同一个判断（`opens`）。
原生面板从不返回批准结果。现有的批准子进程保留校验、超时、备注和签名结果。

列表为空时，收起的灵动岛仍然可见。悬停 150 ms 会打开它，且不抢占键盘焦点。
100 ms 的离开宽限期防止边缘抖动让打开延时重新计时。离开悬停打开的列表会关闭它。
点击收起的灵动岛就是灵动岛点击：去往其卡片的去处，或打开一个常驻列表并定位到该卡片的详情。
指针离开不会关闭点击打开的列表，点击外部才会。在悬停打开的列表顶部、灵动岛所在的位置点击，也是灵动岛点击；在已打开列表内的其他位置点击，不改变其打开原因。
全局鼠标监听从不重发其他应用的点击。
只有落在灵动岛自身透明边距上的点击，才会转发一次给下方的应用。

每块开着的显示器都显示一个收起的灵动岛：一块上是灵动岛本体，其余每块上是镜像。它起初出现在指针所在的显示器，否则是内置显示器，否则是主显示器；之后一直留在那里，直到在另一块显示器的灵动岛上悬停或点击，把它以收起状态移过去再打开；打开中的灵动岛从不移动。自己弹出的卡片在指针所在的显示器上打开。
合上笔记本盖子后，灵动岛留在外接显示器上。没有刘海的屏幕在菜单栏内、距顶部 6 pt 处悬浮一个 212 × 32 pt 的胶囊，圆角 16 pt，打开后为 24 pt。顶部没有显示菜单栏时（托盘每 500 ms 查一次各显示器顶边有没有菜单栏窗口），收起的灵动岛改为贴着顶边的 212 × 4 pt 细条，不挡标签页；升起和打开时仍是距顶部 6 pt 的胶囊和列表，提醒照常弹出卡片。在有刘海的屏幕上，收起高度等于物理刘海高度，收起宽度为摄像头区域宽度加 88 pt。透明面板在展开和收起时保持尺寸不变。
可见外形以响应时间 0.42 秒、阻尼比 0.8 的弹簧动画打开，然后在 300 ms 内关闭。
内容在延迟 120 ms 后用 180 ms 淡入。关闭时内容保留 360 ms 后再隐藏。
显示器变化和 macOS 的“减弱动态效果”会让外形尺寸变化立即生效。重复的快照保留当前的动画目标。
灵动岛和原有批准面板都使用扁平圆角按钮，主次按钮颜色区分明显。

列表可滚动浏览所有保留的条目。收到消息的行遵循灵动岛点击规则。
新消息和回复直接打开其对话。选择项、失败和不可达的目标显示详情。
单条发出的消息也显示详情。箭头在 200 ms 内展开、收起内联详情。
详情显示明确的操作按钮，能定位到会话时包括“查看 Codex”、“查看 CC”或“查看 AGY”。
失败的发出消息还提供“重发”。非待处理的修订提供“知道了”。
通知卡片提供“全部消息”以切换到完整列表。列表为空时显示一条提示，而不是隐藏灵动岛。

首次使用时，桌面查看状态把已有历史视为已查看。待处理的 `inbox`、`held`、用户提问和 `held_by_host` 条目仍保留。
在此基线之后，显式提醒（`notify=true`）的来信、由本人从收件箱交接/开启的会话消息以及首次出现的过期或拒收结果会一直保留，直到被查看；进行中的收件箱新建会话与离线会话自动恢复/代替会话在交接期间静默显示，自动交接完成后自动退出。
普通 agent 间自动协作消息（含接待会话自动回答与 FYI）、发送、投递、模型已读和回复回执从不产生未查看内容，也不会进入灵动岛或让已查看的消息重新出现。
带 `notify=true` 的回复有自己的消息正文，可以让其会话卡片重新出现。系统进度通知不会产生单独的卡片。
24 小时的时限和 50 条记录的窗口都不会移除未查看内容。
这个状态仅限本机。它不修改 `read_at`、投递、模型唤醒决策或批准结果。

每张卡片只显示一个主状态，优先级依次为：Reason 决定、CC 批准、未分配的收件箱条目、终止性失败、新内容。
待处理状态优先于较新的普通更新。其他新内容和未解决事项仍留在该卡片中。
标题栏把待处理卡片和有未查看内容的非待处理卡片分开计数，不计投递事件。
本地跳转成功后，点击收到消息的行、详情中的查看按钮或通知卡片的查看按钮，会确认已捕获的内容。
打开会话前，返回的宿主身份必须仍与卡片一致。被重新分配的消息会安全地失败，而不是打开另一个对话。
跳转失败时内容保持未查看。灵动岛上任何失败的操作都会在其下方用一条提示说明原因：提示出现后停留几秒（字越多越久，最多 8 秒）自动消失，灵动岛保持原样。失败不会在灵动岛上留下任何痕迹；下一个操作会立即结束提示。
点击快照之后记录的新消息和终止性失败保持未查看。非待处理卡片也提供“知道了”，包括无法定位会话的记录。
批量确认会校验每条本地消息及其修订，然后要么全部提交，要么全部不提交。打开 Ask 面板不确认任何消息内容。
确认非待处理卡片中的全部内容后，它会从灵动岛移除。待处理事项会一直保留，直到其底层条件解决，即使已经跳转过。
关闭灵动岛不确认任何修订，但已归档会话中详情被打开过的卡片除外：它什么都打不开，所以阅读其详情就算查看，在详情关闭时（点击收起、打开另一张卡片的详情，或关闭灵动岛）确认一次，灵动岛保持原样。Reason 无法检测用户是否在宿主应用内读了消息。
但它能看到本人回到了对话中：模型看到消息之后，本人在那里亲自发起的一轮会像点击一样，算作查看了消息正文（宿主内查看）。

Claude 暂扣的批准静默留在灵动岛中。其查看操作回到 Claude 的会话，由该会话掌管决定。
用户提问回到同一个原有的 Reason 批准面板。灵动岛不添加批准按钮，也不提供第二个决定入口。

桌面心跳决定 Reason 使用哪个展示渠道。最近没有心跳时，符合条件的事件回退为 Peerly 横幅，否则为会话提醒。
投递和唤醒决策仍留在各自现有的模块中。宿主自有的事件保持被动。
浏览器 API、MCP 工具和网络在线状态都无法发起这些桌面请求。

需验证首次使用基线、待处理事项保留、按修订确认、跳转失败和无法定位的更新。
还需验证被动的宿主状态、过期的批准 ID、横幅和会话提醒的回退，以及原生窗口操作。
不要把 `seen_by_model`、`replied` 或由忙转闲视为任务成功的证据。
