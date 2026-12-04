"""An older engine's daemon, started by a session opened before the switch, doesn't keep the machine.

Sessions opened before a machine switched to this build still run the older engine's `reason-network mcp` (0.12.x).
When no daemon answers one, it starts its own: whenever this build's daemon restarts (an update, a crash, by hand),
the older one can get the lock first, and this build's service would wait for it for good, the machine silently on the
older engine (no projects, no routing, no inbox). This build's daemon takes the lock from it instead.

    cargo build && REASON_NETWORK_OLD_BIN=<an older reason-network, e.g. 0.12.3> \\
        env -u CLAUDE_CODE_MESSAGING_SOCKET python3 tests/e2e/old_daemon_takeover.py

No team, no network: everything is in a temporary home, with launchctl and notifications faked.
"""
import fcntl, json, os, signal, socket, subprocess, sys, tempfile, threading, time, uuid

ROOT = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
# REASON_NETWORK_NEW_BIN: another build in its place (an earlier one fails, as the machines did).
NEW = os.environ.get("REASON_NETWORK_NEW_BIN") or os.path.join(ROOT, "target", "debug", "reason-network")
OLD = os.environ["REASON_NETWORK_OLD_BIN"]
D = tempfile.mkdtemp(prefix="rn-takeover-", dir="/tmp")
HOME, CLAUDE, WORK, FAKE = f"{D}/home", f"{D}/claude", f"{D}/work", f"{D}/bin"
STATE = f"{HOME}/.reason/network"
SOCK = f"{STATE}/network.sock"
results = []


def check(name, ok, detail=""):
    results.append(bool(ok))
    print(f"{'PASS' if ok else 'FAIL'}: {name}" + ("" if ok else f"\n      {str(detail)[-1500:]}"), flush=True)


def env(extra=None):
    e = {"PATH": f"{FAKE}:/usr/bin:/bin", "HOME": HOME, "TMPDIR": f"{D}/tmp", "CLAUDE_CONFIG_DIR": CLAUDE,
         "CODEX_HOME": f"{HOME}/.codex", "REASON_NETWORK_NO_UPDATE": "1", "REASON_NETWORK_NO_TRAY": "1",
         "REASON_NETWORK_NO_MDNS": "1", "REASON_NETWORK_NO_SERVICE": "1",
         # Constrain the older released engine; this client no longer reads the removed list override.
         "REASON_NETWORK_RELAYS_URL": "http://127.0.0.1:9/none.json",
         "REASON_NETWORK_OSASCRIPT_BIN": f"{FAKE}/notify", "REASON_NETWORK_NOTIFY-SEND_BIN": f"{FAKE}/notify",
         # One folder for both engines, as they shared before this engine moved to its own.
         "REASON_NETWORK_HOME": STATE}
    e.update(extra or {})
    return e


def log():
    try:
        return open(f"{STATE}/daemon.log").read()
    except OSError:
        return ""


def holder():
    """The pid of the daemon holding this home's lock, if one does."""
    try:
        with open(f"{STATE}/daemon.lock") as lock:
            try:
                fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
                return None
            except BlockingIOError:
                return int(lock.read().strip() or 0) or None
    except OSError:
        return None


def program(pid):
    """The program `pid` runs (ps's command, its first word)."""
    out = subprocess.run(["ps", "-o", "comm=", "-p", str(pid)], capture_output=True, text=True).stdout.strip()
    return out or None


def ask(request, timeout=5):
    """One request to whichever daemon serves this home, and its answer."""
    try:
        s = socket.socket(socket.AF_UNIX)
        s.settimeout(timeout)
        s.connect(SOCK)
        s.sendall((json.dumps(request) + "\n").encode())
        line = s.makefile().readline()
        s.close()
        return json.loads(line) if line else None
    except (OSError, ValueError):
        return None


def engine():
    """What the daemon serving this home says it is: this build's answer to `version`, or the older one's error."""
    r = ask({"id": 1, "op": "version"})
    if not r:
        return None
    return r.get("result", {}).get("engine") if r.get("ok") else "older"


def wait(what, until, secs=20):
    deadline = time.time() + secs
    while time.time() < deadline:
        v = until()
        if v:
            return v
        time.sleep(0.1)
    return None


def daemon(binary, service):
    return subprocess.Popen([binary, "daemon"] + (["--service"] if service else []), env=env(),
                            stdout=open(f"{STATE}/daemon.log", "a"), stderr=subprocess.STDOUT,
                            stdin=subprocess.DEVNULL, start_new_session=True)


class Session:
    """A session opened before the switch: the older engine's `reason-network mcp`, in a registered project."""

    def __init__(self, cwd):
        sid = str(uuid.uuid4())
        self.p = subprocess.Popen([OLD, "mcp"], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                  stderr=open(f"{D}/mcp.err", "a"), env=env(), cwd=cwd, text=True, bufsize=1,
                                  start_new_session=True)
        self.meta = {"threadId": sid, "sessionId": sid}
        self.id = 0
        self.req("initialize", {"protocolVersion": "2025-06-18", "capabilities": {},
                                "clientInfo": {"name": "codex-mcp-client", "version": "1"}})
        self.p.stdin.write(json.dumps({"jsonrpc": "2.0", "method": "notifications/initialized"}) + "\n")

    def req(self, method, params, timeout=30):
        self.id += 1
        self.p.stdin.write(json.dumps({"jsonrpc": "2.0", "id": self.id, "method": method, "params": params}) + "\n")
        got = {}

        def read():
            while True:
                line = self.p.stdout.readline()
                if not line:
                    return
                msg = json.loads(line)
                if msg.get("id") == self.id:
                    got["msg"] = msg
                    return

        t = threading.Thread(target=read, daemon=True)
        t.start()
        t.join(timeout)
        return got.get("msg", {})

    def list_team(self):
        res = self.req("tools/call", {"name": "list_team", "arguments": {}, "_meta": self.meta})
        return "\n".join(c.get("text", "") for c in res.get("result", {}).get("content", [])) or json.dumps(res)


def stop_all():
    """Every daemon of this home, by the lock (never by name: REASON_NETWORK_OLD_BIN may be the machine's own)."""
    for _ in range(20):
        h = holder()
        if not h:
            return
        os.kill(h, signal.SIGKILL)
        time.sleep(0.2)


def main():
    for d in (STATE, FAKE, f"{D}/tmp", f"{CLAUDE}/projects", f"{HOME}/.codex/sessions"):
        os.makedirs(d, exist_ok=True)
    for name, body in {"notify": f'printf "%s\\n" "$*" >> {D}/notify.log\n', "launchctl": "exit 1\n",
                       "osascript": f'printf "%s\\n" "$*" >> {D}/unexpected.log\n'}.items():
        with open(f"{FAKE}/{name}", "w") as f:
            f.write("#!/bin/sh\n" + body)
        os.chmod(f"{FAKE}/{name}", 0o755)
    api = f"{WORK}/api"
    os.makedirs(api)
    subprocess.run(["git", "init", "-q", "-b", "main", api], check=True)
    with open(f"{STATE}/config.toml", "w") as f:
        f.write('person = "alex"\nlan = false\ntray = false\nreason = false\nauto_update = false\n\n'
                f'[[project]]\npath = "{api}"\nname = "api"\n')

    print("== this build's service daemon, and a session of the older engine on it", flush=True)
    ours = daemon(NEW, service=True)
    check("this build's daemon serves", wait("serving", lambda: holder() == ours.pid and engine()), log())
    session = Session(api)
    out = session.list_team()
    check("the older session's tools work on it", "api" in out or "alex" in out, out)

    print("== it restarts; meanwhile the older session starts its own daemon, which gets the lock", flush=True)
    ours.send_signal(signal.SIGTERM)
    ours.wait(10)
    stray = wait("the older session's daemon", lambda: (h := holder()) and engine() == "older" and h, secs=40)
    check("the older session started a daemon of its own engine, which holds the lock (the bug's start)", stray,
          f"holder {holder()}, engine {engine()}")
    if not stray:
        stop_all()
        return finish()
    print(f"   older daemon: pid {stray} ({program(stray)})", flush=True)

    print("== this build's service starts again, as launchd brings it back", flush=True)
    ours = daemon(NEW, service=True)
    back = wait("this build holding the lock", lambda: holder() == ours.pid and engine() == "maxgent-ai/reason", 30)
    check("it takes the lock from the older daemon, and serves", back, log()[-1500:])
    check("the older daemon is gone", wait("gone", lambda: subprocess.run(["kill", "-0", str(stray)],
                                                                          capture_output=True).returncode != 0, 10))
    check("its log says what it took over from",
          "is not this engine" in log() and f"took over the lock from pid {stray}" in log(), log()[-1500:])
    out = session.list_team()
    check("the older session reconnects, to this build's daemon", ("api" in out or "alex" in out)
          and holder() == ours.pid, out)
    doctor = subprocess.run([NEW, "doctor"], env=env(), capture_output=True, text=True, timeout=60).stdout
    check("doctor says the daemon running is this one", "is this one" in doctor, doctor)

    print("== this build's daemons leave each other be", flush=True)
    second = daemon(NEW, service=False)
    second.wait(20)
    check("another of its daemons, started by hand, exits; the one running stays",
          holder() == ours.pid and ours.poll() is None, log()[-800:])
    waiting = daemon(NEW, service=True)
    time.sleep(3)
    check("another service daemon waits its turn; the one running stays",
          holder() == ours.pid and ours.poll() is None and waiting.poll() is None, log()[-800:])
    waiting.kill()

    print("== without a service: this build's client finds the older daemon and has its own take over", flush=True)
    ours.kill()
    ours.wait()
    stray = wait("the older session's daemon", lambda: (h := holder()) and engine() == "older" and h, secs=40)
    check("the older session started its own daemon again", stray, f"holder {holder()}")
    if stray:
        r = subprocess.run([NEW, "team", "--json"], env=env(), capture_output=True, text=True, timeout=60)
        h = holder()
        check("a command of this build runs on its own daemon, which took over",
              h and h != stray and engine() == "maxgent-ai/reason", f"{r.stdout}\n{r.stderr}\n{log()[-1200:]}")

    session.p.kill()
    stop_all()
    check("nothing reached the real notifications", not os.path.exists(f"{D}/unexpected.log"))
    finish()


def finish():
    print(f"\n{sum(results)}/{len(results)} passed  (logs in {D})")
    sys.exit(0 if results and all(results) else 1)


if __name__ == "__main__":
    main()
