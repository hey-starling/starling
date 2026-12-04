//! Connection to the local daemon, starting it if needed. Long-lived clients (`reason-network mcp`) reconnect on their
//! own and re-register their sessions, so a daemon restart is invisible to the agent.

use crate::{ipc, paths, proto::*};
use anyhow::{Result, anyhow, bail};
use serde::de::DeserializeOwned;
use serde_json::Value;
use std::{
    collections::HashMap,
    process::{Command, Stdio},
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    sync::{mpsc, oneshot},
};

type Pending = Arc<Mutex<HashMap<u64, oneshot::Sender<Reply>>>>;
type Unmatched = Arc<Mutex<Option<String>>>;

/// A tool's overall deadline or cancellation also removes its unanswered request.
struct PendingCall<'a> {
    pending: &'a Pending,
    id: u64,
}

impl Drop for PendingCall<'_> {
    fn drop(&mut self) {
        self.pending.lock().unwrap().remove(&self.id);
    }
}

/// How long a call waits for the daemon's answer, at most: an older daemon never answers a request it doesn't know (it
/// fails it under no id), and the caller mustn't wait for good. Calls that wait on purpose get that long, and more.
fn patience(req: &Request) -> Duration {
    match req {
        // Waiting for a message or the person's answer, or for them to approve a project added from an agent's shell:
        // as long as the daemon waits, and a minute more.
        Request::Inbox { .. } | Request::Ask { .. } | Request::UpdatePeerly { .. } => {
            Duration::from_secs(MAX_WAIT + 60)
        }
        Request::AddProject { confirm: true, .. } => Duration::from_secs(CONFIRM_SECS + 60),
        // Over the network, or through the person's folders.
        Request::CreateTeam { .. }
        | Request::Join { .. }
        | Request::Invite { .. }
        | Request::Link { .. }
        | Request::Remove { .. }
        | Request::Leave { .. }
        | Request::SetRelay { .. }
        | Request::Proof { .. }
        | Request::Projects { .. } => Duration::from_secs(600),
        _ => Duration::from_secs(120),
    }
}

/// A line from the daemon: an event, or the reply to a call, handed to the call. A failure under no id (`0`: an older
/// daemon that couldn't read a request) goes to the one call waiting when there is just one: it can only be that
/// call's, as this client sends nothing else. With several waiting, it is kept for whichever then gets no answer. A reply
/// under the id of a call no longer waiting (its time was up) is dropped: it is no other call's.
fn dispatch(line: &str, pending: &Pending, unmatched: &Unmatched, events: Option<&mpsc::UnboundedSender<Event>>) {
    let Ok(v) = serde_json::from_str::<Value>(line) else { return };
    if v.get("event").is_some() {
        if let (Some(events), Ok(ev)) = (events, serde_json::from_value::<Event>(v)) {
            let _ = events.send(ev);
        }
        return;
    }
    let Ok(mut reply) = serde_json::from_value::<Reply>(v) else { return };
    let mut waiting = pending.lock().unwrap();
    if let Some(tx) = waiting.remove(&reply.id) {
        let _ = tx.send(reply);
        return;
    }
    // Under an id no call waits for any more: the late answer to one whose time was up. Only a failure under no id (0)
    // is an older daemon's, about a request it couldn't read.
    if reply.ok || reply.id != 0 {
        return;
    }
    if waiting.len() == 1 {
        let (id, tx) = waiting.drain().next().expect("one waiting");
        let said = reply.error.take().unwrap_or_default();
        reply.id = id;
        reply.error = Some(format!("the network daemon can't read this request ({said}); is it an older version?"));
        let _ = tx.send(reply);
    } else {
        *unmatched.lock().unwrap() = reply.error;
    }
}

/// This client's version, which it registers sessions with.
const VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Clone)]
struct Conn {
    tx: mpsc::UnboundedSender<String>,
    pending: Pending,
    /// The last failure the daemon answered under no request's id: an older daemon can't read a request it doesn't
    /// know, and says so this way. Told to a call that then gets no answer.
    unmatched: Unmatched,
    alive: Arc<AtomicBool>,
    /// The tasks that read and write it: each holds half of the socket, so both must end for it to close.
    io: [tokio::task::AbortHandle; 2],
}

impl Conn {
    /// Closes the connection now, without the reconnecting a dropped one starts.
    fn close(&self) {
        self.alive.store(false, Ordering::SeqCst);
        for task in &self.io {
            task.abort();
        }
    }
}

/// What a client that doesn't start the daemon (`Link::existing`) says when none is running.
pub const NOT_RUNNING: &str = "the network daemon isn't running";

/// A request went to the daemon, and its connection closed before it answered (it exited, or was killed): whether it
/// acted on the request can't be told from here. Not said of one that never went (no connection, or none to write to).
#[derive(Debug)]
pub struct Unanswered;

impl std::fmt::Display for Unanswered {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("network daemon connection closed")
    }
}

impl std::error::Error for Unanswered {}

/// Until a connection is installed, cancellation must close both socket halves too.
struct Connecting(Option<Conn>);

impl Drop for Connecting {
    fn drop(&mut self) {
        if let Some(conn) = &self.0 {
            conn.close();
        }
    }
}

pub struct Link {
    conn: tokio::sync::Mutex<Option<Conn>>,
    regs: Mutex<HashMap<String, SessionReg>>,
    /// Where pushed events go. `None` for one-shot clients, which also don't reconnect.
    events: Option<mpsc::UnboundedSender<Event>>,
    next_id: AtomicU64,
    /// Start the daemon when it isn't running.
    start: bool,
    /// Whether `reconnect` is running for it: one at a time.
    reconnecting: AtomicBool,
    /// Whether this client registered as the Antigravity desktop sidecar (`Request::RegisterAgySidecar`).
    agy_sidecar: AtomicBool,
    /// The daemon's socket when it isn't this state folder's (tests).
    #[cfg(all(test, unix))]
    socket: Option<std::path::PathBuf>,
    /// Once: holds `reconnect` between connecting and letting go, telling the first and waiting on the second (tests:
    /// the new connection dropping right then).
    #[cfg(all(test, unix))]
    handover: Mutex<Option<Arc<(tokio::sync::Notify, tokio::sync::Notify)>>>,
}

impl Link {
    pub fn new(events: Option<mpsc::UnboundedSender<Event>>) -> Arc<Self> {
        Self::with(events, true)
    }

    /// A one-shot client that never starts the daemon: it fails while none is running.
    pub fn existing() -> Arc<Self> {
        Self::with(None, false)
    }

    /// A client with an event stream that never starts the daemon: waits for a running daemon to appear.
    pub fn existing_events(events: mpsc::UnboundedSender<Event>) -> Arc<Self> {
        Self::with(Some(events), false)
    }

    /// A one-shot client of the daemon at `socket` (tests).
    #[cfg(all(test, unix))]
    pub(crate) fn at(socket: std::path::PathBuf) -> Arc<Self> {
        let mut link = Arc::into_inner(Self::with(None, false)).expect("only this");
        link.socket = Some(socket);
        Arc::new(link)
    }

    fn with(events: Option<mpsc::UnboundedSender<Event>>, start: bool) -> Arc<Self> {
        Arc::new(Link {
            conn: Default::default(),
            regs: Default::default(),
            events,
            next_id: AtomicU64::new(1),
            start,
            reconnecting: AtomicBool::new(false),
            agy_sidecar: AtomicBool::new(false),
            #[cfg(all(test, unix))]
            socket: None,
            #[cfg(all(test, unix))]
            handover: Mutex::new(None),
        })
    }

    pub async fn call<T: DeserializeOwned>(self: &Arc<Self>, req: Request) -> Result<T> {
        let conn = self.connect().await?;
        let v = self.raw(&conn, &req).await?;
        Ok(serde_json::from_value(v)?)
    }

    pub async fn register(self: &Arc<Self>, reg: SessionReg) -> Result<Registered> {
        let r = self.call(Request::Register { session: reg.clone(), version: Some(VERSION.into()) }).await?;
        remember(&mut self.regs.lock().unwrap(), reg);
        Ok(r)
    }

    pub async fn register_agy_sidecar(self: &Arc<Self>) -> Result<()> {
        self.call::<Value>(Request::RegisterAgySidecar).await?;
        self.agy_sidecar.store(true, Ordering::SeqCst);
        Ok(())
    }

    /// How a registered session was said to be reached.
    pub fn registered_tier(&self, key: &str) -> Option<Tier> {
        self.regs.lock().unwrap().get(key).map(|r| r.tier)
    }

    async fn raw(&self, conn: &Conn, req: &Request) -> Result<Value> {
        self.raw_within(conn, req, patience(req)).await
    }

    async fn raw_within(&self, conn: &Conn, req: &Request, patience: Duration) -> Result<Value> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        conn.pending.lock().unwrap().insert(id, tx);
        let _waiting = PendingCall { pending: &conn.pending, id };
        let line = serde_json::to_string(&Frame { id, body: req })?;
        conn.tx.send(line).map_err(|_| anyhow!("network daemon connection closed"))?;
        let reply = match tokio::time::timeout(patience, rx).await {
            Ok(reply) => reply.map_err(|_| anyhow::Error::new(Unanswered))?,
            Err(_) => {
                conn.pending.lock().unwrap().remove(&id);
                let said =
                    conn.unmatched.lock().unwrap().take().map(|e| format!(" (it said: {e})")).unwrap_or_default();
                bail!(
                    "no answer from the network daemon in {}s{said}; it may be busy or unresponsive. Check {} \
                     and its daemon log at {}, then retry once it responds. Before retrying a send, check \
                     whether it was already accepted to avoid sending it twice",
                    patience.as_secs(),
                    crate::BRAND,
                    crate::paths::log().display()
                )
            }
        };
        if reply.ok {
            Ok(reply.result.unwrap_or(Value::Null))
        } else {
            bail!(reply.error.unwrap_or_else(|| "unknown error".into()))
        }
    }

    async fn connect(self: &Arc<Self>) -> Result<Conn> {
        let mut slot = self.conn.lock().await;
        if let Some(c) = slot.as_ref()
            && c.alive.load(Ordering::Relaxed)
        {
            return Ok(c.clone());
        }
        let mut opening = Connecting(Some(self.spawn_io(self.dial().await?)));
        let c = opening.0.as_ref().expect("connection just opened");
        let regs: Vec<SessionReg> = self.regs.lock().unwrap().values().cloned().collect();
        for reg in regs {
            let register = Request::Register { session: reg.clone(), version: Some(VERSION.into()) };
            if let Err(e) = self.raw(c, &register).await {
                // Its folder was taken off the network meanwhile: it stays off, and the rest reconnect.
                let text = e.to_string();
                if !text.starts_with(crate::config::NOT_REGISTERED) && text != crate::config::OFF_HERE {
                    // Not left open: the daemon would keep it, one more for every try.
                    c.close();
                    return Err(e);
                }
                self.regs.lock().unwrap().remove(&reg.key);
            }
        }
        if self.agy_sidecar.load(Ordering::SeqCst)
            && let Err(e) = self.raw(c, &Request::RegisterAgySidecar).await
        {
            c.close();
            return Err(e);
        }
        let c = opening.0.take().expect("connection just opened");
        *slot = Some(c.clone());
        Ok(c)
    }

    async fn dial(&self) -> Result<ipc::Stream> {
        #[cfg(all(test, unix))]
        if let Some(path) = &self.socket {
            return Ok(ipc::Stream::connect(path).await?);
        }
        connect_or_start(self.start).await
    }

    fn spawn_io(self: &Arc<Self>, stream: ipc::Stream) -> Conn {
        let (rd, mut wr) = tokio::io::split(stream);
        let (tx, mut rx) = mpsc::unbounded_channel::<String>();
        let writer = tokio::spawn(async move {
            while let Some(mut line) = rx.recv().await {
                line.push('\n');
                if wr.write_all(line.as_bytes()).await.is_err() {
                    break;
                }
            }
        });
        let (pending, unmatched, alive) = (Pending::default(), Unmatched::default(), Arc::new(AtomicBool::new(true)));
        let (events, link) = (self.events.clone(), Arc::downgrade(self));
        let reader = tokio::spawn({
            let (pending, unmatched, alive) = (pending.clone(), unmatched.clone(), alive.clone());
            async move {
                let mut lines = BufReader::new(rd).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    dispatch(&line, &pending, &unmatched, events.as_ref());
                }
                alive.store(false, Ordering::SeqCst);
                pending.lock().unwrap().clear();
                if events.is_some() {
                    tokio::spawn(reconnect(link));
                }
            }
        });
        Conn { tx, pending, unmatched, alive, io: [reader.abort_handle(), writer.abort_handle()] }
    }
}

async fn reconnect(link: Weak<Link>) {
    // One at a time: a second would double the tries. One that finds another running leaves the drop to it, so that one
    // lets go only of a live connection, looking again once it has: a drop it missed meanwhile is still its own.
    loop {
        match link.upgrade() {
            Some(l) if !l.reconnecting.swap(true, Ordering::SeqCst) => {}
            _ => return,
        }
        // Backs off: every agent session runs one of these, and they must not storm a daemon that can't start.
        let mut wait = Duration::from_secs(1);
        let connected = loop {
            tokio::time::sleep(wait).await;
            let Some(link) = link.upgrade() else { return };
            match link.connect().await {
                Ok(c) => break c,
                Err(e) => eprintln!("reason-network: reconnecting to daemon: {e:#}"),
            }
            wait = (wait * 2).min(Duration::from_secs(30));
        };
        let Some(l) = link.upgrade() else { return };
        #[cfg(all(test, unix))]
        {
            let held = l.handover.lock().unwrap().take();
            if let Some(h) = held {
                h.0.notify_one();
                h.1.notified().await;
            }
        }
        l.reconnecting.store(false, Ordering::SeqCst);
        if connected.alive.load(Ordering::SeqCst) {
            return;
        }
    }
}

/// The daemon that holds the lock, if it is alive (it may still be starting).
pub fn running_daemon() -> Option<u32> {
    holder(&paths::lock())
}

/// Who holds the lock at `path`. Asked of the lock, not the pid: a daemon that exited holds none, even when a
/// parent that never reaps (a container's `sleep` as PID 1) leaves it a zombie whose pid still "exists".
pub(crate) fn holder(path: &std::path::Path) -> Option<u32> {
    if !crate::util::locked(path) {
        return None;
    }
    std::fs::read_to_string(path).ok()?.trim().parse().ok()
}

/// Why connecting failed, when starting a daemon wouldn't help: this process may not connect to the socket at all.
/// An agent's sandbox (Codex's, by default) does that to commands it runs, though the daemon is running.
fn not_permitted(e: &std::io::Error) -> Option<String> {
    (e.kind() == std::io::ErrorKind::PermissionDenied).then(|| {
        format!(
            "can't reach the network daemon: connecting to {} isn't permitted here ({e}). An agent's sandbox may be \
             blocking it: run this command outside the sandbox (with escalated permissions)",
            paths::socket().display()
        )
    })
}

/// Whether this machine's daemon is the background service's: then only it starts, and takes over from a daemon that
/// isn't this engine.
fn service_in_charge() -> bool {
    !crate::config::Config::read().headless
        && crate::setup::service_installed()
        && crate::paths::env_var_os("NO_SERVICE").is_none()
}

async fn connect_or_start(start: bool) -> Result<ipc::Stream> {
    // Running, but not this engine or an older version of it (started by a session opened before the switch, as no
    // daemon answered it): with no service to take over from it, this engine's daemon is started to.
    let mut replacing = None;
    match ipc::connect().await {
        Ok(s) if !start || service_in_charge() => return Ok(s),
        Ok(s) => {
            let h = crate::takeover::holder(Duration::from_millis(500)).await;
            if !h.replaceable() {
                return Ok(s);
            }
            replacing = h.pid();
        }
        Err(e) => {
            if let Some(why) = not_permitted(&e) {
                bail!(why);
            }
        }
    }
    if !start {
        bail!(NOT_RUNNING);
    }
    // One is running (it may be starting or restarting): wait for it rather than start another.
    let mut child = None;
    if replacing.is_some() {
        child = Some(start_daemon(false)?);
    } else if running_daemon().is_none() {
        // With the background service installed, the service starts it, so there is only ever its daemon.
        let by_service = service_in_charge() && crate::setup::start_service();
        if !by_service {
            child = Some(start_daemon(false)?);
        }
    }
    let failed = || match running_daemon() {
        Some(pid) => anyhow!(
            "the network daemon (pid {pid}) is running but doesn't answer on {}; see {}",
            paths::socket().display(),
            paths::log().display()
        ),
        None => anyhow!("could not start the network daemon; see {}", paths::log().display()),
    };
    let mut connected = None;
    // Taking over waits for the other to exit, and stops it if it doesn't (`takeover::stop`).
    let tries = if replacing.is_some() { 300 } else { 100 };
    for _ in 0..tries {
        tokio::time::sleep(Duration::from_millis(50)).await;
        // It exited: either another daemon got there first (keep waiting for it), or it can't start (give up now), or
        // it couldn't take over (the one running answers).
        if let Some(c) = child.as_mut()
            && c.try_wait().ok().flatten().is_some()
        {
            child = None;
            if running_daemon().is_none() {
                return Err(failed());
            }
            replacing = None;
        }
        if replacing.is_some() && running_daemon() == replacing {
            continue;
        }
        if let Ok(s) = ipc::connect().await {
            connected = Some(s);
            break;
        }
    }
    // Reaped when it exits, so a long-lived client (`reason-network mcp`) never collects zombies.
    if let Some(mut c) = child {
        std::thread::spawn(move || c.wait());
    }
    connected.ok_or_else(failed)
}

/// Starts `reason-network daemon` (`--service` with `service`) detached from this process group, logging to
/// `~/.peerly/daemon.log`.
pub fn start_daemon(service: bool) -> Result<std::process::Child> {
    paths::ensure_home()?;
    let log = std::fs::OpenOptions::new().create(true).append(true).open(paths::log())?;
    let mut cmd = Command::new(crate::util::current_exe()?);
    cmd.arg("daemon").args(service.then_some("--service")).stdin(Stdio::null()).stdout(log.try_clone()?).stderr(log);
    #[cfg(unix)]
    let child = std::os::unix::process::CommandExt::process_group(&mut cmd, 0).spawn()?;
    #[cfg(windows)]
    let child = detach(&mut cmd)?;
    Ok(child)
}

/// On Windows: no window, out of reach of this console's Ctrl-C, and without our own standard handles, which
/// Windows would hand it otherwise (an agent reading a hook's output to the end would wait for the daemon too).
/// Nor any other handle we inherited: Windows PowerShell capturing our output hands us its own standard handles
/// as well. Also out of the starter's job when the job allows it: an SSH session's job ends everything at logout.
#[cfg(windows)]
fn detach(cmd: &mut Command) -> std::io::Result<std::process::Child> {
    use std::os::windows::{io::AsRawHandle, process::CommandExt};
    use windows_sys::Win32::{Foundation::*, System::Threading::*};
    let ours = [std::io::stdin().as_raw_handle(), std::io::stdout().as_raw_handle(), std::io::stderr().as_raw_handle()];
    // Handles are multiples of 4; what we inherited sits where it sat in our parent. (`cmd`'s own are made
    // inheritable again when it spawns.)
    for h in ours.into_iter().chain((4..1usize << 16).step_by(4).map(|h| h as HANDLE)) {
        // SAFETY: only clears inherit flags; a value that isn't an open handle just fails.
        unsafe { SetHandleInformation(h, HANDLE_FLAG_INHERIT, 0) };
    }
    let flags = CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP;
    cmd.creation_flags(flags | CREATE_BREAKAWAY_FROM_JOB).spawn().or_else(|_| cmd.creation_flags(flags).spawn())
}

/// Remembers a registration, to make again after a reconnect. An agent with an MCP server per session is in one
/// conversation at a time: a new one (Claude Code's `/clear`) replaces the one before, which must not come back.
fn remember(regs: &mut HashMap<String, SessionReg>, reg: SessionReg) {
    if !crate::hosts::agent::multiplexed(&reg.agent) {
        regs.retain(|_, r| r.agent != reg.agent);
    }
    regs.insert(reg.key.clone(), reg);
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    use super::*;

    /// A call that waits on purpose outlasts the daemon's wait: for a message or the person's answer (`MAX_WAIT`), or
    /// for them to approve a project added from an agent's shell (`CONFIRM_SECS`), which its CLI giving up first would
    /// call off with it.
    #[test]
    fn a_call_waiting_for_the_person_is_given_longer_than_they_have() {
        use super::{Duration, Request, patience};
        use crate::proto::{CONFIRM_SECS, MAX_WAIT};
        let add = |confirm| Request::AddProject {
            path: "/p".into(),
            name: None,
            description: None,
            confirm,
            agent: Some("claude".into()),
        };
        assert!(patience(&add(true)) > Duration::from_secs(CONFIRM_SECS));
        assert_eq!(patience(&add(false)), Duration::from_secs(120));
        let key = || "claude-code:c1".to_string();
        let ask = Request::Ask { key: key(), question: "Deploy?".into(), about: None };
        let inbox = Request::Inbox { key: key(), wait_secs: 600, peek: true, limit: None };
        for waits in [ask, inbox] {
            assert!(patience(&waits) > Duration::from_secs(MAX_WAIT), "{waits:?}");
        }
    }

    /// A request an older daemon can't read (it fails it under no id): the call waiting for it fails, at once when it
    /// is the only one, else when its time is up, saying what the daemon said; a reply to a call's own id comes through.
    /// Adapted from upstream (reason-machines/reason-network d9e86b0, #109).
    #[tokio::test]
    async fn a_request_an_older_daemon_cant_read_fails_instead_of_waiting_for_good() {
        use std::sync::{Arc, atomic::AtomicBool};
        let link = super::Link::existing();
        let (tx, mut sent) = tokio::sync::mpsc::unbounded_channel();
        let idle = || tokio::spawn(async {}).abort_handle();
        let conn = super::Conn {
            tx,
            pending: super::Pending::default(),
            unmatched: super::Unmatched::default(),
            alive: Arc::new(AtomicBool::new(true)),
            io: [idle(), idle()],
        };
        let old = r#"{"id":0,"ok":false,"error":"bad request: unknown variant `sent`"}"#;
        let ask = |patience: u64| {
            let (link, conn) = (link.clone(), conn.clone());
            let req = super::Request::Sent { from: "cli:terminal".into(), message_id: None };
            tokio::spawn(async move { link.raw_within(&conn, &req, std::time::Duration::from_millis(patience)).await })
        };
        // The only call waiting: it is that one's, and it fails now.
        let call = ask(60_000);
        assert!(sent.recv().await.unwrap().contains(r#""op":"sent""#));
        super::dispatch(old, &conn.pending, &conn.unmatched, None);
        let e = call.await.unwrap().unwrap_err().to_string();
        assert!(
            e.starts_with("the network daemon can't read this request") && e.contains("unknown variant `sent`"),
            "{e}"
        );
        assert!(conn.pending.lock().unwrap().is_empty());
        // Two waiting: whose it is can't be told, so each waits its time; the one that gets no answer says what it was.
        let (first, second) = (ask(300), ask(300));
        sent.recv().await.unwrap();
        sent.recv().await.unwrap();
        super::dispatch(old, &conn.pending, &conn.unmatched, None);
        let (first, second) =
            (first.await.unwrap().unwrap_err().to_string(), second.await.unwrap().unwrap_err().to_string());
        assert!(first.starts_with("no answer from the network daemon in 0s"), "{first}");
        assert!([&first, &second].iter().any(|e| e.contains("unknown variant `sent`")), "{first} / {second}");
        assert!(conn.pending.lock().unwrap().is_empty());
        // A call whose time was up gets its answer late, while another is the only one waiting: that is no answer to the
        // other, which still gets its own.
        let timed_out = ask(50);
        let late = sent.recv().await.unwrap();
        let late = serde_json::from_str::<serde_json::Value>(&late).unwrap()["id"].as_u64().unwrap();
        let error = timed_out.await.unwrap().unwrap_err().to_string();
        assert!(error.contains("busy or unresponsive") && error.contains("daemon log"), "{error}");
        assert!(!error.contains("older version"), "{error}");
        let waiting = {
            let (link, conn) = (link.clone(), conn.clone());
            tokio::spawn(async move {
                link.raw_within(&conn, &super::Request::Team, std::time::Duration::from_secs(5)).await
            })
        };
        let own = sent.recv().await.unwrap();
        let own = serde_json::from_str::<serde_json::Value>(&own).unwrap()["id"].as_u64().unwrap();
        let failed = super::Reply::err(late, anyhow::anyhow!("database locked"));
        super::dispatch(&serde_json::to_string(&failed).unwrap(), &conn.pending, &conn.unmatched, None);
        assert_eq!(conn.pending.lock().unwrap().len(), 1, "still waiting for its own");
        super::dispatch(
            &serde_json::to_string(&super::Reply::ok(own, serde_json::json!("mine"))).unwrap(),
            &conn.pending,
            &conn.unmatched,
            None,
        );
        assert_eq!(waiting.await.unwrap().unwrap(), serde_json::json!("mine"));
        // A reply to its own id still comes through.
        let call = {
            let (link, conn) = (link.clone(), conn.clone());
            tokio::spawn(async move {
                link.raw_within(&conn, &super::Request::Team, std::time::Duration::from_secs(5)).await
            })
        };
        let line = sent.recv().await.unwrap();
        let id = serde_json::from_str::<serde_json::Value>(&line).unwrap()["id"].as_u64().unwrap();
        super::dispatch(
            &serde_json::to_string(&super::Reply::ok(id, serde_json::json!(7))).unwrap(),
            &conn.pending,
            &conn.unmatched,
            None,
        );
        assert_eq!(call.await.unwrap().unwrap(), serde_json::json!(7));
        // An MCP tool's overall deadline can cancel raw before its own timeout: no abandoned request is kept.
        let cancelled = ask(60_000);
        sent.recv().await.unwrap();
        assert_eq!(conn.pending.lock().unwrap().len(), 1);
        cancelled.abort();
        assert!(cancelled.await.unwrap_err().is_cancelled());
        assert!(conn.pending.lock().unwrap().is_empty());
    }

    #[test]
    fn a_reconnect_registers_only_the_conversation_a_server_is_in_now() {
        let reg = |key: &str, agent: &str| crate::proto::SessionReg {
            key: key.into(),
            agent: agent.into(),
            cwd: "/".into(),
            agent_session_id: None,
            pid: None,
            tier: crate::proto::Tier::Pull,
            name: None,
        };
        let mut regs = std::collections::HashMap::new();
        super::remember(&mut regs, reg("claude-code:before-clear", "claude-code"));
        super::remember(&mut regs, reg("claude-code:after-clear", "claude-code"));
        // A shared server (Codex's) serves several at once.
        super::remember(&mut regs, reg("codex:1", "codex"));
        super::remember(&mut regs, reg("codex:2", "codex"));
        let mut keys: Vec<&String> = regs.keys().collect();
        keys.sort();
        assert_eq!(keys, ["claude-code:after-clear", "codex:1", "codex:2"]);
    }

    /// A daemon stand-in on a socket of its own: it answers a register with `refuse` (an error) when set, else as
    /// registered, everything else with nothing; counts the connections made, and those still open.
    #[cfg(unix)]
    struct Fake {
        path: std::path::PathBuf,
        refuse: Arc<Mutex<Option<String>>>,
        made: Arc<AtomicU64>,
        open: Arc<AtomicU64>,
        /// Ends every connection open now, as a daemon restarting does.
        restart: tokio::sync::watch::Sender<u64>,
    }

    #[cfg(unix)]
    impl Fake {
        fn start() -> Fake {
            let path = std::env::temp_dir().join(format!("rn-fake-{}.sock", ulid::Ulid::generate()));
            let listener = tokio::net::UnixListener::bind(&path).unwrap();
            let (refuse, made, open) = (Arc::new(Mutex::new(None::<String>)), Arc::default(), Arc::default());
            let (restart, _) = tokio::sync::watch::channel(0);
            let fake = Fake { path, refuse, made, open, restart };
            let (refuse, made, open, restart) =
                (fake.refuse.clone(), fake.made.clone(), fake.open.clone(), fake.restart.clone());
            tokio::spawn(async move {
                loop {
                    let (stream, _) = listener.accept().await.unwrap();
                    made.fetch_add(1, Ordering::SeqCst);
                    open.fetch_add(1, Ordering::SeqCst);
                    let (refuse, open, mut restarted) = (refuse.clone(), open.clone(), restart.subscribe());
                    tokio::spawn(async move {
                        let (rd, mut wr) = tokio::io::split(stream);
                        let mut lines = BufReader::new(rd).lines();
                        loop {
                            tokio::select! {
                                _ = restarted.changed() => break,
                                line = lines.next_line() => {
                                    let Ok(Some(line)) = line else { break };
                                    let v: Value = serde_json::from_str(&line).unwrap();
                                    let id = v["id"].as_u64().unwrap();
                                    let refused = refuse.lock().unwrap().clone();
                                    let reply = match (v["op"].as_str(), refused) {
                                        (Some("register"), Some(e)) => serde_json::json!({ "id": id, "ok": false, "error": e }),
                                        (Some("register"), None) => serde_json::json!({ "id": id, "ok": true,
                                            "result": { "name": "api-codex", "address": "alex/api-codex", "unread": 0 } }),
                                        _ => serde_json::json!({ "id": id, "ok": true }),
                                    };
                                    if wr.write_all(format!("{reply}\n").as_bytes()).await.is_err() {
                                        break;
                                    }
                                }
                            }
                        }
                        open.fetch_sub(1, Ordering::SeqCst);
                    });
                }
            });
            fake
        }

        fn link(&self) -> Arc<Link> {
            let (tx, rx) = mpsc::unbounded_channel();
            std::mem::forget(rx);
            let mut link = Arc::into_inner(Link::with(Some(tx), false)).unwrap();
            link.socket = Some(self.path.clone());
            Arc::new(link)
        }

        /// Ends every connection open now; from then on it refuses a register with `refuse`, if given.
        fn restart(&self, refuse: Option<&str>) {
            if let Some(e) = refuse {
                *self.refuse.lock().unwrap() = Some(e.to_string());
            }
            self.restart.send_modify(|n| *n += 1);
        }

        fn counts(&self) -> (u64, u64) {
            (self.made.load(Ordering::SeqCst), self.open.load(Ordering::SeqCst))
        }
    }

    #[cfg(unix)]
    impl Drop for Fake {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.path);
        }
    }

    #[cfg(unix)]
    fn codex(key: &str) -> SessionReg {
        SessionReg { agent: "codex".into(), ..SessionReg::at(key, "/work/api") }
    }

    /// What ran a daemon on the machine it was switched on out of file descriptors: a session the daemon refused on
    /// reconnecting left that connection open, and one more every try; and when the daemon restarted, each of those
    /// started reconnecting on its own.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_session_refused_on_reconnecting_leaves_no_connection_open_and_one_reconnecting() {
        let fake = Fake::start();
        let link = fake.link();
        link.register(codex("codex:1")).await.unwrap();
        assert_eq!(fake.counts(), (1, 1));
        // The daemon restarts and refuses the session: tried again after 1 s and 2 more, each connection closed.
        fake.restart(Some("the daemon is having trouble"));
        tokio::time::sleep(Duration::from_millis(3500)).await;
        assert_eq!(fake.counts(), (3, 0), "two tries, by one reconnecting, none left open");
        // Another restart has nothing to end, so nothing starts reconnecting again: the next try is the same one's, 4 s
        // after its last.
        fake.restart(Some("the daemon is having trouble"));
        tokio::time::sleep(Duration::from_millis(1500)).await;
        assert_eq!(fake.counts(), (3, 0));
    }

    /// Told its folder is off (in the words of either version), a reconnecting client leaves that session off and keeps
    /// the connection: no more tries.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_session_whose_folder_is_off_stays_off_and_the_connection_stays() {
        for refusal in [crate::config::OFF_HERE.to_string(), crate::config::not_registered()] {
            let fake = Fake::start();
            let link = fake.link();
            link.register(codex("codex:1")).await.unwrap();
            fake.restart(Some(&refusal));
            tokio::time::sleep(Duration::from_millis(3500)).await;
            assert_eq!(fake.counts(), (2, 1), "{refusal}");
            assert!(link.registered_tier("codex:1").is_none());
        }
    }

    /// The connection reconnecting made drops between connecting and letting go of reconnecting: the drop's own
    /// reconnecting finds that one still running and leaves the drop to it, so it mustn't miss it.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_connection_dropped_as_reconnecting_ends_is_reconnected() {
        let fake = Fake::start();
        let link = fake.link();
        let hold = Arc::new((tokio::sync::Notify::new(), tokio::sync::Notify::new()));
        *link.handover.lock().unwrap() = Some(hold.clone());
        link.register(codex("codex:1")).await.unwrap();
        // The daemon restarts: reconnecting connects after 1 s, registers the session again, and is held there.
        fake.restart(None);
        hold.0.notified().await;
        assert_eq!(fake.counts(), (2, 1));
        // Right then that connection drops too, and its reader starts reconnecting, which finds the first still at it.
        fake.restart(None);
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while link.conn.lock().await.as_ref().is_some_and(|c| c.alive.load(Ordering::SeqCst)) {
            assert!(std::time::Instant::now() < deadline, "the connection never dropped");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(fake.counts(), (2, 0));
        // Let go, the first finds the connection it made gone, and carries on.
        hold.1.notify_one();
        tokio::time::sleep(Duration::from_millis(2500)).await;
        assert_eq!(fake.counts(), (3, 1), "reconnected after the drop");
        assert!(link.registered_tier("codex:1").is_some());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn cancelling_a_re_registration_closes_its_uninstalled_connection() {
        let path = std::env::temp_dir().join(format!("rn-cancel-{}.sock", ulid::Ulid::generate()));
        let listener = tokio::net::UnixListener::bind(&path).unwrap();
        let mut link = Arc::into_inner(Link::existing()).unwrap();
        link.socket = Some(path.clone());
        link.regs.lock().unwrap().insert("codex:1".into(), codex("codex:1"));
        let link = Arc::new(link);
        let call = {
            let link = link.clone();
            tokio::spawn(async move { link.call::<Value>(Request::Team).await })
        };
        let (stream, _) = listener.accept().await.unwrap();
        let mut reader = BufReader::new(stream);
        let mut line = String::new();
        reader.read_line(&mut line).await.unwrap();
        assert!(line.contains("register"), "{line}");
        call.abort();
        assert!(call.await.unwrap_err().is_cancelled());
        line.clear();
        let read = tokio::time::timeout(Duration::from_secs(1), reader.read_line(&mut line)).await.unwrap().unwrap();
        assert_eq!(read, 0, "the cancelled connection is closed, not kept open by its IO tasks");
        assert!(link.conn.lock().await.is_none());
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn a_daemon_runs_only_while_it_holds_the_lock() {
        let dir = std::env::temp_dir().join(format!("reason-network-lock-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("daemon.lock");
        // A pid left behind by a daemon that exited (or a zombie): the lock is free.
        std::fs::write(&path, std::process::id().to_string()).unwrap();
        assert_eq!(super::holder(&path), None);
        let held = crate::util::lock(&path, false).unwrap().expect("free lock");
        assert_eq!(super::holder(&path), Some(std::process::id()));
        drop(held);
        assert_eq!(super::holder(&path), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn a_socket_this_process_may_not_connect_to_is_said_to_be_blocked_not_missing() {
        // What Codex's sandbox gives a command connecting to the daemon's socket, and a socket of someone else's.
        for errno in [libc::EPERM, libc::EACCES] {
            let why = super::not_permitted(&std::io::Error::from_raw_os_error(errno)).expect("blocked");
            assert!(why.starts_with("can't reach the network daemon: connecting to "), "{why}");
            assert!(why.ends_with("run this command outside the sandbox (with escalated permissions)"), "{why}");
        }
        // No daemon there, or none listening: starting one is the answer.
        for errno in [libc::ENOENT, libc::ECONNREFUSED] {
            assert_eq!(super::not_permitted(&std::io::Error::from_raw_os_error(errno)), None);
        }
    }
}
