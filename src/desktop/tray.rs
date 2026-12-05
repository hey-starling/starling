//! `reason network tray`: the menu bar icon (macOS). The background service starts it and it exits with the daemon. It
//! shows who's around and what their sessions are doing, and the messages waiting for you.

#[cfg(not(target_os = "macos"))]
pub fn run() -> anyhow::Result<()> {
    anyhow::bail!("the menu bar icon is macOS-only for now")
}

#[cfg(target_os = "macos")]
pub use mac::run;

#[cfg(target_os = "macos")]
mod mac {
    use crate::{
        CLI,
        client::Link,
        config::Config,
        daemon::update::{self, Check as Checks, UpdateSnapshot},
        desktop::island::{Interaction, Island, Revealed},
        i18n::Lang,
        proto::*,
        util, wizard,
    };
    use anyhow::{Result, anyhow};
    use objc2::{MainThreadMarker, rc::autoreleasepool};
    use objc2_app_kit::{
        NSApplication, NSApplicationActivationOptions, NSApplicationActivationPolicy, NSCellImagePosition, NSEventMask,
        NSImage, NSRunningApplication,
    };
    use objc2_foundation::{NSDate, NSDefaultRunLoopMode, NSString};
    use std::{
        io::{BufRead, Write},
        sync::{
            Arc, Mutex,
            atomic::{AtomicBool, AtomicU8, Ordering},
            mpsc,
        },
        time::{Duration, Instant},
    };
    use tokio::sync::mpsc as amsc;
    use tray_icon::{
        TrayIcon, TrayIconBuilder,
        menu::{IsMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem, Submenu},
    };

    fn load_lang(cell: &AtomicU8) -> Lang {
        if cell.load(Ordering::Relaxed) == 1 { Lang::En } else { Lang::Zh }
    }

    fn store_lang(cell: &AtomicU8, lang: Lang) {
        cell.store(u8::from(lang.is_en()), Ordering::Relaxed);
    }

    /// What the daemon says, every couple of seconds.
    struct View {
        /// Everything shown, to rebuild the menu only when something changed.
        key: String,
        team: Option<String>,
        person: String,
        machine: String,
        machines: Vec<(MachineInfo, Vec<SessionInfo>, usize)>,
    }

    enum Update {
        View(Box<View>),
        Attention(Attention),
        Disconnected,
        IslandResult(Result<(), String>),
        /// How the report of these reminders the island showed went: whether the daemon was told.
        Reminded(Vec<ReminderKey>, bool),
        Flash(&'static str),
        CheckUpdates,
        ReportCheck,
        CheckStarted(Checks, Option<u8>),
        Checked(Checks, Option<u8>),
        /// Its person clicked one of Peerly's banners.
        Clicked(BannerClick),
        OpenMessage(String),
        MessageProjects(String, Vec<ProjectPick>),
        /// Whether the system lets Peerly show banners, as Peerly says.
        Allowed(bool),
        /// Why something its person asked for didn't happen, for the island to say for a moment.
        Tip(String),
        /// The daemon is gone for good.
        Gone,
    }

    enum Action {
        OpenMessage {
            message_id: String,
            project: Option<String>,
        },
        Copy(String),
        CopyLink,
        Island(Interaction),
        /// Tells the daemon the island showed these reminders (`Request::AttentionReminded`), in the background.
        Reminded(Vec<ReminderKey>),
    }

    /// What the island says when the system lets Peerly show no banners: while it is collapsed, its person then hears
    /// only at their next turn in Claude Code or Codex of what it would have shown.
    fn banners_off(lang: Lang) -> &'static str {
        lang.pick(
            "Starling 的通知已关闭：可在「系统设置 › 通知」里打开 Starling",
            "Starling notifications are off: enable Starling in System Settings › Notifications",
        )
    }

    /// How long a click on a banner that opened Peerly waits for the island's first snapshot, to find its card in.
    const CLICK_WAIT: Duration = Duration::from_secs(10);

    /// Peerly, when it started this tray (`PEERLY_BANNERS`): it posts the banners the daemon has for its person under its
    /// own name, and says what came of them, and of clicks on them. A JSON line each way: this tray's stdout to Peerly
    /// (`{"post": Banner}`), Peerly's to its stdin (`FromPeerly`).
    struct Peerly {
        said: Mutex<Said>,
    }

    /// What Peerly said since the daemon was last told (`Request::Banners`).
    #[derive(Default)]
    struct Said {
        allowed: Option<bool>,
        posted: Vec<BannerPosted>,
    }

    #[derive(serde::Deserialize)]
    #[serde(rename_all = "snake_case")]
    enum FromPeerly {
        /// Whether the system lets it show banners now.
        Allowed(bool),
        /// What came of a banner it was handed.
        Posted(BannerPosted),
        /// Its person clicked a banner of its.
        Clicked(BannerClick),
        OpenMessage(String),
        CheckUpdates(bool),
        UpdateStatus(bool),
    }

    impl Peerly {
        fn started_this() -> Option<Arc<Self>> {
            let ours = std::env::var_os("PEERLY_BANNERS").is_some_and(|v| v == "1");
            ours.then(|| Arc::new(Self { said: Mutex::default() }))
        }

        /// Reads what Peerly says, on a thread of its own, till it closes this tray's stdin: clicks and whether it may
        /// show banners go to `tx`.
        fn listen(self: &Arc<Self>, tx: mpsc::Sender<Update>, initial_lang: Lang) {
            let peerly = self.clone();
            std::thread::spawn(move || {
                // The launcher drains cold-start URLs only once the input reader exists.
                let _ = peerly.send(serde_json::json!({"ready": true}));
                let _ = peerly.send(serde_json::json!({"language": initial_lang.as_str()}));
                for line in std::io::stdin().lock().lines() {
                    let Ok(line) = line else { break };
                    match serde_json::from_str::<FromPeerly>(&line) {
                        Ok(FromPeerly::Allowed(allowed)) => {
                            peerly.said.lock().unwrap().allowed = Some(allowed);
                            let _ = tx.send(Update::Allowed(allowed));
                        }
                        Ok(FromPeerly::Posted(posted)) => peerly.said.lock().unwrap().posted.push(posted),
                        Ok(FromPeerly::Clicked(click)) => {
                            let _ = tx.send(Update::Clicked(click));
                        }
                        Ok(FromPeerly::OpenMessage(url)) => {
                            if let Some(id) = crate::desktop::message_link::message_id(&url) {
                                message_log(id, "tray", "received", None);
                                let _ = tx.send(Update::OpenMessage(id.into()));
                            }
                        }
                        Ok(FromPeerly::CheckUpdates(true)) => {
                            let _ = tx.send(Update::CheckUpdates);
                        }
                        Ok(FromPeerly::UpdateStatus(true)) => {
                            let _ = tx.send(Update::ReportCheck);
                        }
                        Ok(FromPeerly::CheckUpdates(false) | FromPeerly::UpdateStatus(false)) => {}
                        Err(e) => eprintln!("[{}] from Peerly: {e}", util::now_ms()),
                    }
                }
            });
        }

        fn send(&self, message: serde_json::Value) -> std::io::Result<()> {
            let mut out = std::io::stdout().lock();
            writeln!(out, "{message}").and_then(|_| out.flush())
        }

        /// Hands Peerly `banner` to post; one it can't be handed wasn't shown.
        fn post(&self, banner: &Banner) {
            if self.send(serde_json::json!({ "post": banner })).is_err() {
                self.said.lock().unwrap().posted.push(BannerPosted { id: banner.id.clone(), shown: false });
            }
        }

        /// What Peerly said, for the daemon.
        fn take(&self) -> (Option<bool>, Vec<BannerPosted>) {
            let mut said = self.said.lock().unwrap();
            (said.allowed, std::mem::take(&mut said.posted))
        }

        /// What it said, the daemon not told: told the next time.
        fn untold(&self, mut posted: Vec<BannerPosted>) {
            let mut said = self.said.lock().unwrap();
            posted.append(&mut said.posted);
            said.posted = posted;
        }
    }

    impl Checks {
        fn message(&self, progress: Option<u8>, lang: Lang) -> serde_json::Value {
            let (state, detail) = match self {
                Self::Idle => ("idle", None),
                Self::Checking => ("checking", None),
                Self::Downloading => ("downloading", None),
                Self::Installing => ("installing", None),
                Self::Current => ("current", None),
                Self::Installed(version) => ("installed", Some(version.as_str())),
                Self::Skipped(reason) => {
                    let detail = match reason.as_str() {
                        "gh is not installed" => lang.pick(
                            "请安装 GitHub CLI（cli.github.com），然后运行 gh auth login。",
                            "Install GitHub CLI (cli.github.com), then run `gh auth login`.",
                        ),
                        "gh is not logged in" => lang.pick(
                            "请在终端运行 gh auth login，使用有权访问发布仓库的账号登录。",
                            "Run `gh auth login` in a terminal with an account that can access the release repo.",
                        ),
                        _ => reason,
                    };
                    ("failed", Some(detail))
                }
                Self::Unavailable(reason) | Self::Failed(reason) => ("failed", Some(reason.as_str())),
            };
            let progress = matches!(self, Self::Downloading).then_some(progress).flatten();
            serde_json::json!({
                "update_status": {
                    "version": update::version(),
                    "state": state,
                    "detail": detail,
                    "progress": progress,
                }
            })
        }

        /// The line in the status item's menu and its brief notice.
        fn feedback(&self, lang: Lang) -> Option<(String, &'static str)> {
            match self {
                Self::Idle | Self::Checking | Self::Downloading | Self::Installing => None,
                Self::Current => Some(if lang.is_en() {
                    (format!("Up to date ({})", update::version()), "up to date")
                } else {
                    (format!("已是最新（{}）", update::version()), "已是最新")
                }),
                Self::Installed(v) => Some(if lang.is_en() {
                    (format!("Updated to {v}: restarting on it"), "updated")
                } else {
                    (format!("已更新到 {v}，正在重启"), "已更新")
                }),
                Self::Skipped(reason) => Some(if lang.is_en() {
                    let fix = if reason == "gh is not installed" {
                        "install it from cli.github.com"
                    } else {
                        "run `gh auth login` in a terminal"
                    };
                    (format!("Can't update: {reason}; {fix}"), "can't update")
                } else {
                    let fix = if reason == "gh is not installed" {
                        "请前往 cli.github.com 安装"
                    } else {
                        "请在终端运行 `gh auth login`"
                    };
                    (format!("无法更新：{reason}；{fix}"), "无法更新")
                }),
                Self::Unavailable(reason) => Some(if lang.is_en() {
                    (format!("Can't update: {}", util::one_line(reason, 80)), "can't update")
                } else {
                    (format!("无法更新：{}", util::one_line(reason, 80)), "无法更新")
                }),
                Self::Failed(reason) => Some(if lang.is_en() {
                    (format!("Couldn't update: {}", util::one_line(reason, 80)), "update failed")
                } else {
                    (format!("更新失败：{}", util::one_line(reason, 80)), "更新失败")
                }),
            }
        }
    }

    enum ManualCheck {
        Starting,
        Running,
    }

    pub fn run() -> Result<()> {
        let mtm = MainThreadMarker::new().ok_or_else(|| anyhow!("the menu bar icon needs the main thread"))?;
        let app = NSApplication::sharedApplication(mtm);
        // A menu bar item only: no Dock icon, no app menu.
        app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
        app.finishLaunching();

        let mut lang = crate::i18n::resolve(Config::read().language);
        let shared_lang = Arc::new(AtomicU8::new(u8::from(lang.is_en())));
        let (tx, updates) = mpsc::channel();
        let (act, actions) = amsc::unbounded_channel();
        let peerly = Peerly::started_this();
        if let Some(peerly) = &peerly {
            peerly.listen(tx.clone(), lang);
        }

        let tray = TrayIconBuilder::new()
            .with_tooltip(crate::BRAND)
            // TODO(brand): keep NSStatusItem autosave name so existing users keep their menu bar icon position.
            .with_autosave_name("com.reasonmachines.network.tray")
            .with_menu(Box::new(Menu::new()))
            .build()?;
        set_icon(&tray, false, None, mtm);
        // In a pool as each turn of the loop is, or the windows it starts with outlive the displays they are for.
        let mut island = autoreleasepool(|_| Island::new(mtm, lang));
        let available = Arc::new(AtomicBool::new(island.is_available()));
        tokio::spawn(poll(tx.clone(), actions, available.clone(), peerly.clone(), shared_lang.clone()));
        let (start_check, check_requests) = amsc::unbounded_channel();
        tokio::spawn(watch_checks(tx.clone(), check_requests));
        let parent = util::parent_pid();
        let mut shown: Option<Box<View>> = None;
        let mut checks = Checks::default();
        let mut check_progress = None;
        let mut manual_check = None;
        let has_peerly_window = peerly.is_some();
        let show = |v: &View, checks: &Checks, lang: Lang| {
            tray.set_menu(Some(Box::new(menu(v, checks, has_peerly_window, lang))))
        };
        let report_check = |checks: &Checks, progress: Option<u8>, lang: Lang| {
            if let Some(peerly) = &peerly {
                let _ = peerly.send(checks.message(progress, lang));
            }
        };
        let show_check = |v: Option<&View>, checks: &Checks, progress: Option<u8>, lang: Lang| {
            if let Some(v) = v {
                show(v, checks, lang);
            }
            report_check(checks, progress, lang);
        };
        let mut flash: Option<(&str, Instant)> = None;
        let mut attention_at: Option<Instant> = None;
        // A click on a banner, with when: done once the island can find its card (`CLICK_WAIT`).
        let mut clicked: Option<(BannerClick, Instant)> = None;
        let mut said_off = false;
        loop {
            // AppKit autoreleases as it goes, the island's windows too: without a pool each turn, nothing it lets go
            // of is ever freed.
            autoreleasepool(|_| {
                // Frames only while the island moves; otherwise input or the half-second poll ends the wait.
                let until = NSDate::dateWithTimeIntervalSinceNow(island.wait().as_secs_f64());
                // SAFETY: the main thread's event loop, with AppKit's own run loop mode.
                let ev = unsafe {
                    app.nextEventMatchingMask_untilDate_inMode_dequeue(
                        NSEventMask::Any,
                        Some(&until),
                        NSDefaultRunLoopMode,
                        true,
                    )
                };
                if let Some(ev) = ev.filter(|ev| !Island::is_wake(ev)) {
                    app.sendEvent(&ev);
                }
                if let Some(action) = island.next_action() {
                    let _ = act.send(Action::Island(action));
                }
                // Reminders the island showed: the daemon is told apart from what its person does, nothing waiting on it.
                for reminded in island.reports() {
                    let _ = act.send(Action::Reminded(reminded));
                }
                available.store(island.is_available(), Ordering::Relaxed);
                if !island.is_available() {
                    attention_at = None;
                }
                let mut changed = false;
                while let Ok(ev) = MenuEvent::receiver().try_recv() {
                    if let Some(msg) = open_window_message(ev.id.as_ref()) {
                        if let Some(peerly) = &peerly {
                            let _ = peerly.send(msg);
                        }
                        continue;
                    }
                    match ev.id.as_ref() {
                        "link" => {
                            let _ = act.send(Action::CopyLink);
                        }
                        "update" => {
                            let _ = tx.send(Update::CheckUpdates);
                        }
                        "hide" => hide(),
                        // Peerly goes with it; the daemon goes on.
                        "quit" => std::process::exit(0),
                        id => {
                            if let Some(addr) = id.strip_prefix("copy:") {
                                let _ = act.send(Action::Copy(addr.to_string()));
                            }
                        }
                    }
                }
                while let Ok(u) = updates.try_recv() {
                    match u {
                        Update::View(v) if shown.as_ref().is_none_or(|s| s.key != v.key) => {
                            show(&v, &checks, lang);
                            shown = Some(v);
                            changed = true;
                        }
                        Update::View(_) => {}
                        Update::Attention(snapshot) => {
                            if let Some(next_lang) = snapshot.language
                                && next_lang != lang
                            {
                                lang = next_lang;
                                store_lang(&shared_lang, lang);
                                island.set_lang(lang);
                                if let Some(peerly) = &peerly {
                                    let _ = peerly.send(serde_json::json!({"language": lang.as_str()}));
                                }
                                show_check(shown.as_deref(), &checks, check_progress, lang);
                            }
                            attention_at = Some(Instant::now());
                            island.update(snapshot);
                        }
                        Update::Disconnected => {
                            attention_at = None;
                            island.disconnected();
                        }
                        Update::IslandResult(result) => island.result(result.err()),
                        Update::Reminded(keys, told) => island.reported(keys, told),
                        Update::Flash(text) => {
                            flash = Some((text, Instant::now()));
                            changed = true;
                        }
                        Update::CheckUpdates if checks.can_check() && start_check.send(()).is_ok() => {
                            manual_check = Some(ManualCheck::Starting);
                            checks = Checks::Checking;
                            check_progress = None;
                            show_check(shown.as_deref(), &checks, check_progress, lang);
                            flash = Some((lang.pick("检查中…", "checking…"), Instant::now()));
                            changed = true;
                        }
                        Update::CheckUpdates | Update::ReportCheck => report_check(&checks, check_progress, lang),
                        // A watch result queued before the request was accepted belongs to the previous check.
                        Update::Checked(..) if matches!(manual_check, Some(ManualCheck::Starting)) => {}
                        Update::CheckStarted(found, progress) | Update::Checked(found, progress) => {
                            if manual_check.is_some() {
                                let feedback = found.feedback(lang);
                                if matches!(found, Checks::Idle) || feedback.is_some() {
                                    flash = feedback.map(|(_, text)| (text, Instant::now()));
                                    manual_check = None;
                                } else {
                                    manual_check = Some(ManualCheck::Running);
                                }
                            }
                            let state_changed = checks != found;
                            checks = found;
                            check_progress = progress;
                            if state_changed {
                                show_check(shown.as_deref(), &checks, check_progress, lang);
                                changed = true;
                            } else {
                                report_check(&checks, check_progress, lang);
                            }
                        }
                        Update::Clicked(click) => clicked = Some((click, Instant::now())),
                        Update::OpenMessage(message_id) => {
                            let _ = act.send(Action::OpenMessage { message_id, project: None });
                        }
                        Update::MessageProjects(id, projects) => island.pick_message_project(&id, &projects),
                        Update::Allowed(false) if !said_off => {
                            said_off = true;
                            island.tell(banners_off(lang));
                        }
                        Update::Allowed(allowed) => said_off &= !allowed,
                        Update::Tip(text) => island.tell(&text),
                        // Not 0, which says the person closed it: whoever started it may start it again.
                        Update::Gone => std::process::exit(3),
                    }
                }
                // Peerly opened by the click: its card can be found once the island has the daemon's snapshot.
                let waiting =
                    |at: &Instant| island.is_available() && attention_at.is_none() && at.elapsed() < CLICK_WAIT;
                if let Some((click, _)) = clicked.take_if(|(_, at)| !waiting(at)) {
                    match click {
                        BannerClick::Message { message_id } => match island.reveal(&message_id) {
                            Revealed::Go(action) => {
                                let _ = act.send(Action::Island(action));
                            }
                            Revealed::Card => {}
                            Revealed::Missing => {
                                island.show_list();
                            }
                        },
                        BannerClick::List => {
                            island.show_list();
                        }
                    }
                }
                if flash.is_some_and(|(_, at)| at.elapsed() > Duration::from_secs(2)) {
                    flash = None;
                    changed = true;
                }
                if attention_at.is_some_and(|at| at.elapsed() > Duration::from_secs(6)) {
                    attention_at = None;
                    island.disconnected();
                }
                if changed {
                    let v = shown.as_deref();
                    let online = v.is_some_and(|v| v.machines.iter().any(|(m, ..)| m.online && !m.is_me));
                    let title = flash.map(|(t, _)| t.to_string());
                    set_icon(&tray, online, title.as_deref(), mtm);
                }
                // Our daemon exited (we were handed to launchd): go with it.
                if util::parent_pid() != parent {
                    std::process::exit(0);
                }
            });
        }
    }

    /// Two speech bubbles, filled while a teammate is connected, plus an optional title (a brief notice).
    fn set_icon(tray: &TrayIcon, online: bool, title: Option<&str>, mtm: MainThreadMarker) {
        let name = if online { "bubble.left.and.bubble.right.fill" } else { "bubble.left.and.bubble.right" };
        if let Some(button) = tray.ns_status_item().and_then(|i| i.button(mtm)) {
            let image = NSImage::imageWithSystemSymbolName_accessibilityDescription(
                &NSString::from_str(name),
                Some(&NSString::from_str(crate::BRAND)),
            );
            button.setImage(image.as_deref());
            button.setImagePosition(NSCellImagePosition::ImageLeft);
        }
        // Also resizes the clickable area to fit the new image and title.
        tray.set_title(title.map(|t| format!(" {t}")));
    }

    fn window_menu_entry(in_team: bool, has_peerly_window: bool, lang: Lang) -> Option<(&'static str, &'static str)> {
        if !has_peerly_window {
            return None;
        }
        Some(if in_team {
            ("open_window", lang.pick(concat!("打开 ", crate::brand!()), concat!("Open ", crate::brand!())))
        } else {
            ("open_room", lang.pick("加入或创建房间…", "Join or create a room…"))
        })
    }

    fn open_window_message(menu_id: &str) -> Option<serde_json::Value> {
        match menu_id {
            "open_room" => Some(serde_json::json!({"open_window": "room"})),
            "open_window" => Some(serde_json::json!({"open_window": "default"})),
            _ => None,
        }
    }

    fn menu(v: &View, checks: &Checks, has_peerly_window: bool, lang: Lang) -> Menu {
        let menu = Menu::new();
        let info = |text: &str| MenuItem::new(text, false, None);
        let sep = PredefinedMenuItem::separator;
        let mut items: Vec<Box<dyn IsMenuItem>> = Vec::new();
        match &v.team {
            Some(t) => items.push(Box::new(info(&if lang.is_en() {
                format!("{t} · you're {} on {}", v.person, v.machine)
            } else {
                format!("{t} · 当前是 {}（{}）", v.person, v.machine)
            }))),
            None => {
                items.push(Box::new(info(lang.pick("尚未加入团队", "Not in a team yet"))));
                if let Some((id, label)) = window_menu_entry(false, has_peerly_window, lang) {
                    items.push(Box::new(MenuItem::with_id(id, label, true, None)));
                } else {
                    items.push(Box::new(info(&if lang.is_en() {
                        format!("Run `{CLI}` in a terminal to set up")
                    } else {
                        format!("在终端运行 `{CLI}` 完成配置")
                    })));
                }
            }
        }
        items.push(Box::new(sep()));
        for (m, sessions, without) in &v.machines {
            let dot = if m.online || m.is_me { "●" } else { "○" };
            let label = format!("{dot} {} · {} · {}", m.person, m.machine, how(m, lang));
            if sessions.is_empty() && *without == 0 {
                // Enabled (it does nothing): a greyed-out line would read as offline.
                items.push(Box::new(MenuItem::with_id("none", label, true, None)));
                continue;
            }
            let sub = Submenu::new(label, true);
            for s in sessions {
                let place = match (&s.repo, &s.branch) {
                    (Some(r), Some(b)) => format!("{r}@{b}"),
                    (Some(r), None) => r.clone(),
                    _ => s.cwd.clone(),
                };
                let _ = sub.append(&MenuItem::with_id(
                    format!("copy:{}", s.address),
                    format!("{} · {} · {} · {place}", s.name, s.agent, s.status),
                    true,
                    None,
                ));
                if let Some(doing) = &s.doing {
                    let doing: String = doing.chars().take(70).collect();
                    let _ = sub.append(&info(&format!("    {doing}")));
                }
            }
            if *without > 0 {
                let _ = sub.append(&info(&if lang.is_en() {
                    format!("+ {without} without {}", crate::BRAND)
                } else {
                    format!("+ {without} 个未接入 {}", crate::BRAND)
                }));
            }
            let _ = sub.append(&sep());
            let _ = sub.append(&info(lang.pick("点击会话复制地址", "Click a session to copy its address")));
            items.push(Box::new(sub));
        }
        items.push(Box::new(sep()));
        if v.team.is_some() {
            if let Some((id, label)) = window_menu_entry(true, has_peerly_window, lang) {
                items.push(Box::new(MenuItem::with_id(id, label, true, None)));
            }
            items.push(Box::new(MenuItem::with_id("link", lang.pick("复制团队链接", "Copy team link"), true, None)));
        }
        let progress = match checks {
            Checks::Checking => Some(lang.pick("正在检查更新…", "Checking for updates…")),
            Checks::Downloading => Some(lang.pick("正在下载更新…", "Downloading update…")),
            Checks::Installing => Some(lang.pick("正在安装更新…", "Installing update…")),
            _ => None,
        };
        if let Some(progress) = progress {
            items.push(Box::new(info(progress)));
        } else {
            items.push(Box::new(MenuItem::with_id(
                "update",
                lang.pick("检查更新", "Check for updates"),
                checks.can_check(),
                None,
            )));
            if let Some((found, _)) = checks.feedback(lang) {
                items.push(Box::new(info(&format!("    {found}"))));
            }
        }
        if crate::desktop::peerly::app().is_some() {
            items.push(Box::new(MenuItem::with_id("quit", lang.pick("退出 Starling", "Quit Starling"), true, None)));
        } else {
            items.push(Box::new(MenuItem::with_id(
                "hide",
                lang.pick("隐藏菜单栏图标", "Hide menu bar icon"),
                true,
                None,
            )));
        }
        let refs: Vec<&dyn IsMenuItem> = items.iter().map(|i| i.as_ref()).collect();
        let _ = menu.append_items(&refs);
        menu
    }

    fn how(m: &MachineInfo, lang: Lang) -> String {
        if m.is_me {
            return lang.pick("本机", "this Mac").into();
        }
        match (m.online, &m.link, m.rtt_ms, m.last_seen) {
            (true, Some(l), Some(r), _) => format!("{l} {r}ms"),
            (true, ..) => lang.pick("已连接", "connected").into(),
            (false, _, _, Some(t)) => {
                if lang.is_en() {
                    format!("offline {}", util::ago(t, util::now_ms()))
                } else {
                    format!("离线 {}", util::ago(t, util::now_ms()))
                }
            }
            _ => lang.pick("尚未上线", "not seen yet").into(),
        }
    }

    /// Serializes the start acknowledgement with the live updates it can observe.
    async fn watch_checks(tx: mpsc::Sender<Update>, mut starts: amsc::UnboundedReceiver<()>) {
        let link = Link::existing();
        let mut after = None;
        let mut reconnect = false;
        loop {
            let (result, start) = tokio::select! {
                biased;
                request = starts.recv() => {
                    if request.is_none() { return; }
                    (link.call::<UpdateSnapshot>(Request::UpdateStatus { check: true, after: None }).await, true)
                }
                found = async {
                    if reconnect {
                        tokio::time::sleep(Duration::from_secs(2)).await;
                    }
                    link.call::<UpdateSnapshot>(Request::UpdateStatus { check: false, after }).await
                } => (found, false),
            };
            reconnect = result.is_err();
            match result {
                Ok(found) if start || after != Some(found.revision) => {
                    after = Some(found.revision);
                    let change = if start {
                        Update::CheckStarted(found.check, found.progress)
                    } else {
                        Update::Checked(found.check, found.progress)
                    };
                    if tx.send(change).is_err() {
                        return;
                    }
                }
                Ok(_) => {}
                Err(e) => {
                    after = None;
                    if start {
                        let detail = util::one_line(&format!("{e:#}"), 300);
                        if tx.send(Update::CheckStarted(Checks::Failed(detail), None)).is_err() {
                            return;
                        }
                    }
                }
            }
        }
    }

    /// Hidden for good: `reason network setup` brings it back.
    fn hide() -> ! {
        if let Ok(mut cfg) = Config::load_strict() {
            cfg.tray = false;
            let _ = cfg.save();
        }
        std::process::exit(0)
    }

    async fn poll(
        tx: mpsc::Sender<Update>,
        mut actions: amsc::UnboundedReceiver<Action>,
        available: Arc<AtomicBool>,
        peerly: Option<Arc<Peerly>>,
        shared_lang: Arc<AtomicU8>,
    ) {
        let opening = Arc::new(Mutex::new(std::collections::HashSet::<String>::new()));
        let link = Link::existing();
        let mut tick = tokio::time::interval(Duration::from_secs(2));
        let mut fails = 0;
        let snapshots = std::sync::Arc::new(tokio::sync::Mutex::new(()));
        loop {
            let update = tokio::select! {
                _ = tick.tick() => {
                    let mut attention_ok = false;
                    // A hidden notebook island cannot own banners; let the existing heartbeat fallback expire.
                    if available.load(Ordering::Relaxed) {
                        let snapshot_guard = snapshots.lock().await;
                        let snapshot = match link.call(Request::Attention).await {
                            Ok(snapshot) => Update::Attention(snapshot),
                            Err(_) => Update::Disconnected,
                        };
                        attention_ok = matches!(&snapshot, Update::Attention(_));
                        if tx.send(snapshot).is_err() { return; }
                        drop(snapshot_guard);
                    }
                    // Asking is Peerly being open, whether or not the island can show anything now.
                    if let Some(peerly) = &peerly {
                        let (allowed, posted) = peerly.take();
                        let request = Request::Banners { allowed, posted: posted.clone() };
                        match link.call::<Vec<Banner>>(request).await {
                            Ok(banners) => banners.iter().for_each(|banner| peerly.post(banner)),
                            Err(_) => peerly.untold(posted),
                        }
                    }
                    match view(&link).await {
                    Ok(v) => {
                        fails = 0;
                        Update::View(Box::new(v))
                    }
                    Err(_) if attention_ok => {
                        fails = 0;
                        continue;
                    }
                    Err(_) if fails >= 15 => Update::Gone,
                    Err(_) => {
                        fails += 1;
                        continue;
                    }
                    }
                },
                Some(a) = actions.recv() => match a {
                    Action::OpenMessage { message_id, project } | Action::Island(Interaction::OpenMessage { message_id, project }) => {
                        if !opening.lock().unwrap().insert(message_id.clone()) { continue; }
                        let (link, tx, opening, lang) = (link.clone(), tx.clone(), opening.clone(), load_lang(&shared_lang));
                        tokio::spawn(async move {
                            let result = open_message(&link, &tx, &message_id, project, lang).await;
                            opening.lock().unwrap().remove(&message_id);
                            let _ = tx.send(Update::IslandResult(result.map_err(|e| e.to_string())));
                        });
                        continue;
                    },
                    Action::Copy(text) => {
                        let lang = load_lang(&shared_lang);
                        Update::Flash(if wizard::copy(&text) {
                            lang.pick("已复制", "copied")
                        } else {
                            lang.pick("复制失败", "couldn't copy")
                        })
                    }
                    Action::CopyLink => {
                        let lang = load_lang(&shared_lang);
                        match link.call::<LinkInfo>(Request::Link { new: false }).await {
                            Ok(l) if wizard::copy(&l.url) => Update::Flash(lang.pick("已复制团队链接", "team link copied")),
                            _ => Update::Flash(lang.pick("复制失败", "couldn't copy")),
                        }
                    }
                    // Not an action of the person's: nothing waits for it or says how it went; failing, it is told
                    // again later.
                    Action::Reminded(keys) => {
                        let (link, tx) = (link.clone(), tx.clone());
                        tokio::spawn(async move {
                            let request = Request::AttentionReminded { keys: keys.clone() };
                            let told = match link.call::<serde_json::Value>(request).await {
                                Ok(_) => true,
                                Err(e) => {
                                    eprintln!("[{}] reporting reminders shown: {e:#}", util::now_ms());
                                    false
                                }
                            };
                            let _ = tx.send(Update::Reminded(keys, told));
                        });
                        continue;
                    },
                    Action::Island(action) => {
                        let (link, tx, snapshots, available, lang) =
                            (link.clone(), tx.clone(), snapshots.clone(), available.clone(), load_lang(&shared_lang));
                        let read = matches!(action, Interaction::Read { .. });
                        tokio::spawn(async move {
                            let result = open_attention(&link, action, lang).await.map_err(|e| e.to_string());
                            // Publish every older poll before the post-view refresh, so viewed cards cannot reappear.
                            let _snapshot_guard = snapshots.lock().await;
                            if result.is_ok() && available.load(Ordering::Relaxed) {
                                let update = match link.call(Request::Attention).await {
                                    Ok(snapshot) => Update::Attention(snapshot),
                                    Err(_) => Update::Disconnected,
                                };
                                let _ = tx.send(update);
                            }
                            // Not a click of its person's: nothing waits on it, and failing, its cards are still there.
                            match result {
                                Err(e) if read => eprintln!("[{}] marking read cards viewed: {e}", util::now_ms()),
                                _ if read => {}
                                result => {
                                    let _ = tx.send(Update::IslandResult(result));
                                }
                            }
                        });
                        continue;
                    },
                },
            };
            if tx.send(update).is_err() {
                return;
            }
        }
    }

    async fn open_message(
        link: &Arc<Link>,
        tx: &mpsc::Sender<Update>,
        id: &str,
        project: Option<String>,
        lang: Lang,
    ) -> Result<()> {
        open_message_with(
            link,
            tx,
            id,
            project,
            lang,
            |window| async move { focus_session(&window, lang).await },
            |stage, result, agent| message_log(id, stage, result, agent),
        )
        .await
    }

    async fn open_message_with<F, Fut, Report>(
        link: &Arc<Link>,
        tx: &mpsc::Sender<Update>,
        id: &str,
        project: Option<String>,
        lang: Lang,
        focus: F,
        report: Report,
    ) -> Result<()>
    where
        F: Fn(SessionWindow) -> Fut,
        Fut: std::future::Future<Output = Result<()>>,
        Report: Fn(&'static str, &'static str, Option<&str>),
    {
        let request = |start_if_unassigned| Request::MessageOpen {
            message_id: id.into(),
            project: project.clone(),
            start_if_unassigned,
        };
        let mut waiting = "";
        for attempt in 0..=180 {
            if attempt == 0 {
                report("resolve", "requested", None);
            }
            match link.call::<MessageOpening>(request(attempt == 0)).await {
                Ok(MessageOpening::Window { window }) => {
                    report("resolve", "window", Some(&window.agent));
                    report("host", "requested", Some(&window.agent));
                    let agent = window.agent.clone();
                    let result = focus(window).await;
                    report("host", if result.is_ok() { "dispatched" } else { "failed" }, Some(&agent));
                    return result;
                }
                Ok(MessageOpening::Projects { projects }) => {
                    report("resolve", "projects", None);
                    let _ = tx.send(Update::MessageProjects(id.into(), projects));
                    return Ok(());
                }
                Ok(MessageOpening::Starting) => {
                    if waiting != "starting" {
                        report("resolve", "waiting", None);
                    }
                    waiting = "starting";
                }
                Err(e) if crate::daemon::attention::is_running_here_error(&e.to_string()) => {
                    if waiting != "busy" {
                        report("resolve", "busy", None);
                    }
                    waiting = "busy";
                }
                Err(e) => {
                    report("resolve", "failed", None);
                    return Err(e);
                }
            }
            if attempt == 0 {
                let _ = tx.send(Update::Tip(
                    lang.pick(
                        "正在等待消息交接完成，随后打开对应会话…",
                        "Waiting for message handoff to finish before opening the session…",
                    )
                    .into(),
                ));
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        report("resolve", "timeout", None);
        Err(anyhow!(lang.pick(
            "消息仍在交接或后台处理中；完成后请再次点击，交接失败可再次点击重试",
            "Message is still handing off or running in the background; click again once it finishes, or click again to retry if it failed",
        )))
    }

    // Fixed stages only; the launcher discards tray stderr. Reuse the existing private daemon log.
    fn message_log(id: &str, stage: &'static str, result: &'static str, agent: Option<&str>) {
        let _ = message_log_at(&crate::paths::log(), id, stage, result, agent);
    }

    fn message_log_at(
        path: &std::path::Path,
        id: &str,
        stage: &'static str,
        result: &'static str,
        agent: Option<&str>,
    ) -> std::io::Result<()> {
        if crate::desktop::message_link::url(id).is_none() {
            return Ok(());
        }
        let agent = match agent {
            Some("codex") => "codex",
            Some("claude-code") => "claude-code",
            Some("agy") => "agy",
            _ => "unknown",
        };
        let mut file = std::fs::OpenOptions::new().append(true).open(path)?;
        writeln!(file, "[{}] message link {stage} {result} id={id} agent={agent}", util::now_ms())
    }

    async fn open_attention(link: &std::sync::Arc<Link>, interaction: Interaction, lang: Lang) -> Result<()> {
        match interaction {
            Interaction::OpenMessage { .. } => Err(anyhow!(
                lang.pick("消息链接须通过本机入口打开", "Message links must be opened via the local entry point")
            )),
            Interaction::Resend { message_id } => {
                link.call::<SendResult>(Request::MessageResend { message_id }).await.map(|_| ())
            }
            Interaction::Viewed { updates } | Interaction::Read { updates } => {
                if updates.is_empty() {
                    return Ok(());
                }
                link.call::<serde_json::Value>(Request::AttentionViewed { updates }).await.map(|_| ())
            }
            Interaction::Settle { message_id, release } => {
                let settled: usize =
                    link.call(Request::Settle { ids: vec![message_id], release }).await.map_err(|_| {
                        anyhow!(lang.pick(
                            "这条消息已不在待批准列表里，请刷新后重试",
                            "This message is no longer pending approval; refresh and try again",
                        ))
                    })?;
                anyhow::ensure!(
                    settled == 1,
                    "{}",
                    lang.pick("这条消息已经处理过了", "This message has already been handled")
                );
                Ok(())
            }
            // The daemon says, in the person's words, why it can't (the message handled meanwhile, no agent here, the
            // project picked no longer one it may go to).
            Interaction::Start { message_id, project } => {
                link.call::<serde_json::Value>(Request::InboxStart { message_id, project }).await.map(|_| ())
            }
            // The island's own menu: never the tray's to do.
            Interaction::Pick { .. } => Err(anyhow!(lang.pick("请先选项目", "Choose a project first"))),
            Interaction::Outbox => Err(anyhow!(lang.pick("请在灵动岛中打开发件箱", "Open Outbox from the island"))),
            Interaction::Ignore { message_id } => {
                link.call::<serde_json::Value>(Request::InboxIgnore { message_id }).await.map(|_| ())
            }
            Interaction::Ask { request_id } => {
                let pid: u32 = link.call(Request::FocusAsk { request_id }).await?;
                let pid = i32::try_from(pid)?;
                let application =
                    NSRunningApplication::runningApplicationWithProcessIdentifier(pid).ok_or_else(|| {
                        anyhow!(lang.pick(
                            "原审批窗口已结束，请刷新后重试",
                            "The original approval window has closed; refresh and try again",
                        ))
                    })?;
                #[allow(deprecated)]
                let focused = application.activateWithOptions(
                    NSApplicationActivationOptions::ActivateAllWindows
                        | NSApplicationActivationOptions::ActivateIgnoringOtherApps,
                );
                anyhow::ensure!(
                    focused,
                    "{}",
                    lang.pick(
                        "无法聚焦原审批窗口，请手动选择该窗口",
                        "Could not focus the approval window; please select it manually",
                    )
                );
                Ok(())
            }
            Interaction::Session { message_id, agent, session_id, updates } => {
                let target: SessionWindow = link.call(Request::SessionWindow { message_id }).await?;
                ensure_card_session(&target, &agent, &session_id, lang)?;
                focus_session(&target, lang).await?;
                if !updates.is_empty() {
                    link.call::<serde_json::Value>(Request::AttentionViewed { updates }).await?;
                }
                Ok(())
            }
        }
    }

    fn ensure_card_session(target: &SessionWindow, agent: &str, session_id: &str, lang: Lang) -> Result<()> {
        anyhow::ensure!(
            target.agent == agent && target.session_id == session_id,
            "{}",
            lang.pick("消息的接收会话已更新，请刷新后重试", "The receiving session has changed; refresh and try again")
        );
        Ok(())
    }

    async fn focus_session(target: &SessionWindow, lang: Lang) -> Result<()> {
        focus_session_with(target, lang, |route| crate::desktop::navigation::open_desktop_link_in(route, lang)).await
    }

    async fn focus_session_with<F, Fut>(target: &SessionWindow, lang: Lang, open: F) -> Result<()>
    where
        F: FnOnce(crate::desktop::navigation::DesktopLink) -> Fut,
        Fut: std::future::Future<Output = Result<()>>,
    {
        if target.agent == crate::hosts::agent::AGY
            && target.tty.is_none()
            && target.started
            && !crate::hosts::agy::in_desktop_app(&target.session_id)
        {
            return Err(anyhow!(if lang.is_en() {
                format!(
                    "This background AGY session was started by agy CLI and is not shown in Antigravity Desktop; run `agy --conversation {}` in a terminal to continue",
                    target.session_id
                )
            } else {
                format!(
                    "该 AGY 后台会话由 agy CLI 创建，桌面端暂不可见；请在终端运行 agy --conversation {} 接着看",
                    target.session_id
                )
            }));
        }
        if let Some(link) = crate::desktop::navigation::desktop_link_in(target, lang)? {
            let opened = open(link).await;
            return match opened {
                Err(e) if target.agent == "codex" && target.started => Err(anyhow!(if lang.is_en() {
                    format!(
                        "Failed to open Codex session: {e}; run `codex resume {}` in a terminal to continue",
                        target.session_id
                    )
                } else {
                    format!("Codex 原会话打开请求失败：{e}；可在终端运行 codex resume {} 接着看", target.session_id)
                })),
                Err(e) if target.agent == crate::hosts::agent::AGY && target.started => Err(anyhow!(if lang.is_en() {
                    format!(
                        "Failed to open AGY session: {e}; run `agy --conversation {}` in a terminal to continue",
                        target.session_id
                    )
                } else {
                    format!("AGY 原会话打开请求失败：{e}；可在终端运行 agy --conversation {} 接着看", target.session_id)
                })),
                result => result,
            };
        }
        if target.tty.is_some() {
            return focus_terminal(target.tty.as_deref(), lang).await;
        }
        // One started here that runs nowhere: Claude's desktop app takes it in, and opens it.
        if target.agent == crate::hosts::agent::CLAUDE_CODE && target.started && target.pid == 0 {
            return crate::hosts::claude::open_in_desktop(&target.session_id, lang).await;
        }
        Err(anyhow!(lang.pick(
            "该会话没有可定位的桌面窗口或终端标签页，请在对应宿主中查看",
            "No desktop window or terminal tab could be found for this session; open it in its host app",
        )))
    }

    // Selects only an existing tab with the exact live session's TTY. No command or keystroke enters the session.
    const FOCUS_TERMINAL: &str = r#"function run([tty, lang]) {
  let errors = []
  const terminal = Application('com.apple.Terminal')
  if (terminal.running()) {
    try {
      for (const window of terminal.windows()) {
        for (const tab of window.tabs()) {
          if (tab.tty() !== tty) continue
          window.selectedTab = tab
          window.frontmost = true
          terminal.activate()
          return 'focused'
        }
      }
    } catch (error) { errors.push(String(error)) }
  }
  const iterm = Application('com.googlecode.iterm2')
  if (iterm.running()) {
    try {
      for (const window of iterm.windows()) {
        for (const tab of window.tabs()) {
          for (const session of tab.sessions()) {
            if (session.tty() !== tty) continue
            session.select()
            tab.select()
            window.select()
            iterm.activate()
            return 'focused'
          }
        }
      }
    } catch (error) { errors.push(String(error)) }
  }
  const missing = lang === 'en' ? 'Terminal or iTerm2 tab for this session was not found' : '未找到该会话所在的 Terminal 或 iTerm2 标签页'
  throw new Error(errors.length ? errors.join('; ') : missing)
}"#;

    async fn focus_terminal(tty: Option<&str>, lang: Lang) -> Result<()> {
        let tty = tty.filter(|tty| tty.starts_with("/dev/tty") && !tty.contains(['\n', '\r'])).ok_or_else(|| {
            anyhow!(lang.pick("原会话没有可定位的终端标签页", "Original session has no terminal tab to focus"))
        })?;
        let mut command = tokio::process::Command::new("/usr/bin/osascript");
        command
            .args(["-l", "JavaScript", "-e", FOCUS_TERMINAL, tty, lang.as_str()])
            .kill_on_drop(true)
            .stdin(std::process::Stdio::null());
        let output = tokio::time::timeout(Duration::from_secs(30), command.output()).await.map_err(|_| {
            anyhow!(lang.pick(
                "定位原会话超时，请检查终端的自动化权限",
                "Timed out locating the session; check Automation permissions for your terminal",
            ))
        })??;
        anyhow::ensure!(
            output.status.success(),
            "{}{}",
            lang.pick("无法定位原会话：", "Could not locate original session: "),
            String::from_utf8_lossy(&output.stderr).trim()
        );
        Ok(())
    }

    async fn view(link: &std::sync::Arc<Link>) -> Result<View> {
        let d: Directory = link.call(Request::Who { me: None, filter: None, all: false, recent: false }).await?;
        let machines = d
            .machines
            .iter()
            .map(|m| {
                let mine = |s: &&SessionInfo| s.person == m.person && s.machine == m.machine;
                let on: Vec<SessionInfo> =
                    d.sessions.iter().filter(mine).filter(|s| s.tier != Tier::None).cloned().collect();
                let without = d.sessions.iter().filter(mine).filter(|s| s.tier == Tier::None).count();
                (m.clone(), on, without)
            })
            .collect();
        let key = serde_json::to_string(&(&d.team, &d.person, &d.machine, &machines))?;
        Ok(View { key, team: d.team, person: d.person, machine: d.machine, machines })
    }

    #[cfg(test)]
    mod check_tests {
        use super::*;

        #[test]
        fn a_check_from_the_menu_says_what_it_found_and_what_would_let_it_update() {
            let (line, text) = Checks::Current.feedback(Lang::En).unwrap();
            assert_eq!((line, text), (format!("Up to date ({})", update::version()), "up to date"));
            let (zh_line, zh_text) = Checks::Current.feedback(Lang::Zh).unwrap();
            assert_eq!((zh_line, zh_text), (format!("已是最新（{}）", update::version()), "已是最新"));
            let (line, _) = Checks::Skipped("gh is not logged in".into()).feedback(Lang::En).unwrap();
            assert!(line.starts_with("Can't update: gh is not logged in") && line.contains("gh auth login"), "{line}");
            let (line, _) = Checks::Skipped("gh is not installed".into()).feedback(Lang::En).unwrap();
            assert!(line.contains("cli.github.com"), "{line}");
            // One line, however long the error.
            let (line, text) = Checks::Failed(format!("no release found\n(HTTP 404: Not Found {})", "x".repeat(200)))
                .feedback(Lang::En)
                .unwrap();
            assert_eq!(text, "update failed");
            assert!(line.starts_with("Couldn't update: no release found (HTTP 404") && !line.contains('\n'), "{line}");
            assert!(line.chars().count() <= "Couldn't update: ".len() + 80, "{line}");
        }

        #[test]
        fn peerly_gets_the_current_check_state_and_outcome_details() {
            for (checks, progress, state, detail, expected_progress, can_check) in [
                (Checks::default(), None, "idle", None, None, true),
                (Checks::Checking, Some(25), "checking", None, None, false),
                (Checks::Downloading, Some(42), "downloading", None, Some(42), false),
                (Checks::Downloading, None, "downloading", None, None, false),
                (Checks::Installing, Some(100), "installing", None, None, false),
                (Checks::Current, None, "current", None, None, true),
                (Checks::Installed("1.0.32".into()), None, "installed", Some("1.0.32"), None, false),
                (Checks::Failed("offline".into()), None, "failed", Some("offline"), None, true),
            ] {
                assert_eq!(
                    checks.message(progress, Lang::Zh),
                    serde_json::json!({
                        "update_status": {
                            "version": update::version(),
                            "state": state,
                            "detail": detail,
                            "progress": expected_progress,
                        }
                    })
                );
                assert_eq!(checks.can_check(), can_check, "{state}");
            }
            let login = Checks::Skipped("gh is not logged in".into()).message(None, Lang::Zh);
            assert_eq!(login["update_status"]["state"], "failed");
            assert!(login["update_status"]["detail"].as_str().unwrap().contains("gh auth login"));
            let login_en = Checks::Skipped("gh is not logged in".into()).message(None, Lang::En);
            assert!(login_en["update_status"]["detail"].as_str().unwrap().contains("Run `gh auth login`"));
        }
    }

    #[cfg(test)]
    mod navigation_tests {
        use super::*;

        #[tokio::test]
        async fn message_click_waits_for_ipc_then_dispatches_the_original_once_and_surfaces_open_failure() {
            use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
            for (busy, fail) in [(true, false), (false, false), (true, true)] {
                let folder = std::env::temp_dir().join(format!("rn-click-{}", ulid::Ulid::generate()));
                std::fs::create_dir(&folder).unwrap();
                let program = folder.join("fake-open");
                std::fs::write(
                    &program,
                    format!(
                        "#!/bin/sh\nprintf '%s\\n' \"$@\" > \"$(dirname \"$0\")/args\"\nexit {}\n",
                        if fail { 7 } else { 0 }
                    ),
                )
                .unwrap();
                util::chmod(&program, 0o700).unwrap();
                let socket = folder.join("ipc.sock");
                let listener = tokio::net::UnixListener::bind(&socket).unwrap();
                let id = "01ARZ3NDEKTSV4RRFFQ69G5FAV";
                let thread = "11111111-1111-4111-8111-111111111111";
                let target = SessionWindow {
                    pid: 0,
                    tty: None,
                    agent: "codex".into(),
                    session_id: thread.into(),
                    host_session_id: None,
                    started: true,
                };
                let server = tokio::spawn(async move {
                    let (stream, _) = listener.accept().await.unwrap();
                    let (read, mut write) = stream.into_split();
                    let mut read = BufReader::new(read);
                    for first in [true, false] {
                        let mut line = String::new();
                        read.read_line(&mut line).await.unwrap();
                        let frame: Frame<Request> = serde_json::from_str(&line).unwrap();
                        let Request::MessageOpen { message_id, start_if_unassigned, .. } = frame.body else {
                            panic!("a message click must not open details or send other commands")
                        };
                        assert_eq!(message_id, id);
                        assert_eq!(start_if_unassigned, first);
                        let reply = if first && busy {
                            Reply::err(frame.id, anyhow!("后台处理中，处理完才能在 Codex 里打开"))
                        } else {
                            let opening = if first {
                                MessageOpening::Starting
                            } else {
                                MessageOpening::Window { window: target.clone() }
                            };
                            Reply::ok(frame.id, serde_json::to_value(opening).unwrap())
                        };
                        write
                            .write_all(format!("{}\n", serde_json::to_string(&reply).unwrap()).as_bytes())
                            .await
                            .unwrap();
                    }
                });
                let link = Link::at(socket);
                let (tx, _rx) = mpsc::channel();
                let stages = std::cell::RefCell::new(Vec::new());
                let result = open_message_with(
                    &link,
                    &tx,
                    id,
                    None,
                    Lang::Zh,
                    move |window| {
                        let program = program.clone();
                        async move {
                            focus_session_with(&window, Lang::Zh, |route| async move {
                                crate::desktop::navigation::open_desktop_link_using(&program, route, Lang::Zh).await
                            })
                            .await
                        }
                    },
                    |stage, result, _| stages.borrow_mut().push((stage, result)),
                )
                .await;
                server.abort();
                let _ = server.await;
                drop(link);
                let args = std::fs::read_to_string(folder.join("args")).unwrap();
                std::fs::remove_dir_all(folder).unwrap();
                assert_eq!(
                    args.lines().collect::<Vec<_>>(),
                    ["-b", "com.openai.codex", &format!("codex://threads/{thread}")]
                );
                assert_eq!(
                    result.is_err(),
                    fail,
                    "the initial wait must reach the original, and open failures must propagate: {result:?}"
                );
                if fail {
                    assert!(result.unwrap_err().to_string().contains("exit status: 7"));
                }
                let stages = stages.into_inner();
                assert_eq!(stages.iter().filter(|s| **s == ("host", "requested")).count(), 1);
                assert_eq!(stages.last(), Some(&("host", if fail { "failed" } else { "dispatched" })));
            }
        }

        #[test]
        fn message_link_stages_reach_the_existing_log_without_untrusted_text() {
            let path = std::env::temp_dir().join(format!("rn-link-log-{}", ulid::Ulid::generate()));
            std::fs::write(&path, "").unwrap();
            message_log_at(&path, "01ARZ3NDEKTSV4RRFFQ69G5FAV", "resolve", "window", Some("codex")).unwrap();
            message_log_at(&path, "01ARZ3NDEKTSV4RRFFQ69G5FAV", "host", "failed", Some("private-agent-text")).unwrap();
            message_log_at(&path, "invalid\nprivate-message", "tray", "received", None).unwrap();
            let logged = std::fs::read_to_string(&path).unwrap();
            std::fs::remove_file(path).unwrap();
            assert_eq!(logged.lines().count(), 2);
            assert!(logged.contains("message link resolve window id=01ARZ3NDEKTSV4RRFFQ69G5FAV agent=codex"));
            assert!(logged.contains("message link host failed id=01ARZ3NDEKTSV4RRFFQ69G5FAV agent=unknown"));
            assert!(!logged.contains("private-"));
        }

        #[test]
        fn a_retargeted_message_cannot_open_or_acknowledge_the_previous_session_card() {
            let target = SessionWindow {
                pid: 1,
                tty: None,
                agent: "codex".into(),
                session_id: "original-session".into(),
                host_session_id: None,
                started: false,
            };
            assert!(ensure_card_session(&target, "codex", "original-session", Lang::Zh).is_ok());
            assert!(ensure_card_session(&target, "codex", "new-session", Lang::Zh).is_err());
            assert!(
                ensure_card_session(&target, crate::hosts::agent::CLAUDE_CODE, "original-session", Lang::Zh).is_err()
            );
        }

        #[tokio::test]
        async fn navigation_rejects_special_routes_and_invalid_desktop_ids_before_opening_an_app() {
            let mut target = SessionWindow {
                pid: 1,
                tty: None,
                agent: "codex".into(),
                session_id: String::new(),
                host_session_id: None,
                started: false,
            };
            for id in ["new", "wake", "11111111-1111-4111-8111-111111111111?prompt=run"] {
                target.session_id = id.into();
                assert!(focus_session(&target, Lang::Zh).await.unwrap_err().to_string().contains("ID 无法验证"));
                assert!(
                    focus_session(&target, Lang::En).await.unwrap_err().to_string().contains("could not be verified")
                );
            }
            target.session_id = "11111111-1111-4111-8111-111111111111".into();
            target.agent = crate::hosts::agent::CLAUDE_CODE.into();
            for id in [
                "11111111-1111-4111-8111-111111111111",
                "local_new",
                "local_11111111-1111-4111-8111-111111111111&new=1",
            ] {
                target.host_session_id = Some(id.into());
                assert!(
                    focus_session(&target, Lang::Zh).await.unwrap_err().to_string().contains("桌面会话 ID 无法验证")
                );
                assert!(
                    focus_session(&target, Lang::En)
                        .await
                        .unwrap_err()
                        .to_string()
                        .contains("Claude Desktop session ID")
                );
            }
        }

        #[test]
        fn peerly_tray_offers_room_entry_before_join_and_window_after_join() {
            assert_eq!(window_menu_entry(false, true, Lang::Zh), Some(("open_room", "加入或创建房间…")));
            assert_eq!(window_menu_entry(true, true, Lang::Zh), Some(("open_window", "打开 Starling")));
            assert_eq!(window_menu_entry(false, true, Lang::En), Some(("open_room", "Join or create a room…")));
            assert_eq!(window_menu_entry(true, true, Lang::En), Some(("open_window", "Open Starling")));
            assert_eq!(window_menu_entry(false, false, Lang::Zh), None);
            assert_eq!(window_menu_entry(true, false, Lang::Zh), None);
            assert_eq!(open_window_message("open_room"), Some(serde_json::json!({"open_window": "room"})));
            assert_eq!(open_window_message("open_window"), Some(serde_json::json!({"open_window": "default"})));
            assert_eq!(open_window_message("link"), None);
        }

        #[test]
        fn cli_spawned_agy_surfaces_cli_hint_while_desktop_agy_opens_antigravity() {
            let folder = std::env::temp_dir().join(format!("rn-agy-nav-{}", ulid::Ulid::generate()));
            let desktop = folder.join("antigravity");
            std::fs::create_dir_all(&desktop).unwrap();
            let program = folder.join("fake-open");
            std::fs::write(&program, "#!/bin/sh\nprintf '%s\\n' \"$@\" > \"$(dirname \"$0\")/args\"\n").unwrap();
            util::chmod(&program, 0o700).unwrap();

            let id = "11111111-1111-4111-8111-111111111111";
            let cli_target = SessionWindow {
                pid: 0,
                tty: None,
                agent: crate::hosts::agent::AGY.into(),
                session_id: id.into(),
                host_session_id: None,
                started: true,
            };
            let desktop_target = SessionWindow { started: false, ..cli_target.clone() };
            let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();

            crate::hosts::agy::with_data_dirs(std::slice::from_ref(&desktop), || {
                rt.block_on(async {
                    let mut called = false;
                    for lang in [Lang::Zh, Lang::En] {
                        let err = focus_session_with(&cli_target, lang, |_| {
                            called = true;
                            async { Ok(()) }
                        })
                        .await
                        .unwrap_err()
                        .to_string();
                        assert!(err.contains(&format!("agy --conversation {id}")), "{err}");
                    }
                    assert!(!called, "CLI-spawned AGY outside desktop dir must not invoke open");

                    focus_session_with(&desktop_target, Lang::Zh, |route| {
                        let program = program.clone();
                        async move {
                            crate::desktop::navigation::open_desktop_link_using(&program, route, Lang::Zh).await
                        }
                    })
                    .await
                    .unwrap();
                });
            });
            let args = std::fs::read_to_string(folder.join("args")).unwrap();
            assert_eq!(args.lines().collect::<Vec<_>>(), ["-b", "com.google.antigravity"]);
            let _ = std::fs::remove_dir_all(&folder);
        }
    }
}
