//! Mints the daemon's one-time local URL for the Peerly desktop window.
use crate::{
    client::Link,
    daemon::update,
    proto::{EngineInfo, Request},
};
use anyhow::Result;
use std::{
    future::Future,
    sync::Arc,
    time::{Duration, Instant},
};

/// How long `gui --url` waits for an older or retiring daemon to finish restarting onto this engine.
const READY_WAIT: Duration = Duration::from_secs(12);
const POLL: Duration = Duration::from_millis(150);

/// Whether the daemon answering `version` is older than this engine or already restarting onto an update.
fn daemon_restarting(info: &EngineInfo, mine: &str) -> bool {
    update::newer(mine, &info.version) || info.restarting_onto.is_some()
}

/// A one-time local URL. Only the desktop launcher reads this directly.
///
/// Right after an in-place Peerly update, the old daemon may still be draining `net.shutdown()` for a few
/// seconds while the newly reopened Peerly launcher asks for a window URL. Wait until the replacement daemon
/// is answering (or the short wait budget expires) so the window does not load against a dying loopback port.
pub async fn url(link: &Arc<Link>) -> Result<String> {
    let mine = update::version();
    let mut first = Some(link.clone());
    url_with(
        &mine,
        READY_WAIT,
        POLL,
        move || {
            let link = first.take().unwrap_or_else(|| Link::new(None));
            async move {
                let info = match link.call::<EngineInfo>(Request::Version).await {
                    Ok(info) => Some(info),
                    Err(e) if e.to_string().contains("unknown variant") => None,
                    Err(e) => return Probe::Err(e),
                };
                Probe::Ready { info, link }
            }
        },
        |link| async move { link.call::<String>(Request::Gui).await },
    )
    .await
}

enum Probe<C> {
    Ready { info: Option<EngineInfo>, link: C },
    Err(anyhow::Error),
}

async fn url_with<C, P, PFut, F, FFut>(
    mine: &str,
    wait: Duration,
    poll: Duration,
    mut probe: P,
    mut fetch: F,
) -> Result<String>
where
    P: FnMut() -> PFut,
    PFut: Future<Output = Probe<C>>,
    F: FnMut(C) -> FFut,
    FFut: Future<Output = Result<String>>,
{
    let deadline = Instant::now() + wait;
    loop {
        let can_retry = Instant::now() < deadline;
        match probe().await {
            Probe::Ready { info: Some(info), .. } if can_retry && daemon_restarting(&info, mine) => {}
            Probe::Ready { info: None, .. } if can_retry => {}
            Probe::Ready { link, .. } => match fetch(link).await {
                Ok(url) => return Ok(url),
                Err(_) if can_retry => {}
                Err(e) => return Err(e),
            },
            Probe::Err(_) if can_retry => {}
            Probe::Err(e) => return Err(e),
        }
        tokio::time::sleep(poll).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::anyhow;
    use std::collections::VecDeque;

    fn engine(version: &str, onto: Option<&str>) -> EngineInfo {
        EngineInfo {
            engine: crate::takeover::ENGINE.into(),
            version: version.into(),
            pid: 42,
            restarting_onto: onto.map(String::from),
        }
    }

    #[tokio::test]
    async fn url_waits_past_older_restarting_daemon_for_new_daemon() {
        let mut probes = VecDeque::from([
            Probe::Ready { info: Some(engine("1.0.36", Some("1.0.37"))), link: "old-port" },
            Probe::Err(anyhow!("this logical node is restarting; reconnect and retry")),
            Probe::Ready { info: Some(engine("1.0.37", None)), link: "new-port" },
        ]);
        let mut fetched = Vec::new();
        let url = url_with(
            "1.0.37",
            Duration::from_secs(2),
            Duration::from_millis(1),
            || {
                let next = probes.pop_front().expect("probe");
                async move { next }
            },
            |which| {
                fetched.push(which);
                async move { Ok(format!("http://127.0.0.1:50000/#token={which}")) }
            },
        )
        .await
        .unwrap();
        assert_eq!(url, "http://127.0.0.1:50000/#token=new-port");
        assert_eq!(fetched, vec!["new-port"], "must not mint a window URL from the dying older daemon");
    }

    #[tokio::test]
    async fn url_retries_when_gui_call_hits_retiring_daemon() {
        let mut probes = VecDeque::from([
            Probe::Ready { info: Some(engine("1.0.37", None)), link: "retiring" },
            Probe::Ready { info: Some(engine("1.0.37", None)), link: "fresh" },
        ]);
        let url = url_with(
            "1.0.37",
            Duration::from_secs(2),
            Duration::from_millis(1),
            || {
                let next = probes.pop_front().expect("probe");
                async move { next }
            },
            |which| async move {
                if which == "retiring" {
                    Err(anyhow!("this logical node is restarting; reconnect and retry"))
                } else {
                    Ok("http://127.0.0.1:50001/#token=fresh".into())
                }
            },
        )
        .await
        .unwrap();
        assert_eq!(url, "http://127.0.0.1:50001/#token=fresh");
    }

    #[tokio::test]
    async fn url_falls_back_to_running_daemon_after_wait_budget_expires() {
        // When an older daemon is waiting minutes in `restart_when_idle`, do not block opening the window forever.
        let url = url_with(
            "1.0.37",
            Duration::ZERO,
            Duration::from_millis(1),
            || async { Probe::Ready { info: Some(engine("1.0.36", Some("1.0.37"))), link: "busy-old" } },
            |which| async move { Ok(format!("http://127.0.0.1:50002/#token={which}")) },
        )
        .await
        .unwrap();
        assert_eq!(url, "http://127.0.0.1:50002/#token=busy-old");
    }
}
