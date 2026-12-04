//! Which daemon holds this state folder (its lock, `daemon.lock`), and taking it over from one that isn't this engine
//! or is an older version of it. Sessions opened before a machine switched to this engine still run the official
//! engine's `reason-network mcp` (0.12.x), which starts its own daemon whenever none answers it: when this one restarts
//! (an update, a crash, by hand), that one can get the lock first, and the machine would run it from then on (no
//! projects, no routing, no inbox), this engine's service waiting for the lock for good. A daemon of this engine finding
//! such a one there asks it to exit (`shutdown`, which every version takes), stops it if it stays, and takes its place.
//! One of this engine at the same version or a newer one keeps the lock, and so does an older one that installed this
//! version over its binary and restarts on it once nothing is under way there (`daemon::update`).

use crate::{
    client, ipc, paths,
    proto::{EngineInfo, Reply},
    util,
};
use std::{fmt, path::PathBuf, time::Duration};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

/// Who this engine says it is when asked `version`. An official engine says otherwise, or doesn't know the request.
pub const ENGINE: &str = "maxgent-ai/reason";

const VERSION: &str = r#"{"id":1,"op":"version"}"#;
const SHUTDOWN: &str = r#"{"id":2,"op":"shutdown"}"#;

/// How long a daemon asked to exit gets before it is stopped, and then before it is killed.
const EXIT_WAIT: Duration = Duration::from_secs(5);
const TERM_WAIT: Duration = Duration::from_secs(3);

/// What this daemon answers to `version`, restarting on `onto` once it can (`daemon::update`). Its version as updates
/// compare it (`update::version`, the build's own but in tests).
pub fn this_engine(onto: Option<String>) -> EngineInfo {
    EngineInfo {
        engine: ENGINE.into(),
        version: crate::daemon::update::version(),
        pid: std::process::id(),
        restarting_onto: onto,
    }
}

/// The daemon holding the lock, as it answers.
#[derive(Debug, Clone, PartialEq)]
pub enum Holder {
    /// None does.
    Free,
    /// This engine, at `version`; restarting on `onto` once nothing is under way there (an update it installed).
    Ours { pid: u32, version: String, onto: Option<String> },
    /// Another engine (`engine`), or one too old to say which it is (`None`: an official 0.12.x, or this engine before
    /// 1.0.5, which don't know `version`).
    Other { pid: u32, engine: Option<String>, version: Option<String> },
    /// It holds the lock and doesn't answer (it may be starting).
    Silent { pid: u32 },
}

impl Holder {
    /// What answered `version` (`None`: no answer, in time), for the daemon holding the lock as `pid`.
    pub fn of(pid: u32, reply: Option<Reply>) -> Holder {
        let Some(reply) = reply else { return Holder::Silent { pid } };
        if !reply.ok {
            // A request it doesn't know: older than the request. Any other failure says nothing of what it is.
            return match reply.error {
                Some(e) if e.contains("unknown variant") => Holder::Other { pid, engine: None, version: None },
                _ => Holder::Silent { pid },
            };
        }
        match reply.result.and_then(|v| serde_json::from_value::<EngineInfo>(v).ok()) {
            Some(e) if e.engine == ENGINE => Holder::Ours { pid, version: e.version, onto: e.restarting_onto },
            Some(e) => Holder::Other { pid, engine: Some(e.engine), version: Some(e.version) },
            None => Holder::Other { pid, engine: None, version: None },
        }
    }

    pub fn pid(&self) -> Option<u32> {
        match self {
            Holder::Free => None,
            Holder::Ours { pid, .. } | Holder::Other { pid, .. } | Holder::Silent { pid } => Some(*pid),
        }
    }

    /// Whether this daemon takes the lock from it: it isn't this engine, or is an older version of it that isn't about
    /// to restart on this version or a newer one. One that installed this version (an update) restarts on it by
    /// itself once nothing is under way there: taking its place would cut that short.
    pub fn replaceable(&self) -> bool {
        use crate::daemon::update::newer;
        let mine = crate::daemon::update::version();
        match self {
            Holder::Other { .. } => true,
            Holder::Ours { version, onto, .. } => {
                newer(&mine, version) && onto.as_deref().is_none_or(|v| newer(&mine, v))
            }
            Holder::Free | Holder::Silent { .. } => false,
        }
    }
}

impl fmt::Display for Holder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let at = |pid: u32| {
            util::process_exe(pid).map(|e| format!(", {}", util::tilde(&e.display().to_string()))).unwrap_or_default()
        };
        match self {
            Holder::Free => write!(f, "no daemon holds the lock"),
            Holder::Ours { pid, version, .. } => {
                write!(f, "the daemon running (pid {pid}{}) is this engine, {version}", at(*pid))
            }
            Holder::Other { pid, engine: Some(e), version } => write!(
                f,
                "the daemon running (pid {pid}{}) is another engine ({e} {})",
                at(*pid),
                version.as_deref().unwrap_or("")
            ),
            Holder::Other { pid, engine: None, .. } => write!(
                f,
                "the daemon running (pid {pid}{}) is not this engine: it doesn't say which it is (an official one, or \
                 this one before 1.0.5)",
                at(*pid)
            ),
            Holder::Silent { pid } => write!(f, "the daemon running (pid {pid}{}) doesn't answer", at(*pid)),
        }
    }
}

/// Where a daemon holds the lock and serves (this state folder's, but for tests).
pub struct Place {
    pub lock: PathBuf,
    pub socket: PathBuf,
}

impl Place {
    fn here() -> Place {
        Place { lock: paths::lock(), socket: paths::socket() }
    }

    fn holder(&self) -> Option<u32> {
        client::holder(&self.lock)
    }
}

/// A connection to the daemon serving the socket, with the process at its other end, where the platform tells.
struct Conn {
    io: BufReader<ipc::Stream>,
    pid: Option<u32>,
}

impl Conn {
    #[cfg(unix)]
    async fn open(place: &Place) -> Option<Conn> {
        let s = ipc::Stream::connect(&place.socket).await.ok()?;
        let pid = s.peer_cred().ok().and_then(|c| c.pid()).map(|p| p as u32);
        Some(Conn { io: BufReader::new(s), pid })
    }

    /// The pipe named `place.socket` (whose server `find` checks is the lock's holder: anyone can make a pipe by a name).
    #[cfg(windows)]
    async fn open(place: &Place) -> Option<Conn> {
        use std::os::windows::io::AsRawHandle;
        use tokio::net::windows::named_pipe::ClientOptions;
        let mut tries = 0;
        let s = loop {
            match ClientOptions::new().open(&place.socket) {
                // Every instance is taken for a moment while the daemon opens the next one.
                Err(e)
                    if e.raw_os_error() == Some(windows_sys::Win32::Foundation::ERROR_PIPE_BUSY as i32)
                        && tries < 20 =>
                {
                    tries += 1
                }
                r => break r.ok()?,
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        };
        let mut server = 0;
        // SAFETY: asks about the pipe handle we hold.
        let known =
            unsafe { windows_sys::Win32::System::Pipes::GetNamedPipeServerProcessId(s.as_raw_handle(), &mut server) };
        Some(Conn { io: BufReader::new(s), pid: (known != 0).then_some(server) })
    }

    /// Sends one request, and returns the answer to it.
    async fn ask(&mut self, request: &str) -> Option<Reply> {
        self.io.get_mut().write_all(format!("{request}\n").as_bytes()).await.ok()?;
        let mut line = String::new();
        if self.io.read_line(&mut line).await.ok()? == 0 {
            return None;
        }
        serde_json::from_str::<Reply>(&line).ok()
    }
}

/// The daemon holding the lock, as it answered, and the connection it answered on: `stop` asks it to exit on that one,
/// so only it does, never another that took its place since.
pub struct Found {
    pub holder: Holder,
    conn: Option<Conn>,
}

/// The daemon holding the lock, asked what it is (waiting `wait` at most for its answer).
pub async fn holder(wait: Duration) -> Holder {
    find(&Place::here(), wait).await.holder
}

/// The daemon holding the lock at `place`, asked what it is on a connection kept for `stop`. A connection answered by
/// another process than the lock's holder (one taking its place, between the two) says nothing of it: `Silent`.
pub async fn find(place: &Place, wait: Duration) -> Found {
    let Some(pid) = place.holder() else { return Found { holder: Holder::Free, conn: None } };
    let asked = async {
        let mut conn = Conn::open(place).await?;
        if conn.pid.is_some_and(|p| p != pid) {
            return None;
        }
        let reply = conn.ask(VERSION).await;
        Some((reply, conn))
    };
    match tokio::time::timeout(wait, asked).await {
        Ok(Some((reply, conn))) => Found { holder: Holder::of(pid, reply), conn: Some(conn) },
        _ => Found { holder: Holder::Silent { pid }, conn: None },
    }
}

/// Has the daemon `found` let go of the lock here: asks it to exit, on the connection it answered on, and stops it if
/// it doesn't, unless it is this very program (never this engine's own daemon, whatever it answered). True once it
/// holds the lock no more: whoever holds it then is asked again.
pub async fn stop(found: Found, log: impl Fn(&str)) -> bool {
    stop_at(&Place::here(), found, log).await
}

async fn stop_at(place: &Place, found: Found, log: impl Fn(&str)) -> bool {
    let h = &found.holder;
    let Some(pid) = h.pid() else { return true };
    // Gone already (another took its place): nothing is sent, to it or to the one there now.
    if place.holder() != Some(pid) {
        return true;
    }
    let Some(mut conn) = found.conn else { return false };
    let _ = tokio::time::timeout(Duration::from_secs(2), conn.ask(SHUTDOWN)).await;
    drop(conn);
    if gone(place, pid, EXIT_WAIT).await {
        return true;
    }
    if !may_force(pid) {
        log(&format!(
            "{h}: it didn't exit, and it runs this very program (or its program can't be told): left as it is"
        ));
        return false;
    }
    log(&format!("{h}: it didn't exit when asked; stopping it"));
    for kill in [false, true] {
        // Still the one that answered: a signal never goes to a process that took its place.
        if place.holder() != Some(pid) {
            return true;
        }
        terminate(pid, kill);
        if gone(place, pid, TERM_WAIT).await {
            return true;
        }
    }
    false
}

/// Waits up to `wait` for `pid` to hold the lock at `place` no more.
async fn gone(place: &Place, pid: u32, wait: Duration) -> bool {
    let until = std::time::Instant::now() + wait;
    loop {
        if place.holder() != Some(pid) {
            return true;
        }
        if std::time::Instant::now() >= until {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

#[cfg(unix)]
fn terminate(pid: u32, kill: bool) {
    let sig = if kill { libc::SIGKILL } else { libc::SIGTERM };
    // SAFETY: a signal to one process, the lock's holder.
    unsafe { libc::kill(pid as libc::pid_t, sig) };
}

#[cfg(windows)]
fn terminate(pid: u32, _kill: bool) {
    let _ = std::process::Command::new("taskkill")
        .args(["/F", "/PID", &pid.to_string()])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
}

/// Whether the process `pid` may be stopped by force: the program it runs is known, and isn't this one (never this
/// engine's own daemon, whatever it answered; on Linux, a program replaced since it started is `<path> (deleted)`).
fn may_force(pid: u32) -> bool {
    let theirs = util::process_exe(pid)
        .map(|p| p.to_str().and_then(|s| s.strip_suffix(" (deleted)")).map(std::path::PathBuf::from).unwrap_or(p));
    match (theirs, util::current_exe()) {
        (Some(theirs), Ok(mine)) => !same_file(&theirs, &mine),
        _ => false,
    }
}

fn same_file(a: &std::path::Path, b: &std::path::Path) -> bool {
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(a), Ok(b)) => a == b,
        _ => a == b,
    }
}

/// What the program at `exe` says it is (`--version`), if it says within a few seconds: for people, of an engine that
/// doesn't answer `version`.
pub fn version_of(exe: &std::path::Path) -> Option<String> {
    let mut child = std::process::Command::new(exe)
        .arg("--version")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .ok()?;
    let until = std::time::Instant::now() + Duration::from_secs(3);
    while child.try_wait().ok()?.is_none() {
        if std::time::Instant::now() >= until {
            let _ = child.kill();
            let _ = child.wait();
            return None;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let mut out = String::new();
    std::io::Read::read_to_string(&mut child.stdout.take()?, &mut out).ok()?;
    Some(util::one_line(out.trim(), 80)).filter(|v| !v.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reply(ok: bool, result: Option<serde_json::Value>, error: Option<&str>) -> Option<Reply> {
        Some(Reply { id: 1, ok, result, error: error.map(String::from), code: None })
    }

    /// What a daemon answers to `version` says what it is, and whether this one takes its place.
    #[test]
    fn a_daemon_that_isnt_this_engine_or_is_an_older_one_is_taken_over_and_no_other() {
        let mine = env!("CARGO_PKG_VERSION");
        let engine = |engine: &str, version: &str| {
            reply(true, Some(serde_json::json!({ "engine": engine, "version": version, "pid": 7 })), None)
        };
        // An official 0.12.x, or this engine before 1.0.5: the request is one it doesn't know.
        let old = || reply(false, None, Some("bad request: unknown variant `version`, expected one of `register`, …"));
        assert_eq!(Holder::of(7, old()), Holder::Other { pid: 7, engine: None, version: None });
        assert!(Holder::of(7, old()).replaceable());
        let other = Holder::of(7, engine("reason-machines/reason-network", "2.0.0"));
        assert!(other.replaceable(), "another engine, newer or not: {other:?}");
        assert!(Holder::of(7, engine(ENGINE, "1.0.0")).replaceable(), "an older version of this one");
        assert!(Holder::of(7, engine(ENGINE, "1.0.0-rc.1")).replaceable(), "a release candidate of an older one");
        // This engine at this version or a newer one, one that doesn't answer, or fails otherwise: it keeps the lock.
        for keeps in [
            engine(ENGINE, mine),
            engine(ENGINE, "99.0.0"),
            engine(ENGINE, "99.0.0-rc.1"),
            None,
            reply(false, None, Some("database locked")),
        ] {
            let h = Holder::of(7, keeps);
            assert!(!h.replaceable(), "{h:?}");
        }
        assert!(!Holder::Free.replaceable());
        assert_eq!(this_engine(None).engine, ENGINE);
        assert_eq!(this_engine(None).version, mine);
    }

    /// An older daemon that installed this version and waits for what is under way there to restart on it keeps the
    /// lock: taking its place would cut that short. One restarting on an older version than this is taken over.
    #[test]
    fn a_daemon_about_to_restart_on_this_version_keeps_the_lock() {
        let mine = env!("CARGO_PKG_VERSION");
        let answer = |onto: Option<&str>| {
            let mut e = serde_json::json!({ "engine": ENGINE, "version": "0.9.0", "pid": 7 });
            if let Some(onto) = onto {
                e["restarting_onto"] = onto.into();
            }
            reply(true, Some(e), None)
        };
        for keeps in [mine, "99.0.0"] {
            let h = Holder::of(7, answer(Some(keeps)));
            assert_eq!(h, Holder::Ours { pid: 7, version: "0.9.0".into(), onto: Some(keeps.into()) });
            assert!(!h.replaceable(), "{h:?}");
        }
        assert!(Holder::of(7, answer(Some("0.9.1"))).replaceable());
        assert!(Holder::of(7, answer(None)).replaceable());
        // Said only when there is one.
        let said = serde_json::to_value(this_engine(None)).unwrap();
        assert!(said.get("restarting_onto").is_none(), "{said}");
        assert_eq!(this_engine(Some("9.9.9".into())).restarting_onto.as_deref(), Some("9.9.9"));
    }

    /// A stand-in daemon (`testdata/stand-in-daemon.py`) holding the lock in `dir`, once it listens.
    #[cfg(unix)]
    fn stand_in(dir: &std::path::Path, mode: &str) -> std::process::Child {
        let child = std::process::Command::new("python3")
            .args(["-c", include_str!("testdata/stand-in-daemon.py"), &dir.display().to_string(), mode])
            .arg(env!("CARGO_PKG_VERSION"))
            .stdin(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let ready = dir.join(format!("{}.ready", child.id()));
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while !ready.exists() {
            assert!(std::time::Instant::now() < deadline, "the stand-in never listened");
            std::thread::sleep(Duration::from_millis(20));
        }
        child
    }

    /// Its stand-ins, stopped and its folder removed however the test ends.
    #[cfg(unix)]
    struct Scene(PathBuf, Vec<std::process::Child>);

    #[cfg(unix)]
    impl Drop for Scene {
        fn drop(&mut self) {
            for c in &mut self.1 {
                let _ = c.kill();
                let _ = c.wait();
            }
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// Two take over at once: one asks the older daemon what it is, and before it stops it, the other has it exit, and
    /// this engine's daemon takes its place. The first then sends that one nothing, and asked again, it keeps the lock.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_shutdown_goes_to_the_holder_asked_never_to_one_that_took_its_place() {
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().subsec_nanos();
        let dir = PathBuf::from("/tmp").join(format!("rn-handoff-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut scene = Scene(dir.clone(), Vec::new());
        let place = Place { lock: dir.join("daemon.lock"), socket: dir.join("network.sock") };
        let within = |secs| Duration::from_secs(secs);
        scene.1.push(stand_in(&dir, "polite"));
        let older = scene.1[0].id();
        let found = find(&place, within(5)).await;
        assert_eq!(found.holder, Holder::Other { pid: older, engine: None, version: None });
        // The other contender: the older daemon exits, this engine's takes the lock.
        let mut other = Conn::open(&place).await.unwrap();
        tokio::time::timeout(within(5), other.ask(SHUTDOWN)).await.expect("the older daemon answers");
        let deadline = std::time::Instant::now() + within(10);
        while scene.1[0].try_wait().unwrap().is_none() {
            assert!(std::time::Instant::now() < deadline, "the older daemon didn't exit");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        scene.1.push(stand_in(&dir, "ours"));
        let current = scene.1[1].id();
        assert_eq!(place.holder(), Some(current));
        // The first goes on: the one it asked is gone, and nothing reaches the one there now.
        let stopped = tokio::time::timeout(within(15), stop_at(&place, found, |l| panic!("{l}"))).await;
        assert_eq!(stopped.ok(), Some(true));
        assert!(!dir.join("got-shutdown").exists(), "this engine's daemon was asked to exit");
        assert_eq!(place.holder(), Some(current));
        assert!(scene.1[1].try_wait().unwrap().is_none());
        let again = find(&place, within(5)).await.holder;
        assert!(matches!(again, Holder::Ours { pid, .. } if pid == current) && !again.replaceable(), "{again:?}");
        // A holder asked to exit is asked on the connection that found it.
        let found = find(&place, within(5)).await;
        let asked = Found { holder: Holder::Other { pid: current, engine: None, version: None }, ..found };
        let _ = tokio::time::timeout(within(15), stop_at(&place, asked, |_| {})).await;
        assert!(dir.join("got-shutdown").exists());
    }

    /// Never by force: a process running this very program, or one whose program can't be told (gone). One running
    /// another program may be.
    #[test]
    fn only_a_process_running_another_program_may_be_stopped_by_force() {
        assert!(!may_force(std::process::id()));
        assert!(!may_force(u32::MAX >> 1));
        let (program, args): (&str, &[&str]) =
            if cfg!(windows) { ("ping", &["-n", "30", "127.0.0.1"]) } else { ("/bin/sleep", &["30"]) };
        let mut child = std::process::Command::new(program)
            .args(args)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        // Just spawned, it may still show this program's (Linux, before it runs its own).
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while !may_force(child.id()) && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        let forced = may_force(child.id());
        let _ = child.kill();
        let _ = child.wait();
        assert!(forced);
    }
}
