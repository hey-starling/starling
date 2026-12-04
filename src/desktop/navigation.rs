//! Exact desktop conversation links shared by the tray and notifications. Never creates a thread.
#![cfg_attr(not(target_os = "macos"), allow(dead_code))]
use crate::{
    hosts::{agent, codex},
    proto::SessionWindow,
};
use anyhow::{Result, ensure};
use std::{path::Path, process::Stdio};

pub struct DesktopLink {
    pub bundle: &'static str,
    pub url: String,
}

pub fn desktop_link(target: &SessionWindow) -> Result<Option<DesktopLink>> {
    desktop_link_in(target, crate::i18n::Lang::Zh)
}

pub fn desktop_link_in(target: &SessionWindow, lang: crate::i18n::Lang) -> Result<Option<DesktopLink>> {
    link(target, codex_desktop, lang)
}

/// Gives macOS a link for a verified desktop conversation. Success means macOS accepted the request.
pub async fn open_desktop_link(link: DesktopLink) -> Result<()> {
    open_desktop_link_in(link, crate::i18n::Lang::Zh).await
}

pub async fn open_desktop_link_in(link: DesktopLink, lang: crate::i18n::Lang) -> Result<()> {
    open_desktop_link_using(Path::new("/usr/bin/open"), link, lang).await
}

pub(super) async fn open_desktop_link_using(program: &Path, link: DesktopLink, lang: crate::i18n::Lang) -> Result<()> {
    let mut cmd = tokio::process::Command::new(program);
    cmd.args(["-b", link.bundle]);
    if !link.url.is_empty() {
        cmd.arg(&link.url);
    }
    let status = cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status().await?;
    ensure!(
        status.success(),
        "{}",
        if lang.is_en() {
            format!("Cannot open the original session; make sure the host app is installed ({status})")
        } else {
            format!("无法打开原会话，请确认对应宿主已安装（{status}）")
        }
    );
    Ok(())
}

fn link(
    target: &SessionWindow,
    is_codex_desktop: impl Fn(u32) -> bool,
    lang: crate::i18n::Lang,
) -> Result<Option<DesktopLink>> {
    ensure!(
        codex::uuid(&target.session_id),
        "{}",
        lang.pick("原会话 ID 无法验证", "Original session ID could not be verified")
    );
    if target.agent == agent::CLAUDE_CODE
        && let Some(id) = target.host_session_id.as_deref()
    {
        ensure!(
            id.strip_prefix("local_").is_some_and(codex::uuid),
            "{}",
            lang.pick("原 Claude 桌面会话 ID 无法验证", "Original Claude Desktop session ID could not be verified")
        );
        return Ok(Some(DesktopLink {
            bundle: "com.anthropic.claudefordesktop",
            url: format!("claude://code/continue?session={id}"),
        }));
    }
    if target.tty.is_none() && target.agent == "codex" && (target.started || is_codex_desktop(target.pid)) {
        return Ok(Some(DesktopLink {
            bundle: "com.openai.codex",
            url: format!("codex://threads/{}", target.session_id),
        }));
    }
    if target.tty.is_none() && target.agent == agent::AGY {
        return Ok(Some(DesktopLink { bundle: "com.google.antigravity", url: String::new() }));
    }
    Ok(None)
}
#[cfg(target_os = "macos")]
fn codex_desktop(mut pid: u32) -> bool {
    use crate::util;
    use objc2_app_kit::NSRunningApplication;
    if !util::process_args(pid).is_some_and(|args| args.iter().any(|arg| arg == "app-server")) {
        return false;
    }
    for _ in 0..8 {
        if NSRunningApplication::runningApplicationWithProcessIdentifier(pid as i32)
            .and_then(|app| app.bundleIdentifier())
            .is_some_and(|id| id.to_string() == "com.openai.codex")
        {
            return true;
        }
        let Some((parent, _)) = util::process(pid).filter(|(parent, _)| *parent > 1 && *parent != pid) else {
            break;
        };
        pid = parent;
    }
    false
}
#[cfg(not(target_os = "macos"))]
fn codex_desktop(_: u32) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    const ID: &str = "11111111-1111-4111-8111-111111111111";
    fn target() -> SessionWindow {
        SessionWindow {
            pid: 123,
            tty: None,
            agent: "codex".into(),
            session_id: ID.into(),
            host_session_id: None,
            started: false,
        }
    }
    #[test]
    fn feishu_and_tray_share_exact_desktop_links_and_terminal_fallbacks() {
        let lang = crate::i18n::Lang::Zh;
        let mut t = target();
        assert!(link(&t, |_| false, lang).unwrap().is_none());
        assert_eq!(link(&t, |_| true, lang).unwrap().unwrap().url, format!("codex://threads/{ID}"));
        t.tty = Some("/dev/ttys001".into());
        assert!(link(&t, |_| true, lang).unwrap().is_none());
        t.started = true;
        assert!(link(&t, |_| true, lang).unwrap().is_none());
        t.tty = None;
        assert_eq!(link(&t, |_| false, lang).unwrap().unwrap().url, format!("codex://threads/{ID}"));
        t.agent = agent::CLAUDE_CODE.into();
        assert!(link(&t, |_| false, lang).unwrap().is_none(), "a CLI UUID cannot be invented into a Claude desktop ID");
        t.host_session_id = Some(format!("local_{ID}"));
        assert_eq!(
            link(&t, |_| false, lang).unwrap().unwrap().url,
            format!("claude://code/continue?session=local_{ID}")
        );
        t.host_session_id = Some(ID.into());
        assert!(link(&t, |_| false, lang).is_err());
        t = target();
        t.session_id = format!("{ID}?new=1");
        assert!(link(&t, |_| true, lang).is_err());

        t = target();
        t.agent = agent::AGY.into();
        let desktop_agy = link(&t, |_| false, lang).unwrap().unwrap();
        assert_eq!((desktop_agy.bundle, desktop_agy.url.as_str()), ("com.google.antigravity", ""));
        t.tty = Some("/dev/ttys002".into());
        assert!(link(&t, |_| false, lang).unwrap().is_none(), "terminal AGY focuses its terminal tab instead");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn open_desktop_link_omits_empty_url_when_activating_bundle() {
        let dir = std::env::temp_dir().join(format!("rn-nav-{}", ulid::Ulid::generate()));
        std::fs::create_dir_all(&dir).unwrap();
        let bin = dir.join("fake-open");
        std::fs::write(&bin, "#!/bin/sh\nprintf '%s\\n' \"$@\" > \"$(dirname \"$0\")/args\"\n").unwrap();
        crate::util::chmod(&bin, 0o755).unwrap();
        open_desktop_link_using(
            &bin,
            DesktopLink { bundle: "com.google.antigravity", url: String::new() },
            crate::i18n::Lang::Zh,
        )
        .await
        .unwrap();
        let args = std::fs::read_to_string(dir.join("args")).unwrap();
        assert_eq!(args.lines().collect::<Vec<_>>(), ["-b", "com.google.antigravity"]);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
