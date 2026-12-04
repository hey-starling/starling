//! Startup uses isolated state and needs neither a writable public relay list nor a joined team.
#![cfg(unix)]

use std::{
    fs,
    net::TcpListener,
    os::unix::{fs::PermissionsExt, net::UnixStream},
    path::PathBuf,
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

struct Fixture {
    root: PathBuf,
    children: Vec<Child>,
}

impl Fixture {
    fn new() -> Self {
        let root = PathBuf::from("/tmp").join(format!("rn-db-{}", ulid::Ulid::generate()));
        for folder in ["home", "state"] {
            fs::create_dir_all(root.join(folder)).unwrap();
        }
        fs::write(root.join("state/config.toml"), "reason = false\nlan = false\ntray = false\nauto_update = false\n")
            .unwrap();
        Self { root, children: Vec::new() }
    }

    fn command(&self, arg: &str) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_reason-network"));
        cmd.arg(arg)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", self.root.join("home"))
            .env("REASON_NETWORK_HOME", self.root.join("state"))
            .env("CLAUDE_CONFIG_DIR", self.root.join("claude"))
            .env("CODEX_HOME", self.root.join("codex"))
            .env("REASON_NETWORK_CLAUDE_BIN", self.root.join("no-cli"))
            .env("REASON_NETWORK_CODEX_BIN", self.root.join("no-cli"))
            .env("REASON_NETWORK_NO_SERVICE", "1")
            .env("REASON_NETWORK_NO_TRAY", "1")
            .env("REASON_NETWORK_NO_UPDATE", "1")
            .env("REASON_NETWORK_NO_MDNS", "1")
            .stdin(Stdio::null());
        cmd
    }

    fn spawn(&mut self, arg: &str) -> usize {
        let out = fs::File::create(self.root.join(format!("{arg}.out"))).unwrap();
        let err = fs::File::create(self.root.join(format!("{arg}.err"))).unwrap();
        let child = self.command(arg).stdout(out).stderr(err).spawn().unwrap();
        self.children.push(child);
        self.children.len() - 1
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        for child in &mut self.children {
            let _ = child.kill();
            let _ = child.wait();
        }
        let _ = fs::set_permissions(self.root.join("state/network.db"), fs::Permissions::from_mode(0o600));
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn until(what: &str, mut done: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(20);
    while !done() {
        assert!(Instant::now() < end, "timed out: {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn first_start_without_a_team_does_not_fetch_a_public_relay_list() {
    let mut fixture = Fixture::new();
    let proxy = TcpListener::bind("127.0.0.1:0").unwrap();
    proxy.set_nonblocking(true).unwrap();
    let log = fs::File::create(fixture.root.join("daemon.err")).unwrap();
    let daemon = fixture
        .command("daemon")
        .env("https_proxy", format!("http://{}", proxy.local_addr().unwrap()))
        .stdout(Stdio::null())
        .stderr(log)
        .spawn()
        .unwrap();
    fixture.children.push(daemon);
    until("fresh daemon listening", || {
        assert!(fixture.children[0].try_wait().unwrap().is_none());
        UnixStream::connect(fixture.root.join("state/network.sock")).is_ok()
    });
    // The old background loop fetched immediately, even with no team. The proxy catches its HTTPS CONNECT before
    // any public request can leave this machine. Leave the daemon alive through the first scheduling interval.
    let end = Instant::now() + Duration::from_secs(3);
    while Instant::now() < end {
        match proxy.accept() {
            Ok(_) => panic!("an unjoined daemon tried to fetch a public relay list"),
            Err(error) => assert_eq!(error.kind(), std::io::ErrorKind::WouldBlock),
        }
        assert!(fixture.children[0].try_wait().unwrap().is_none());
        std::thread::sleep(Duration::from_millis(25));
    }
}

#[test]
fn a_read_only_database_is_reported_by_startup_and_doctor_and_recovers_after_permissions_are_restored() {
    if unsafe { libc::geteuid() } == 0 {
        eprintln!("permission fixture skipped for root; read-only SQLite connections are covered by unit tests");
        return;
    }
    let mut fixture = Fixture::new();
    let path = fixture.root.join("state/network.db");
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute_batch("CREATE TABLE kept (body TEXT); INSERT INTO kept VALUES ('permanent'); PRAGMA user_version = 17;")
        .unwrap();
    drop(db);
    fs::set_permissions(&path, fs::Permissions::from_mode(0o400)).unwrap();

    let doctor = fixture.spawn("doctor");
    let mut status = None;
    until("doctor diagnosis", || {
        status = fixture.children[doctor].try_wait().unwrap();
        status.is_some()
    });
    assert!(status.unwrap().success());
    let diagnosis = fs::read_to_string(fixture.root.join("doctor.out")).unwrap();
    assert!(diagnosis.contains("✗ database:") && diagnosis.contains("is not writable"), "{diagnosis}");
    assert!(!fixture.root.join("state/daemon.lock").exists(), "doctor started a daemon on an unwritable database");
    let daemon = fixture.spawn("daemon");
    until("startup refusal", || {
        status = fixture.children[daemon].try_wait().unwrap();
        status.is_some()
    });
    assert!(!status.unwrap().success());
    assert!(fixture.root.join("state/daemon.lock").exists(), "daemon startup did not create the expected lock");
    let error = fs::read_to_string(fixture.root.join("daemon.err")).unwrap();
    assert!(error.contains("network.db") && error.contains("is not writable"), "{error}");
    assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o400);

    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    let daemon = fixture.spawn("daemon");
    until("daemon recovery", || {
        assert!(fixture.children[daemon].try_wait().unwrap().is_none());
        UnixStream::connect(fixture.root.join("state/network.sock")).is_ok()
    });
    let db = rusqlite::Connection::open(&path).unwrap();
    assert_eq!(db.query_row::<String, _, _>("SELECT body FROM kept", [], |r| r.get(0)).unwrap(), "permanent");
    assert_eq!(db.pragma_query_value::<i64, _>(None, "user_version", |r| r.get(0)).unwrap(), 17);
    let doctor = fixture.spawn("doctor");
    until("doctor recovery", || {
        status = fixture.children[doctor].try_wait().unwrap();
        status.is_some()
    });
    assert!(status.unwrap().success());
    let diagnosis = fs::read_to_string(fixture.root.join("doctor.out")).unwrap();
    assert!(diagnosis.contains("✓ database writable:") && diagnosis.contains("✓ daemon running"), "{diagnosis}");
}
