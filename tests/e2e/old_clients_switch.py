"""Switching a machine's daemon to this build under its running older clients (0.12.x `reason-network mcp`), with some
of their sessions in folders outside every registered project, as on the machine 1.0.0 was first switched on.

There, 1.0.0 refused those sessions when their clients reconnected, in words they don't know; each such client left
the refused connection open and tried again on a new one, again and again, and once more for every connection left
open when the daemon restarted. The daemon ran out of its 256 file descriptors (launchd's limit), exited, and
launchd restarted it into the same state every 10 s.

    cargo build && REASON_NETWORK_OLD_BIN=<an older reason-network, e.g. 0.12.3> \\
        env -u CLAUDE_CODE_MESSAGING_SOCKET python3 tests/e2e/old_clients_switch.py

No team, no network: everything is in a temporary home, with launchctl and notifications faked.
"""
import ctypes, fcntl, json, os, resource, signal, socket, subprocess, sys, tempfile, threading, time, uuid

ROOT = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
NEW = os.path.join(ROOT, "target", "debug", "reason-network")
OLD = os.environ["REASON_NETWORK_OLD_BIN"]
D = tempfile.mkdtemp(prefix="rn-old-")
HOME, CLAUDE, WORK, FAKE = f"{D}/home", f"{D}/claude", f"{D}/work", f"{D}/bin"
STATE = f"{HOME}/.reason/network"
SOCK = f"{STATE}/network.sock"
OFF_HERE = "Your user turned Reason Network off for this folder"
results = []


def check(name, ok, detail=""):
    results.append(ok)
    print(f"{'PASS' if ok else 'FAIL'}: {name}" + ("" if ok else f"\n      {str(detail)[:1500]}"), flush=True)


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


def open_files(pid):
    """How many descriptors `pid` has open, or None once it is gone."""
    if sys.platform == "linux":
        try:
            return len(os.listdir(f"/proc/{pid}/fd"))
        except OSError:
            return None
    buf = (ctypes.c_uint64 * 8192)()
    n = ctypes.CDLL("/usr/lib/libproc.dylib").proc_pidinfo(pid, 1, 0, buf, ctypes.sizeof(buf))  # PROC_PIDLISTFDS
    return n // 8 if n > 0 else None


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


class Daemon:
    """A daemon allowed 256 open files, as launchd starts it; as its service (`--service`), it waits for the lock."""

    def __init__(self, binary, service=False):
        def limit():
            resource.setrlimit(resource.RLIMIT_NOFILE, (256, resource.getrlimit(resource.RLIMIT_NOFILE)[1]))

        args = [binary, "daemon"] + (["--service"] if service else [])
        self.p = subprocess.Popen(args, env=env(), stdout=open(f"{D}/daemon.log", "a"), stderr=subprocess.STDOUT,
                                  stdin=subprocess.DEVNULL, start_new_session=True, preexec_fn=limit)

    def up(self, current=None):
        """Waits till it serves, past a daemon one of the clients started itself (they do while none runs)."""
        deadline = time.time() + 20
        while time.time() < deadline and self.p.poll() is None:
            h = holder()
            if h == self.p.pid:
                try:
                    s = socket.socket(socket.AF_UNIX)
                    s.connect(SOCK)
                    s.close()
                    return True
                except OSError:
                    pass
            elif h and (current is None or h != current.p.pid):
                os.kill(h, signal.SIGKILL)
            time.sleep(0.05)
        return False

    def kill(self):
        if self.p.poll() is None:
            self.p.kill()
            self.p.wait()


def take_over(current):
    """This build's service daemon in place of `current`, as setup or launchctl kickstart -k swaps them."""
    nxt = Daemon(NEW, service=True)
    time.sleep(0.3)
    current.kill()
    nxt.up(current)
    return nxt


class Session:
    """An older client's session: its `reason-network mcp`, with a transcript (and a messaging socket for Claude)."""

    def __init__(self, i, cwd):
        self.claude = i % 3 != 2
        sid = str(uuid.uuid4())
        if self.claude:
            os.makedirs(f"{CLAUDE}/projects/{cwd.replace('/', '-')}", exist_ok=True)
            with open(f"{CLAUDE}/projects/{cwd.replace('/', '-')}/{sid}.jsonl", "w") as f:
                f.write('{"type":"user","message":{"content":"hi"}}\n')
            sock = f"{D}/s{i}.sock"
            self.listener = socket.socket(socket.AF_UNIX)
            self.listener.bind(sock)
            self.listener.listen(8)
            extra, client = {"CLAUDECODE": "1", "CLAUDE_CODE_SESSION_ID": sid, "CLAUDE_CODE_MESSAGING_SOCKET": sock}, "claude-code"
        else:
            extra, client = {}, "codex-mcp-client"
        self.meta = None if self.claude else {"threadId": sid, "sessionId": sid}
        self.p = subprocess.Popen([OLD, "mcp"], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                  stderr=open(f"{D}/mcp-{i}.err", "a"), env=env(extra), cwd=cwd, text=True, bufsize=1,
                                  start_new_session=True)
        self.id = 0
        self.req("initialize", {"protocolVersion": "2025-06-18", "capabilities": {},
                                "clientInfo": {"name": client, "version": "1"}})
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

    def tool(self, name):
        params = {"name": name, "arguments": {}}
        if self.meta:
            params["_meta"] = self.meta
        res = self.req("tools/call", params)
        return "\n".join(c.get("text", "") for c in res.get("result", {}).get("content", [])) or json.dumps(res)


def git(*args):
    subprocess.run(["git", *args], check=True, capture_output=True)


def main():
    for d in (STATE, FAKE, f"{D}/tmp", f"{CLAUDE}/projects", f"{HOME}/.codex/sessions"):
        os.makedirs(d, exist_ok=True)
    for name, body in {"notify": f'printf "%s\\n" "$*" >> {D}/notify.log\n', "launchctl": "exit 1\n",
                       "osascript": f'printf "%s\\n" "$*" >> {D}/unexpected.log\n'}.items():
        with open(f"{FAKE}/{name}", "w") as f:
            f.write("#!/bin/sh\n" + body)
        os.chmod(f"{FAKE}/{name}", 0o755)
    inside = []
    config = ('person = "alex"\nshare_paths = false\nshare_unmanaged = false\nlan = false\ntray = false\nreason = false\n'
              'auto_update = false\n\n[inbound]\ndefault = "accept"\n')
    for repo in ("api", "web"):
        main_dir = f"{WORK}/{repo}"
        os.makedirs(main_dir)
        git("init", "-q", "-b", "main", main_dir)
        git("-C", main_dir, "-c", "user.email=a@b", "-c", "user.name=a", "commit", "-q", "--allow-empty", "-m", "init")
        inside.append(main_dir)
        for i in range(4):
            git("-C", main_dir, "worktree", "add", "-q", "-b", f"b{i}", f"{WORK}/trees/{repo}-{i}")
            inside.append(f"{WORK}/trees/{repo}-{i}")
        config += f'\n[[project]]\npath = "{main_dir}"\nname = "{repo}"\nwake = true\n'
    outside = [f"{WORK}/elsewhere-{i}" for i in range(8)]
    for o in outside:
        os.makedirs(o)
    # As on the machine: projects written before the switch (the older daemon ignores them).
    with open(f"{STATE}/config.toml", "w") as f:
        f.write(config)

    print("== under the older daemon: every session registers", flush=True)
    old = Daemon(OLD)
    old.up()
    cwds = [inside[i % len(inside)] for i in range(16)] + outside
    sessions = []
    for i, cwd in enumerate(cwds):
        s = Session(i, cwd)
        s.tool("list_team")
        sessions.append(s)

    print("== switched to this build's daemon, allowed 256 open files", flush=True)
    new = take_over(old)
    check("this build's daemon starts on the older one's state", new.p.poll() is None, open(f"{D}/daemon.log").read()[-800:])
    counts = []
    for _ in range(120):
        counts.append(open_files(new.p.pid))
        if _ % 10 == 0:
            for s in sessions[:4]:
                s.tool("list_team")
        time.sleep(0.5)
    alive = [c for c in counts if c]
    first, last = alive[: len(alive) // 5], alive[-(len(alive) // 5):]
    print(f"   open files: first fifth {sum(first) / len(first):.0f}, last fifth {sum(last) / len(last):.0f}, "
          f"peak {max(alive)}", flush=True)
    check("for a minute its open files don't grow (each older client keeps one connection)",
          sum(last) / len(last) <= sum(first) / len(first) + 3, alive)
    out = sessions[-1].tool("list_team")
    check("an older client's session outside the projects is told so in its own words", OFF_HERE in out, out)

    print("== restarts, as launchctl kickstart -k does: every client reconnects at once", flush=True)
    for r in range(3):
        new = take_over(new)
        peak = 0
        for _ in range(16):
            peak = max(peak, open_files(new.p.pid) or 0)
            time.sleep(0.5)
        check(f"restart {r + 1}: it keeps running, {peak} open files at most", new.p.poll() is None and peak < 200,
              open(f"{D}/daemon.log").read()[-800:])
    log = open(f"{D}/daemon.log").read()
    check("no file descriptor ran out", "Too many open files" not in log and "can't accept" not in log, log[-800:])
    check("nothing reached the real notifications", not os.path.exists(f"{D}/unexpected.log"))

    new.kill()
    for s in sessions:
        s.p.kill()
    # Clients that outlived their daemon may have started one of their own: the one holding this home's lock (never by
    # name: REASON_NETWORK_OLD_BIN may be the binary the machine's own daemon runs).
    for _ in range(5):
        time.sleep(1)
        h = holder()
        if h:
            os.kill(h, signal.SIGKILL)
    print(f"\n{sum(results)}/{len(results)} passed  (logs in {D})")
    sys.exit(0 if all(results) else 1)


if __name__ == "__main__":
    main()
