"""Isolated acceptance of plan section 5, with two fake machines and agent sessions.

    cargo build --locked && python3 tests/e2e/acceptance.py
    REASON_NETWORK_OLD_BIN=/path/to/official/reason-network python3 tests/e2e/acceptance.py
    REASON_NETWORK_PREVIOUS_BIN=/path/to/previous/debug/reason-network python3 tests/e2e/acceptance.py

Uses a loopback-only relay built from Cargo.lock; the first build needs crates.io.
Uses the Python standard library and proofs.py's fresh signing key. No real
team, agent, browser, notification, gh login, service, or installation is used.
Unix only, like the existing e2e scripts. All state and copied binaries are removed
after the owned processes stop, including on failure or Ctrl-C. --keep preserves
the isolated directory for diagnosis (it contains this run's disposable team key).

READY is deliberately explicit: enable a dependency only after rebasing onto its
merge in origin/main. Pending scenarios have executable assertions, not passes.
The GUI inbox actions use real messages routed into the person's inbox by T4.
T7's held-message check waits for the real 60-second deadline plus 15-second grace.
Official 0.12.3 rejects unknown names locally and points to list_team/who; verify
that directory lists the projects. A known stale session must still reach the new
daemon and be refused with the registered projects in the actual reply.
"""

import argparse
import contextlib
import http.cookiejar
import json
import os
from pathlib import Path
import queue
import re
import shutil
import signal
import socket
import sqlite3
import subprocess
import sys
import tempfile
import threading
import time
import traceback
import unicodedata
import urllib.error
import urllib.parse
import urllib.request
import uuid

from proofs import TRUST, proof
from relay import Relay, relay_binary


ROOT = Path(__file__).resolve().parents[2]
BIN = ROOT / "target" / "debug" / "reason-network"
READY = {"T2": True, "T4": True, "T7": True, "R1": True}
ME, FRIEND = "chenhanbin1101", "chunlin"
WAIT = 60


def expect(ok, detail):
    if not ok:
        raise AssertionError(detail)


def live_descendants(root_pids):
    """Process ids that descend from `root_pids`. A parent that has already exited is not walked."""
    try:
        out = subprocess.check_output(["ps", "-axo", "pid=,ppid="], text=True)
    except (OSError, subprocess.CalledProcessError):
        return set()
    children = {}
    for line in out.splitlines():
        parts = line.split()
        if len(parts) < 2:
            continue
        children.setdefault(parts[1], []).append(parts[0])
    seen, stack = set(), [str(pid) for pid in root_pids if pid]
    while stack:
        parent = stack.pop()
        for child in children.get(parent, ()):
            if child not in seen:
                seen.add(child)
                stack.append(child)
    return seen


def cwd_under(pid, root):
    try:
        out = subprocess.check_output(
            ["lsof", "-a", "-p", str(pid), "-d", "cwd", "-Fn"], text=True, stderr=subprocess.DEVNULL)
    except (OSError, subprocess.CalledProcessError):
        return False
    return root in out


def headless_launches(root=None, owned=()):
    """Live `codex exec` and `claude -p` that this run owns.

    A test daemon must not leave either one: `codex exec` is this machine's real Codex, and it clones Codex's
    plugin repository. The person's own Codex, started outside the suite, is not this run's. A process counts
    when its command or working directory is under `root`, or its pid was a descendant of a test daemon.
    """
    owned = {str(pid) for pid in owned}
    try:
        out = subprocess.check_output(["ps", "-axww", "-o", "pid=,command="], text=True)
    except (OSError, subprocess.CalledProcessError) as error:
        return [("", f"ps failed: {error}")]
    root_s = os.fspath(root) if root is not None else ""
    found = []
    for line in out.splitlines():
        line = line.strip()
        if not line:
            continue
        pid, _, cmd = line.partition(" ")
        argv = cmd.split()
        if len(argv) < 2:
            continue
        base = os.path.basename(argv[0])
        headless = (base == "codex" and "exec" in argv[1:4]) or (
            base == "claude" and any(flag in argv[1:6] for flag in ("-p", "--print")))
        if not headless:
            continue
        if root is None or pid in owned or (root_s and root_s in cmd) or (root_s and cwd_under(pid, root_s)):
            found.append((pid, cmd))
    return found


def until(read, predicate, description, timeout=WAIT):
    end = time.monotonic() + timeout
    while True:
        value = read()
        if predicate(value):
            return value
        if time.monotonic() >= end:
            raise AssertionError(f"{description}: timed out; last result: {value!r}")
        time.sleep(0.25)


class Local:
    """Persistent local protocol client; registrations live for this connection."""

    def __init__(self, peer):
        self.sock = socket.socket(socket.AF_UNIX)
        self.sock.settimeout(90)
        self.sock.connect(str(peer.state / "network.sock"))
        self.file = self.sock.makefile("rwb")
        self.id = 0
        peer.clients.append(self)

    def frame(self, op, **args):
        self.id += 1
        self.file.write((json.dumps(dict(id=self.id, op=op, **args)) + "\n").encode())
        self.file.flush()
        while True:
            line = self.file.readline()
            expect(line, f"daemon closed connection during {op}")
            reply = json.loads(line)
            if reply.get("id") == self.id:
                return reply  # Events belong to the fake agent, never a real one.

    def call(self, op, **args):
        reply = self.frame(op, **args)
        expect(reply.get("ok"), f"{op}: {reply}")
        return reply.get("result")

    def close(self):
        self.file.close()
        self.sock.close()


class FakePeerly(threading.Thread):
    """Peerly open on `peer`'s machine: its tray asks for banners every half second, as Peerly's does, says each was
    shown, and keeps them in `peer.shown`. Nothing reaches this machine's real notifications."""

    def __init__(self, peer):
        super().__init__(daemon=True)
        self.client = Local(peer)
        peer.clients.remove(self.client)  # Its thread's: closed there, once the daemon is gone.
        self.peer, self.done = peer, threading.Event()
        self.start()

    def run(self):
        posted = []
        try:
            while not self.done.is_set():
                taken = self.client.call("banners", allowed=True, posted=posted)
                self.peer.shown.extend(f"{b['title']} {b['body']}" for b in taken)
                posted = [{"id": b["id"], "shown": True} for b in taken]
                self.done.wait(0.5)
        except (AssertionError, OSError, ValueError):
            pass  # The daemon stopped, or is a release without banners.
        finally:
            with contextlib.suppress(OSError, ValueError):
                self.client.close()


class Agent(Local):
    """A fake agent using the daemon registration, mailbox and hook APIs."""

    def __init__(self, peer, project, name, agent="codex"):
        super().__init__(peer)
        self.peer = peer
        self.cwd = peer.projects / project
        self.session_id = str(uuid.uuid4())
        self.agent = agent
        self.key = agent + ":" + self.session_id
        self.address = self.call("register", session=dict(
            key=self.key, agent=agent, cwd=str(self.cwd),
            agent_session_id=self.session_id, tier="pull", name=name,
        ))["address"]

    def send(self, to, body, reply_to=None, notify=False, wake=True):
        args = dict(body=body, to=to, wake=wake, notify=notify)
        args["from"] = self.key
        if reply_to is not None:
            args["reply_to"] = reply_to
        result = self.call("send", **args)
        expect(len(result["ids"]) == 1, f"expected one message: {result}")
        expect(all(r["state"] != "refused" for r in result["recipients"]), result)
        return result

    def receive(self, message_id):
        inbox = until(lambda: self.call("inbox", key=self.key, peek=True),
                      lambda v: any(m["id"] == message_id for m in v["messages"]),
                      f"{self.address} receiving {message_id}")
        args = dict(key=self.key, ids=[message_id])
        if READY["T7"]:
            args["via"] = "pull"
        self.call("delivered", **args)
        return next(m for m in inbox["messages"] if m["id"] == message_id)

    def hook(self, event):
        return self.call("hook", agent=self.agent, event=event, session_id=self.session_id,
                         cwd=str(self.cwd), mail=True)

    def shown_by_hook(self, message_id, event):
        reply = self.hook(event)
        expect(message_id in reply["ids"] and message_id in (reply["text"] or ""), reply)
        self.call("delivered", key=self.key, ids=reply["ids"], via="hook")


class Claude:
    """A fake pre-setup Claude host: accepts direct posts, keeps approval pending.

    Its registry uses this test process's live PID, and its socket/transcript live
    under the peer's temporary HOME. No real Claude process or socket is used.
    """

    made = 0

    def __init__(self, peer):
        self.peer = peer
        self.session_id = str(uuid.uuid4())
        # Each its own name: an earlier one is still remembered (offline), and no other session takes its name.
        Claude.made += 1
        self.name = f"warehouse-held-{Claude.made}"
        self.address = f"{peer.person}/{self.name}"
        self.directory = Path(peer.env["CLAUDE_CONFIG_DIR"])
        sessions = self.directory / "sessions"
        sessions.mkdir(parents=True, exist_ok=True)
        self.registry = sessions / f"{os.getpid()}.json"
        self.transcript = self.directory / "projects" / "warehouse" / f"{self.session_id}.jsonl"
        self.transcript.parent.mkdir(parents=True, exist_ok=True)
        self.transcript.write_text(json.dumps(dict(type="user", permissionMode="bypassPermissions")) + "\n")
        (self.directory / "settings.json").write_text(json.dumps({"dialogExpiry": "60s"}))
        self.socket_path = peer.root / "claude.sock"
        self.socket = socket.socket(socket.AF_UNIX)
        self.socket.bind(str(self.socket_path))
        self.socket.listen()
        self.socket.settimeout(0.25)
        self.messages, self.errors = [], []
        self.stopped = threading.Event()
        self.closed = False
        self.thread = threading.Thread(target=self.listen, daemon=True)
        peer.fixtures.append(self)
        self.thread.start()
        self.write_registry()

    def write_registry(self, started=None):
        """Claude Code's registry entry for the session; `started` (ms) as a session that just started has it."""
        entry = dict(pid=os.getpid(), sessionId=self.session_id, cwd=str(self.peer.projects / "warehouse"),
                     name=self.name, nameSource="user", status="idle",
                     messagingSocketPath=str(self.socket_path))
        if started is not None:
            entry["startedAt"] = started
        self.registry.write_text(json.dumps(entry))

    def listen(self):
        while not self.stopped.is_set():
            try:
                connection, _ = self.socket.accept()
            except socket.timeout:
                continue
            except OSError as error:
                if not self.stopped.is_set():
                    self.errors.append(str(error))
                break
            try:
                with connection:
                    connection.settimeout(5)
                    with connection.makefile("rb") as stream:
                        for line in stream:
                            self.messages.append(json.loads(line))
            except (OSError, ValueError) as error:
                self.errors.append(str(error))

    def approve(self, message_id):
        message = next(m["message"] for m in self.messages if message_id in m["message"]["content"])
        answer = dict(type="assistant", message=dict(role="assistant", content=[dict(type="text", text="ok")]))
        with self.transcript.open("a") as out:
            out.write(json.dumps(dict(type="user", origin={"kind": "peer"}, message=message)) + "\n")
            # Its model goes on from it: only then has it seen it.
            out.write(json.dumps(answer) + "\n")

    def close(self):
        if self.closed:
            return
        self.closed = True
        self.registry.unlink(missing_ok=True)
        self.stopped.set()
        self.socket.close()
        self.thread.join(6)
        self.socket_path.unlink(missing_ok=True)
        expect(not self.thread.is_alive(), "fake Claude socket reader survived cleanup")
        self.peer.api.call("hook", agent="claude-code", event="end", session_id=self.session_id, mail=False)


class Mcp:
    """Exercise the actual list_team tool, not only its underlying Who request."""

    def __init__(self, peer, project):
        self.p = subprocess.Popen([peer.binary, "mcp"], env=peer.env,
                                  cwd=peer.projects / project, stdin=subprocess.PIPE,
                                  stdout=subprocess.PIPE, stderr=peer.log, text=True)
        peer.children.append(self.p)
        self.lines = queue.Queue()
        self.reader = threading.Thread(target=self.read, daemon=True)
        self.reader.start()
        self.id = 0
        self.meta = {"sessionId": str(uuid.uuid4())}
        self.req("initialize", dict(protocolVersion="2025-06-18", capabilities={},
                                    clientInfo=dict(name="codex-mcp-client", version="1")))
        self.p.stdin.write(json.dumps(dict(jsonrpc="2.0", method="notifications/initialized")) + "\n")
        self.p.stdin.flush()

    def read(self):
        for line in self.p.stdout:
            self.lines.put(line)
        self.lines.put(None)

    def req(self, method, params):
        self.id += 1
        self.p.stdin.write(json.dumps(dict(jsonrpc="2.0", id=self.id, method=method, params=params)) + "\n")
        self.p.stdin.flush()
        end = time.monotonic() + 90
        while True:
            line = self.lines.get(timeout=max(0.01, end - time.monotonic()))
            expect(line is not None, f"MCP exited during {method}")
            value = json.loads(line)
            if value.get("id") == self.id:
                expect("error" not in value, value)
                return value["result"]

    def team(self):
        value = self.req("tools/call", dict(name="list_team", arguments={}, _meta=self.meta))
        expect(not value.get("isError"), value)
        return "\n".join(c.get("text", "") for c in value.get("content", []))

    def close(self):
        self.p.stdin.close()
        try:
            self.p.wait(5)
        except subprocess.TimeoutExpired:
            self.p.terminate()
            self.p.wait(5)
        self.reader.join(5)
        self.p.stdout.close()


class Gui:
    HTTP_OPS = {"projects", "project_save", "grok", "remove_project"}

    def __init__(self, peer):
        self.peer = peer
        url = urllib.parse.urlsplit(peer.api.call("gui"))
        expect(url.hostname == "127.0.0.1" and url.port, url)
        self.origin = f"http://{url.netloc}"
        self.cookies = http.cookiejar.CookieJar()
        # Ignore HTTP_PROXY, including for loopback: no test secret may leave here.
        self.http = urllib.request.build_opener(urllib.request.ProxyHandler({}),
                                               urllib.request.HTTPCookieProcessor(self.cookies))
        self.csrf = None
        token = urllib.parse.parse_qs(url.fragment)["token"][0]
        status, value = self.request("/auth", {"token": token})
        expect(status == 200 and value.get("csrf") and list(self.cookies), value)
        self.csrf = value["csrf"]
        status, _ = self.request("/auth", {"token": token})
        expect(status == 401, "launch token was reusable")
        self.id = 0

    def request(self, path, data=None, headers=None):
        h = {"Origin": self.origin}
        if data is not None:
            h["Content-Type"] = "application/json"
        if self.csrf:
            h["X-CSRF-Token"] = self.csrf
        h.update(headers or {})
        req = urllib.request.Request(self.origin + path,
                                     data=None if data is None else json.dumps(data).encode(), headers=h)
        try:
            response = self.http.open(req, timeout=90)
        except urllib.error.HTTPError as error:
            response = error
        with response:
            raw = response.read().decode()
            try:
                value = json.loads(raw)
            except ValueError:
                value = raw
            return response.status, value

    def frame(self, op, **args):
        if op not in self.HTTP_OPS:
            return self.peer.api.frame(op, **args)
        self.id += 1
        status, value = self.request("/api", dict(id=self.id, op=op, **args))
        expect(status == 200 and value.get("id") == self.id, (status, value))
        return value

    def call(self, op, **args):
        value = self.frame(op, **args)
        expect(value.get("ok"), value)
        return value.get("result")

    def record(self, message_id):
        rows = self.call("message_thread", message_id=message_id)
        return next((r for r in rows if r["message"]["id"] == message_id), None)


class Peer:
    def __init__(self, suite, person, machine, binary=BIN, suffix=""):
        self.root = suite.root / (person + suffix)
        self.root.mkdir()
        self.state = self.root / "network"
        self.home = self.root / "home"
        self.projects = self.root / "projects"
        for path in (self.state, self.home, self.projects):
            path.mkdir()
        self.person, self.machine = person, machine
        self.binary = str(self.root / "reason-network")
        shutil.copy2(binary, self.binary)
        self.children, self.clients, self.fixtures = [], [], []
        # The banners Peerly showed this machine's person (`FakePeerly`), as "title body", across restarts.
        self.shown, self.peerly = [], None
        self.log = (self.root / "daemon.log").open("a")
        # A short explicit path avoids paths::socket's shared /tmp fallback.
        expect(len(os.fsencode(self.state / "network.sock")) < 100, "use a shorter temporary root")
        prefixes = ("CLAUDE", "CODEX", "CURSOR", "OPENCODE", "GROK", "GEMINI", "COPILOT",
                    "REASON", "TINCAN", "GH_", "GITHUB_", "GIT_")
        self.env = {k: v for k, v in os.environ.items() if not k.startswith(prefixes)}
        self.env.update({
            "HOME": str(self.home), "USERPROFILE": str(self.home),
            "XDG_CONFIG_HOME": str(self.home / ".config"), "XDG_DATA_HOME": str(self.home / ".local/share"),
            "XDG_CACHE_HOME": str(self.home / ".cache"), "CLAUDE_CONFIG_DIR": str(self.home / ".claude"),
            "CODEX_HOME": str(self.home / ".codex"), "CURSOR_CONFIG_DIR": str(self.home / ".cursor"),
            "GH_CONFIG_DIR": str(self.home / ".config/gh"), "GH_PROMPT_DISABLED": "1",
            "PATH": str(suite.bin) + os.pathsep + os.environ.get("PATH", ""),
            "REASON_NETWORK_HOME": str(self.state), "REASON_NETWORK_MACHINE": machine,
            "REASON_NETWORK_NO_MDNS": "1", "REASON_NETWORK_NO_SERVICE": "1",
            "REASON_NETWORK_NO_UPDATE": "1", "REASON_NETWORK_NO_TRAY": "1",
            "REASON_NETWORK_TRUST_KEYS": TRUST,
            "REASON_NETWORK_CODEX_BIN": str(suite.bin / "codex"),
            "REASON_NETWORK_CLAUDE_BIN": str(suite.bin / "claude"),
            "REASON_NETWORK_OSASCRIPT_BIN": str(suite.bin / "osascript"),
            "REASON_NETWORK_NOTIFY-SEND_BIN": str(suite.bin / "notify-send"),
            "REASON_NETWORK_GH": str(suite.bin / "gh"),
            "E2E_COMMAND_LOG": str(self.root / "commands.jsonl"),
            "E2E_GH_VERSION": "v0.0.0", "DBUS_SESSION_BUS_ADDRESS": "test",
            "GIT_CONFIG_GLOBAL": os.devnull, "GIT_CONFIG_NOSYSTEM": "1",
        })
        if Path(binary).resolve() != BIN.resolve():
            # Older comparison binaries fetch a list even without a team; keep that request on loopback.
            # The current client no longer reads this removed override.
            self.env["REASON_NETWORK_RELAYS_URL"] = "http://127.0.0.1:9/none.json"
        self.config = self.state / "config.toml"
        # Rule-only checks use no picker; the model scenarios explicitly name
        # their own fake CLI. The generic fake codex takes `codex queue` only.
        no_picker = self.root / "no-picker"
        # What no session of tabgent takes waits in the inbox (the scenarios of the inbox use it); elsewhere a
        # session is started for it, by the fake claude (`new_session`).
        self.config.write_text(f'person = "{person}"\nreason = false\nlan = false\ntray = false\nauto_update = false\n'
                               f'\n[picker]\ncommand = "{no_picker.as_posix()}"\n'
                               f'\n[new_session]\noff = ["tabgent"]\n')
        # wired() caches this once. Only our later fake registry may be scanned;
        # writing the test MCP entry does not invoke a Claude process or setup.
        claude = Path(self.env["CLAUDE_CONFIG_DIR"])
        claude.mkdir(parents=True)
        (claude / ".claude.json").write_text(json.dumps({"mcpServers": {"reason-network": {
            "type": "stdio", "command": self.binary, "args": ["mcp"],
        }}}))
        self.p = None
        suite.peers.append(self)
        self.start()

    def start(self):
        self.p = subprocess.Popen([self.binary, "daemon"], env=self.env, cwd=self.root,
                                  stdin=subprocess.DEVNULL, stdout=self.log, stderr=self.log)
        self.children.append(self.p)

        def connect():
            expect(self.p.poll() is None, f"daemon exited: {self.logs()}")
            try:
                return Local(self)
            except (FileNotFoundError, ConnectionRefusedError):
                return None

        self.api = until(connect, lambda v: v is not None, "waiting for isolated daemon", 20)
        self.peerly = FakePeerly(self)

    def cli(self, *args):
        return subprocess.run([self.binary, *args], env=self.env, cwd=self.root,
                              capture_output=True, text=True, timeout=90)

    def folder(self, name):
        path = self.projects / name
        path.mkdir(exist_ok=True)
        return path

    def logs(self):
        return (self.root / "daemon.log").read_text(errors="replace")

    def commands(self):
        """What this machine ran outside itself, but for adding Claude Code's plugin (`plugin_commands`)."""
        return [c for c in self.all_commands() if c[:2] != ["claude", "plugin"]]

    def plugin_commands(self):
        return [c for c in self.all_commands() if c[:2] == ["claude", "plugin"]]

    def all_commands(self):
        path = self.root / "commands.jsonl"
        return [json.loads(line) for line in path.read_text().splitlines()] if path.exists() else []

    def banners(self):
        """The banners Peerly showed this machine's person so far, each "title body"."""
        return list(self.shown)

    def stop(self):
        if self.peerly:
            self.peerly.done.set()
            self.peerly = None
        for fixture in self.fixtures:
            fixture.close()
        self.fixtures.clear()
        for client in self.clients:
            client.close()
        self.clients.clear()
        for child in reversed(self.children):
            if child.poll() is None:
                child.terminate()
        for child in self.children:
            try:
                child.wait(5)
            except subprocess.TimeoutExpired:
                child.kill()
                child.wait(5)
        self.children.clear()

    def restart_after_membership(self):
        # CreateTeam/Join deliberately exit after saving membership. The service
        # manager normally restarts them; this test owns that lifecycle instead.
        self.p.wait(15)
        self.stop()
        self.start()


class Suite:
    def __init__(self, root, relay_bin=None):
        self.root, self.peers = root, []
        self.passed = self.failed = self.skipped = 0
        self.bin = root / "bin"
        self.bin.mkdir()
        # Absolute Python shebang: fake commands work even with a deliberately empty PATH.
        script = f'''#!{sys.executable}
import json, os, sys
from pathlib import Path
name = Path(sys.argv[0]).name
with open(os.environ["E2E_COMMAND_LOG"], "a") as log:
    log.write(json.dumps([name, *sys.argv[1:]]) + "\\n")
if name == "gh":
    if sys.argv[1:] == ["auth", "token", "--hostname", "github.com"]:
        print("gho_acceptance_not_a_real_token")
        sys.exit(0)
    if sys.argv[1:] == ["release", "view", "--repo", "maxgent-ai/reason", "--json", "tagName,isDraft,isPrerelease,assets"]:
        print(json.dumps({{"tagName": os.environ["E2E_GH_VERSION"], "isDraft": False,
                          "isPrerelease": os.environ.get("E2E_GH_PRERELEASE") == "1"}}))
        sys.exit(0)
    # The install script of the release, only where a test serves one (E2E_GH_INSTALL), and only that release's.
    script = os.environ.get("E2E_GH_INSTALL")
    if script and sys.argv[1:] == ["release", "download", os.environ["E2E_GH_VERSION"], "--repo", "maxgent-ai/reason",
                                   "--pattern", "install.sh", "--output", "-"]:
        sys.stdout.write(Path(script).read_text())
        sys.exit(0)
    sys.exit(91)  # Never download/install anything else, even if a regression asks.
if name == "codex":
    print("Queued message")
# Claude Code's plugin commands, as one that takes plugins answers them (the daemon adds Reason Network's once).
if name == "claude" and sys.argv[1:2] == ["plugin"]:
    print("[]" if sys.argv[2:3] == ["list"] else json.dumps({{"outcome": "ok"}}))
'''
        for name in ("open", "xdg-open", "osascript", "notify-send", "codex", "claude", "reason", "gh"):
            path = self.bin / name
            path.write_text(script)
            path.chmod(0o755)
        self.relay = Relay(relay_binary(relay_bin), root)
        self.relay.start()

    def case(self, name, fn, deps=()):
        pending = [dep for dep in deps if not READY[dep]]
        if pending:
            self.skip(name, "等 " + "/".join(pending) + " 合并")
            return
        try:
            fn()
        except Exception:
            self.failed += 1
            print(f"FAIL: {name}\n{traceback.format_exc()}", flush=True)
        else:
            self.passed += 1
            print(f"PASS: {name}", flush=True)

    def skip(self, name, reason):
        self.skipped += 1
        print(f"SKIP: {name} — {reason}", flush=True)

    def pair(self, old=None, suffix=None):
        suffix = suffix if suffix is not None else "-old" if old else ""
        a = Peer(self, ME, "laptop", suffix=suffix)
        b = Peer(self, FRIEND, "desktop", binary=old or BIN, suffix=suffix)
        endpoints = {p: p.cli("endpoint").stdout.strip() for p in (a, b)}
        expect(all(re.fullmatch(r"[0-9a-f]{64}", ep) for ep in endpoints.values()), endpoints)
        a.api.call("create_team", name="acceptance-" + uuid.uuid4().hex[:8], person=ME, relay=self.relay.url,
                   proof=proof("acceptance-me", ME, endpoints[a]))
        a.restart_after_membership()
        ticket = a.api.call("link")["url"]
        # Older official builds don't understand our debug trust key. They join unsigned,
        # as mixed_versions.py does; our new daemon still verifies the fresh test proof.
        b.api.call("join", ticket=ticket, person=FRIEND,
                   **({} if old else {"proof": proof("acceptance-friend", FRIEND, endpoints[b])}))
        b.restart_after_membership()
        for peer, other in ((a, b), (b, a)):
            until(lambda: peer.api.call("who"),
                  lambda v: any(m["person"] == other.person and m["online"]
                                and m["link"] in ("direct", "relay") for m in v["machines"]),
                  f"{peer.person} connected to isolated {other.person}")
        return a, b

    def close(self):
        for peer in reversed(self.peers):
            peer.stop()
            peer.log.close()
        self.relay.close()
        expect(all(p.p.poll() is not None for p in self.peers), "a test daemon survived cleanup")


def save(gui, path, name, **edits):
    # Without pick, or the new-session switch, an edit keeps the project's as it is.
    extra = {key: edits[key] for key in ("pick", "new_session", "new_session_agent") if key in edits}
    return gui.call("project_save", path=str(path), name=name, description="验收测试项目",
                    senders=edits.get("senders"), wake=edits.get("wake", True), **extra)


def new_session_section(text):
    """The `[new_session]` table and its subtables, and nothing else in the config file."""
    lines, out, on = text.splitlines(), [], False
    for line in lines:
        stripped = line.strip()
        if stripped.startswith("["):
            on = stripped == "[new_session]" or stripped.startswith("[new_session.")
        if on:
            out.append(line)
    return "\n".join(out)


def record(gui, message_id, direction):
    row = until(lambda: gui.record(message_id), lambda v: v is not None, "GUI history")
    expect(row["direction"] == direction, row)
    expect(row["timeline"] and all(t["at"] > 0 and t["evidence"] for t in row["timeline"]), row)
    expect(row["timeline"][-1]["status"] == row["status"], row)
    # Every step has a code the GUI words for people.
    expect(all(t["evidence_kind"] for t in row["timeline"]), row)
    return row


def exchange(a, b, ga, gb, receiver, sender, project=False, selection="only_session"):
    to = f"{ME}/warehouse" if project else receiver.address
    question = sender.send(to, "验收：warehouse 导入失败，请检查")
    qid = question["ids"][0]
    expect(question["recipients"][0].get("delivered_session") == receiver.address, question)
    received = receiver.receive(qid)
    expect(received["from"] == sender.address, received)
    answer = receiver.send(sender.address, "验收：已修复缺少的字段", reply_to=qid)
    aid = answer["ids"][0]
    expect(sender.receive(aid)["reply_to"] == qid, answer)
    for gui, directions in ((ga, ("incoming", "outgoing")), (gb, ("outgoing", "incoming"))):
        for mid, direction in zip((qid, aid), directions):
            record(gui, mid, direction)
        ids = {r["message"]["id"] for r in gui.call("message_thread", message_id=qid)}
        expect({qid, aid} <= ids, (qid, aid, ids))
    if project:
        row = record(ga, qid, "incoming")
        expect(row["delivered_session"] == receiver.address and row["selection_reason"], row)
        # The sender keeps the project it sent to; the session is that machine's to pick.
        sent = record(gb, qid, "outgoing")
        expect(sent["recipient"]["project"] == "warehouse" and sent["requested_recipient"] == to
               and sent["delivered_session"] == receiver.address, sent)
        if selection:
            expect(row["selection"] == selection, row)
    return qid, aid


def projects(a, b, ga, gb):
    for name in ("warehouse", "tabgent", "private"):
        a.folder(name)
    b.folder("spring")
    # Registration is a human GUI action, without an induced system confirmation.
    expect(not a.api.frame("register", session=dict(key="codex:private", agent="codex",
           cwd=str(a.projects / "private"), tier="pull", name="private-worker"))["ok"],
           "unregistered agent was admitted")
    for name in ("warehouse", "tabgent"):
        expect(save(ga, a.projects / name, name)["state"] == "added", name)
    save(gb, b.projects / "spring", "spring")
    rows = ga.call("projects", refresh_candidates=True)
    expect({p["name"] for p in rows["projects"]} == {"warehouse", "tabgent"}, rows)
    tabgent = lambda: next(p for p in ga.call("projects")["projects"] if p["name"] == "tabgent")
    save(ga, a.projects / "tabgent", "tabgent", senders=[FRIEND], wake=False, pick=False)
    p = tabgent()
    expect(p["senders"] == [FRIEND] and p["wake"] is False and p["pick"] is False and p["description"], p)
    save(ga, a.projects / "tabgent", "tabgent", senders=[FRIEND], wake=False)
    expect(tabgent()["pick"] is False, "an edit without pick changed it")
    ga.call("remove_project", project="tabgent")
    expect({p["name"] for p in ga.call("projects")["projects"]} == {"warehouse"}, "remove failed")
    expect(save(ga, a.projects / "tabgent", "tabgent", pick=False)["state"] == "added", "registering without pick")
    expect(tabgent()["pick"] is False, "a new project registered without pick picks")
    save(ga, a.projects / "tabgent", "tabgent", pick=True)
    expect(tabgent().get("pick", True) is True, "pick not turned back on")
    expect(not a.commands(), "GUI registration caused an unexpected system prompt")


def new_session_setting(a, ga):
    """The project page reads and writes `[new_session]`: off by name, and which agent, without a second store."""
    def project(name):
        return next(p for p in ga.call("projects")["projects"] if p["name"] == name)

    # No global agent: the page's default is Codex, then Claude.
    expect(ga.call("projects").get("new_session_default") == "auto", ga.call("projects"))
    # tabgent is in `off` so its messages wait in the inbox; the page must say so, and a later save must not clear it.
    tabgent = project("tabgent")
    expect(tabgent["new_session"] is False and tabgent["new_session_agent"] == "auto", tabgent)
    warehouse = project("warehouse")
    expect(warehouse["new_session"] is True and warehouse["new_session_agent"] == "auto", warehouse)
    path = a.folder("spawn-toggle")
    try:
        save(ga, path, "spawn-toggle")
        opened = project("spawn-toggle")
        expect(opened["new_session"] is True and opened["new_session_agent"] == "auto", opened)
        save(ga, path, "spawn-toggle", new_session=False, new_session_agent="codex")
        chosen = project("spawn-toggle")
        expect(chosen["new_session"] is False and chosen["new_session_agent"] == "codex", chosen)
        section = new_session_section(a.config.read_text())
        expect("tabgent" in section and "spawn-toggle" in section and "codex" in section, section)
        # An edit that doesn't mention the switch keeps it, including across a rename.
        save(ga, path, "spawn-toggle", wake=True)
        kept = project("spawn-toggle")
        expect(kept["new_session"] is False and kept["new_session_agent"] == "codex", kept)
        save(ga, path, "spawn-renamed")
        renamed = project("spawn-renamed")
        expect(renamed["new_session"] is False and renamed["new_session_agent"] == "codex", renamed)
        section = new_session_section(a.config.read_text())
        expect("spawn-renamed" in section and "spawn-toggle" not in section and "tabgent" in section, section)
        save(ga, path, "spawn-renamed", new_session=True, new_session_agent="claude")
        claude = project("spawn-renamed")
        expect(claude["new_session"] is True and claude["new_session_agent"] == "claude", claude)
        save(ga, path, "spawn-renamed", new_session=True, new_session_agent="auto")
        automatic = project("spawn-renamed")
        expect(automatic["new_session"] is True and automatic["new_session_agent"] == "auto", automatic)
        section = new_session_section(a.config.read_text())
        expect("spawn-renamed" not in section and "tabgent" in section, section)
        # A hand-written agents value the page shows as Claude stays when the select is not changed.
        # The page sends the switch and omits the agent; sending "auto" would delete `claude-code`.
        text = a.config.read_text().replace("[new_session]\n", '[new_session]\nagent = "claude"\n', 1)
        text += '\n[new_session.agents]\nspawn-renamed = "claude-code"\n'
        a.config.write_text(text)
        save(ga, path, "spawn-renamed", new_session=True)
        shown = project("spawn-renamed")
        expect(shown["new_session"] is True and shown["new_session_agent"] == "claude", shown)
        section = new_session_section(a.config.read_text())
        expect("claude-code" in section and "spawn-renamed" in section and 'agent = "claude"' in section, section)
        rows = ga.call("projects")
        expect(rows.get("new_session_default") == "claude", rows.get("new_session_default"))
        expect(project("warehouse")["new_session_agent"] == "auto", project("warehouse"))
        text = a.config.read_text().replace('agent = "claude"\n', "", 1)
        a.config.write_text(text)
        save(ga, path, "spawn-renamed", new_session=True, new_session_agent="auto")
        expect(project("spawn-renamed")["new_session_agent"] == "auto", project("spawn-renamed"))
        section = new_session_section(a.config.read_text())
        expect("claude-code" not in section and 'agent = "claude"' not in section and "tabgent" in section, section)
        expect(ga.call("projects").get("new_session_default") == "auto", "the global agent was left set")
        reply = ga.frame("project_save", path=str(path), name="spawn-renamed", description="验收测试项目",
                         senders=None, wake=True, new_session=True, new_session_agent="gpt")
        expect(not reply["ok"] and "Codex" in reply.get("error", ""), reply)
        expect(project("spawn-renamed")["new_session_agent"] == "auto", "an unknown agent was stored")
        expect(project("tabgent")["new_session"] is False, "another project's switch changed")
        ga.call("remove_project", project="spawn-renamed")
        expect("spawn-renamed" not in {p["name"] for p in ga.call("projects")["projects"]}, "remove failed")
        expect(project("tabgent")["new_session"] is False, "removing a project cleared tabgent")
    finally:
        # A failed assertion must not leave the project on the team for the later cases.
        registered = {p["name"] for p in ga.call("projects")["projects"]}
        for name in ("spawn-toggle", "spawn-renamed"):
            if name in registered:
                ga.call("remove_project", project=name)


def stale_form(a, ga):
    """A form loaded before its project changed on the command line is refused when saved, and takes nothing back."""
    def project(path):
        return next((p for p in ga.call("projects")["projects"] if p["path"] == path), None)

    folder = a.folder("fresh")
    try:
        save(ga, folder, "fresh")
        loaded = next(p for p in ga.call("projects")["projects"] if p["name"] == "fresh")
        expect(loaded.get("revision"), loaded)
        # Run as a person at a terminal runs it: under an agent (its AI_AGENT) the command line asks for approval.
        env = {k: v for k, v in a.env.items() if k != "AI_AGENT"}
        out = subprocess.run([a.binary, "project", "add", str(folder), "--name", "fresh-cli", "--desc", "命令行改的说明"],
                             env=env, cwd=a.root, capture_output=True, text=True, timeout=90)
        expect(out.returncode == 0 and "Updated fresh-cli" in out.stdout, out)
        # The form as it was loaded, with wake turned off on it, saved: refused, and nothing taken back.
        stale = dict(path=str(folder), name="fresh", description="验收测试项目", senders=None, wake=False)
        reply = ga.frame("project_save", revision=loaded["revision"], **stale)
        expect(not reply["ok"] and "刚在别处被改过" in reply.get("error", ""), reply)
        now = project(loaded["path"])
        expect(now["name"] == "fresh-cli" and now["description"] == "命令行改的说明" and now["wake"] is True, now)
        expect(now["revision"] != loaded["revision"], now)
        text = a.config.read_text()
        expect('name = "fresh-cli"' in text and 'name = "fresh"\n' not in text, text)
        # Saved from the form as it is now: written, and its next save goes from the revision it gets back.
        saved = ga.call("project_save", path=str(folder), name="fresh-cli", description=now["description"],
                        senders=None, wake=False, revision=now["revision"])
        expect(saved["project"]["wake"] is False and saved["revision"] == project(loaded["path"])["revision"], saved)
        again = ga.call("project_save", path=str(folder), name="fresh-cli", description="页面上再改",
                        senders=None, wake=False, revision=saved["revision"])
        expect(again["project"]["description"] == "页面上再改", again)
        # Removed elsewhere: a save from the form doesn't register it again.
        a.api.call("remove_project", project="fresh-cli")
        reply = ga.frame("project_save", revision=again["revision"], **dict(stale, name="fresh-cli"))
        expect(not reply["ok"] and "刚在别处取消注册" in reply.get("error", ""), reply)
        expect(project(loaded["path"]) is None, "a stale save registered the project again")
        status, js = ga.request("/projects.js")
        expect(status == 200 and "刚在别处" in js, "projects.js conflict handling missing")
    finally:
        registered = {p["name"] for p in ga.call("projects")["projects"]}
        for name in ("fresh", "fresh-cli"):
            if name in registered:
                ga.call("remove_project", project=name)


def listed_projects(a, b):
    with_mcp = Mcp(b, "spring")
    try:
        text = until(with_mcp.team, lambda t: "warehouse" in t and "tabgent" in t, "list_team projects")
        expect(re.search(r"\bwarehouse\s+project\b", text) and re.search(r"\btabgent\s+project\b", text), text)
        expect("warehouse-worker" not in text and "private" not in text and str(a.root) not in text, text)
        rows = b.api.call("who")["sessions"]
        remote = [r for r in rows if r["person"] == ME]
        expect({r["name"] for r in remote} == {"warehouse", "tabgent"}
               and all(r["agent"] == "project" for r in remote), remote)
    finally:
        with_mcp.close()


def person_cli(peer, *args):
    """The person's own CLI, from a plain terminal: never taken for an agent's shell (`AI_AGENT`)."""
    env = {k: v for k, v in peer.env.items() if k != "AI_AGENT"}
    return subprocess.run([peer.binary, *args], env=env, cwd=peer.root, capture_output=True, text=True, timeout=90)


def at_picks(peer, query):
    r = person_cli(peer, "at", "list", "--query", query)
    expect(r.returncode == 0, (r.stdout, r.stderr))
    return json.loads(r.stdout).get("picks", [])


def address_files(peer, project=None):
    """A project's address files (Codex's), or with none those in Claude Code's skills folder, by name."""
    folder = peer.projects / project / ".rn" if project else Path(peer.env["CLAUDE_CONFIG_DIR"]) / "skills/reason-network"
    return {unicodedata.normalize("NFC", p.name): p for p in folder.glob("*")} if folder.is_dir() else {}


def display_names(a, b, ga):
    """昵称：只有本人能设，随便起，可以和别人重名，但不能是队友的账号名，也不能有括号、@、/ 这类符号；随在线信息同步
    给队友，@ 搜索、list_team、Codex 地址文件都能用它找到，显示时总带着账号。@ 列表里每人一行（他的电脑整台），项目不列。"""
    # a's row on b's lists: a's computer as a whole, which takes messages so (Lead is on unless stopped).
    handle = ME
    # A teammate's account, or what would read as an account beside it: refused, saying why; nothing is written.
    for name, why in ((FRIEND, "账号名"), ("陈汉斌（chunlin）", "括号")):
        r = person_cli(a, "name", name)
        expect(r.returncode != 0 and why in r.stderr, (name, r.returncode, r.stdout, r.stderr))
    r = person_cli(a, "name")
    expect(r.returncode == 0 and "还没有设昵称" in r.stdout and "person_name" not in a.config.read_text(), r.stdout)
    # Set from the command line.
    r = person_cli(a, "name", "陈汉斌")
    expect(r.returncode == 0 and f"陈汉斌（{ME}）" in r.stdout, (r.stdout, r.stderr))
    expect('person_name = "陈汉斌"' in a.config.read_text() and "[[project]]" in a.config.read_text(), a.config.read_text())
    # The message window shows it and changes it, under the same rule: another's name is fine as a nickname (春林
    # may be the teammate's too), their account isn't.
    expect(ga.call("display_name") == {"person": ME, "name": "陈汉斌"}, ga.call("display_name"))
    refused = ga.frame("display_name", name=FRIEND)
    expect(not refused["ok"] and "账号名" in refused["error"], refused)
    expect(ga.call("display_name", name="春林")["name"] == "春林", "another's name, as a nickname")
    expect(ga.call("display_name", name="") == {"person": ME}, "cleared from the window")
    expect("person_name" not in a.config.read_text(), a.config.read_text())
    expect(ga.call("display_name", name="陈汉斌")["name"] == "陈汉斌", "set from the window")
    # The teammate's machine has it with a's presence: a's one row, found by it and its sound, shown beside the account;
    # never a's projects too. (The account sounds like it already: found by the name itself only once a's presence
    # says it.)
    def said(picks):
        return next((x for x in picks if x["handle"] == handle and x.get("device")
                     and x.get("person_name") == "陈汉斌"), None)
    pick = said(until(lambda: at_picks(b, "陈汉斌"), said, "teammate finds 陈汉斌"))
    expect(pick["description"].startswith(f"陈汉斌（{ME}） · 整台电脑"), pick)
    rows = [x for x in at_picks(b, "陈汉斌") if x["person"] == ME]
    expect(len(rows) == 1, ("one row for 陈汉斌", rows))
    for query in ("陈汉", "chenhanbin"):
        expect([x["handle"] for x in at_picks(b, query) if x["person"] == ME] == [handle], query)
    # (With offline machines too: a reconnect may be under way.)
    until(lambda: [r for r in b.api.call("who", all=True)["sessions"] if r["person"] == ME],
          lambda rows: rows and all(r.get("person_name") == "陈汉斌" for r in rows), "who has 陈汉斌")
    with_mcp = Mcp(b, "spring")
    try:
        text = with_mcp.team()
        expect(re.search(rf"陈汉斌（{ME}）( \(verified\))? · laptop", text), text)
    finally:
        with_mcp.close()
    # Codex's `@` and Claude Code's on the teammate's machine (each once it sends what names a file): the address
    # files are named with it too, and say whose they are.
    hooks = Path(b.env["CODEX_HOME"]) / "hooks.json"
    hooks.parent.mkdir(parents=True, exist_ok=True)
    hooks.write_text(json.dumps({"hooks": {"UserPromptSubmit": [{"hooks": [
        {"type": "command", "command": f"{b.binary} hook codex user-prompt-submit"}]}]}}))
    settings = Path(b.env["CLAUDE_CONFIG_DIR"]) / "settings.json"
    before = settings.read_text() if settings.exists() else None
    settings.write_text(json.dumps(dict(json.loads(before or "{}"),
                                        enabledPlugins={"reason-network@reason-network": True})))
    try:
        # One file for a, named as a is shown (`陈汉斌（chenhanbin1101）`); none for a's projects.
        named = f"陈汉斌（{ME}）"
        ours = lambda f: [n for n in f if ME in n]
        files = until(lambda: address_files(b, "spring"), lambda f: ours(f) == [named], "address file named 陈汉斌", 45)
        expect(f"陈汉斌（{ME}）" in files[named].read_text(), files[named].read_text())
        md = until(lambda: address_files(b), lambda f: ours(f) == [named + ".md"], "Claude's file named 陈汉斌", 45)
        expect(f"陈汉斌（{ME}）" in md[named + ".md"].read_text(), md[named + ".md"].read_text())
        # Taken out: the teammate's machine drops it, from search and the files' names (the account alone then).
        expect(person_cli(a, "name", "--clear").returncode == 0, "clear")
        until(lambda: at_picks(b, "陈汉斌"), lambda p: not said(p), "陈汉斌 gone")
        until(lambda: address_files(b, "spring"), lambda f: ours(f) == [handle], "file renamed back", 45)
        until(lambda: address_files(b), lambda f: ours(f) == [handle + ".md"], "Claude's back", 45)
    finally:
        hooks.unlink()
        if before is None:
            settings.unlink()
        else:
            settings.write_text(before)
    # Set again for the rest of the run: every later scenario goes on with a name as written.
    expect(person_cli(a, "name", "陈汉斌").returncode == 0, "set again")
    until(lambda: at_picks(b, "陈汉斌"), said, "陈汉斌 again")


def old_display_name(suite, old, suffix):
    """对方是旧版本：昵称照常保存、照常发出，旧版不出错，只是看不到读音对不上账号的昵称；项目照常列出，消息照常往来。"""
    for peer in suite.peers:
        peer.stop()
    a, b = suite.pair(old, suffix)
    try:
        ga = Gui(a)
        save(ga, a.folder("warehouse"), "warehouse")
        r = person_cli(a, "name", "陈汉斌")
        expect(r.returncode == 0 and f"陈汉斌（{ME}）" in r.stdout, (r.stdout, r.stderr))
        rows = until(lambda: b.api.call("who")["sessions"],
                     lambda v: any(r["person"] == ME and r["name"] == "warehouse" for r in v),
                     "old build lists the project")
        # An old build keeps a name only where it spells the handle exactly: this one it leaves out.
        expect(all(r.get("person_name") in (None, "陈汉斌") for r in rows if r["person"] == ME), rows)
        # A nickname reading as no account at all (any goes now): the old build never shows it, only the account.
        expect(person_cli(a, "name", "老陈").returncode == 0, "nickname set")
        time.sleep(3)
        rows = b.api.call("who")["sessions"]
        expect(all(r.get("person_name") != "老陈" for r in rows if r["person"] == ME), rows)
        listed = person_cli(b, "at", "list", "--query", "chenhanbin")
        if listed.returncode == 0:
            picks = json.loads(listed.stdout).get("picks", [])
            expect(any(p["handle"] == f"{ME}-warehouse" for p in picks), picks)
        # Still talking: a's machine sees b's online, and a terminal message from b reaches a's inbox.
        until(lambda: a.api.call("who"),
              lambda v: any(m["person"] == FRIEND and m["online"] for m in v["machines"]), "old build still online")
        sent = person_cli(b, "send", f"{ME}/warehouse", "旧版发给设了昵称的新版")
        expect(sent.returncode == 0, (sent.stdout, sent.stderr))
        until(lambda: ga.call("messages", filter={"direction": "incoming", "limit": 50}),
              lambda v: any(r["message"]["body"] == "旧版发给设了昵称的新版" for r in v), "message from the old build")
        expect(a.p.poll() is None and b.p.poll() is None, "a daemon exited")
    finally:
        a.stop()
        b.stop()


def gui_security(gui):
    status, value = gui.request("/api/session")
    expect(status == 200 and value["csrf"] == gui.csrf, value)
    for headers in ({"Host": "evil.example"}, {"Origin": "https://evil.example"}, {"X-CSRF-Token": "wrong"}):
        status, _ = gui.request("/api", dict(id=9, op="projects"), headers)
        expect(status == 403, (headers, status))
    status, value = gui.request("/projects")
    expect(status == 200 and "<title>Starling</title>" in value, "Starling project page unavailable")
    for legacy in ("/", "/app.js", "/style.css"):
        status, _ = gui.request(legacy)
        expect(status == 404, (legacy, status))


def filters(ga, gb, question):
    for gui, direction in ((ga, "incoming"), (gb, "outgoing")):
        row = record(gui, question, direction)
        f = dict(direction=direction, person=FRIEND, since=row["message"]["sent_at"],
                 until=row["message"]["sent_at"], limit=1, offset=0)
        expect([r["message"]["id"] for r in gui.call("messages", filter=f)] == [question], f)
        expect(gui.call("messages", filter={"person": "absent-person"}) == [], "person filter")
        expect(gui.call("messages", filter=dict(f, offset=1)) == [], "offset filter")
        expect(any(r["message"]["id"] == question for r in gui.call("messages", filter={"status": row["status"]})), row)


def inbox_fixture(a, ga, gb, receiver, sender):
    """Exercise all three GUI actions on actual, automatically routed arrivals."""
    ids = [sender.send(f"{ME}/tabgent", "GUI 收件箱操作 " + action)["ids"][0]
           for action in ("assign", "reply", "ignore")]
    for mid in ids:
        expect(record(ga, mid, "incoming")["status"] == "inbox", mid)
    expect({r["message"]["id"] for r in ga.call("messages", filter={"inbox": True})} >= set(ids), ids)
    assigned, replied, ignored = ids
    ga.call("inbox_assign", message_id=assigned, session=receiver.address)
    receiver.receive(assigned)
    row = record(ga, assigned, "incoming")
    expect(row["delivered_session"] == receiver.address and row["selection"] == "manual"
           and row["selection_reason"], row)
    expect(not ga.frame("inbox_assign", message_id=assigned, session=receiver.address)["ok"], "duplicate assignment")
    result = ga.call("inbox_reply", message_id=replied, body="本人直接回复验收")
    mid = result["ids"][0]
    message = sender.receive(mid)
    expect(message["from"] == f"{ME}/terminal" and message["reply_to"] == replied, message)
    expect(record(ga, replied, "incoming")["status"] == "replied", replied)
    expect({replied, mid} <= {r["message"]["id"] for r in ga.call("message_thread", message_id=replied)}, result)
    # The sender's machine threads the person's own answer too, and its question is answered.
    expect(record(gb, mid, "incoming")["root_id"] == replied, mid)
    expect(until(lambda: record(gb, replied, "outgoing")["status"], lambda v: v == "replied",
                 "sender's question marked replied") == "replied", replied)
    expect({replied, mid} <= {r["message"]["id"] for r in gb.call("message_thread", message_id=mid)}, mid)
    before = record(ga, ignored, "incoming")
    ga.call("inbox_ignore", message_id=ignored)
    after = record(ga, ignored, "incoming")
    expect(after["status"] == "ignored" and after["message"] == before["message"]
           and after["delivered_session"] is None, after)
    expect(not ga.frame("inbox_reply", message_id=ignored, body="too late")["ok"], "ignored message reprocessed")


def multiple(a, ga, gb, receiver, sender):
    agents = [Agent(a, "warehouse", "warehouse-worker-" + str(i)) for i in (2, 3)]
    # Multiple sessions require a choice when the sender supplies no reply link.
    newcomer = Agent(sender.peer, "spring", "new-sender")
    try:
        result = newcomer.send(f"{ME}/warehouse", "三个会话，请本人选择")
        mid = result["ids"][0]
        expect(result["recipients"][0]["state"] == "inbox"
               and "3 sessions of warehouse" in result["recipients"][0]["note"], result)
        row = record(ga, mid, "incoming")
        expect(row["status"] == "inbox" and row["delivered_session"] is None
               and row["selection"] == "inbox" and "3 sessions" in row["selection_reason"]
               and row["route_reason_code"] == "no_picker" and row["route_reason_args"]["n"] == "3", row)
        expect(mid in {r["message"]["id"] for r in ga.call("messages", filter={"inbox": True})}, row)
        expect(record(gb, mid, "outgoing")["status"] == "inbox", mid)
        expect(mid not in {r["message"]["id"] for r in gb.call("messages", filter={"inbox": True})}, mid)
        for agent in [receiver, *agents]:
            expect(not any(m["id"] == mid for m in agent.call("inbox", key=agent.key, peek=True)["messages"]), row)
        ga.call("inbox_assign", message_id=mid, session=agents[1].address)
        expect(agents[1].receive(mid)["body"] == "三个会话，请本人选择", mid)
        row = record(ga, mid, "incoming")
        expect(row["selection"] == "manual" and row["selection_reason"] and row["route_reason_code"] == "manual"
               and row["delivered_session"] == agents[1].address, row)
    finally:
        newcomer.close()
        for agent in agents:
            agent.close()


def model_routes(suite, a, ga, gb, sender):
    path = a.folder("model-routing")
    save(ga, path, "model-routing")
    original = a.config.read_text()
    agents = [Agent(a, "model-routing", "model-worker-" + str(i)) for i in range(3)]
    fake, policy, released, log = [a.root / n for n in ("fake-picker", "pick.json", "pick-go", "picks.jsonl")]
    # Leave time for fixture startup and the routing-state checks on a busy host.
    pick_timeout = 30
    reason = "正在处理导入任务，能核对缺少的字段。"
    fake.write_text(f'''#!{sys.executable}
import json, os, sys, time
from pathlib import Path
if sys.argv[1:] == ["--version"]:
    print("codex-cli 0.0.0-e2e")
    sys.exit(0)
policy = json.loads(Path({str(policy)!r}).read_text())
prompt = sys.stdin.read()
with Path({str(log)!r}).open("a") as out:
    out.write(json.dumps(dict(pid=os.getpid(), cwd=os.getcwd(), prompt=prompt,
                             picking=os.environ.get("REASON_NETWORK_PICKING"), args=sys.argv[1:])) + "\\n")
while not Path({str(released)!r}).exists():
    time.sleep(0.02)
Path(sys.argv[sys.argv.index("-o") + 1]).write_text(json.dumps(policy))
''')
    fake.chmod(0o755)

    def configure(mode):
        text = re.sub(r"(?ms)^\[picker\]\n.*?(?=^\[|\Z)", "", original)
        def project(match):
            block = match[0]
            if 'name = "model-routing"' in block:
                block = re.sub(r"(?m)^pick = .*\n", "", block)
                block += "pick = " + ("false" if mode == "disabled" else "true") + "\n\n"
            return block
        text = re.sub(r"(?ms)^\[\[project\]\]\n.*?(?=^\[|\Z)", project, text)
        if mode != "missing":
            text += f'\n[picker]\ncli = "codex"\ncommand = {json.dumps(str(fake))}\nmodel = "e2e-picker"\ntimeout_secs = {pick_timeout}\n'
        a.config.write_text(text)
        # GUI saves preserve pick and immediately reload this isolated config.
        save(ga, path, "model-routing")
        project = next(p for p in ga.call("projects")["projects"] if p["name"] == "model-routing")
        expect(project.get("pick", True) == (mode != "disabled"), project)

    def calls():
        return [json.loads(line) for line in log.read_text().splitlines()] if log.exists() else []

    def run(mode):
        moved = []
        try:
            if mode == "missing":
                # Both overrides now name absent test files, so find_bin returns
                # None immediately, without looking in the host's install paths.
                for name in ("codex", "claude"):
                    source = suite.bin / name
                    target = suite.bin / (name + ".away")
                    source.rename(target)
                    moved.append((source, target))
            configure(mode)
            released.unlink(missing_ok=True)
            policy.write_text(json.dumps(dict(session=agents[1].address,
                                             confidence="low" if mode == "low" else "high", reason=reason)))
            before = len(calls())
            body = "模型挑选验收 " + mode + " " + uuid.uuid4().hex
            result = sender.send(f"{ME}/model-routing", body)
            mid = result["ids"][0]
            if mode in ("high", "low", "timeout"):
                expect(result["recipients"][0]["state"] == "received", result)
                invocation = until(calls, lambda v: len(v) > before, "fake picker started")[-1]
                expect(invocation["picking"] == "1" and invocation["args"][0] == "exec"
                       and body in invocation["prompt"]
                       and all(agent.address in invocation["prompt"] for agent in agents), invocation)
                expect(record(ga, mid, "incoming")["status"] == "routing", mid)
                if mode != "timeout":
                    released.touch()
            wanted = "model" if mode == "high" else "inbox"
            row = until(lambda: ga.record(mid), lambda r: r and r["selection"] == wanted,
                        "model route finished", pick_timeout + 30)
            code = {"high": "model_picked", "low": "model_unsure", "timeout": "model_timeout",
                    "missing": "no_picker", "disabled": "pick_off"}[mode]
            expect(row["route_reason_code"] == code, row)
            if mode == "high":
                expect(row["selection_reason"] == f"picked by codex (e2e-picker), confidence high: {reason}"
                       and row["route_reason_args"] == dict(cli="codex", model="e2e-picker", confidence="high",
                                                            reason=reason, bin=str(fake), install="by itself",
                                                            version="codex-cli 0.0.0-e2e")
                       and row["delivered_session"] == agents[1].address, row)
                expect(agents[1].receive(mid)["body"] == body, row)
            else:
                why = {"low": f"it wasn't sure ({reason})", "timeout": f"no answer within {pick_timeout}s",
                       "missing": "neither the codex nor the claude CLI is installed here",
                       "disabled": "automatic picking is turned off for model-routing (pick = false)"}[mode]
                expect(row["status"] == "inbox" and row["delivered_session"] is None
                       and why in row["selection_reason"] and why in row["timeline"][-1]["evidence"]
                       and row["timeline"][-1]["evidence_kind"] == code, row)
                expect(mid in {r["message"]["id"] for r in ga.call("messages", filter={"inbox": True})}, row)
            for agent in agents:
                expect(not any(m["id"] == mid for m in agent.call("inbox", key=agent.key, peek=True)["messages"]), row)
            expect(record(gb, mid, "outgoing")["message"]["body"] == body, result)
            if mode in ("missing", "disabled"):
                expect(len(calls()) == before, "picker ran when it should have been bypassed")
            else:
                until(lambda: Path(invocation["cwd"]).exists(), lambda exists: not exists, "picker scratch removed")
                def alive():
                    try:
                        os.kill(invocation["pid"], 0)
                        return True
                    except ProcessLookupError:
                        return False
                until(alive, lambda running: not running, "fake picker stopped")
        finally:
            released.touch()
            for source, target in moved:
                target.rename(source)

    try:
        until(lambda: sender.peer.api.call("who"),
              lambda v: any(r["person"] == ME and r["name"] == "model-routing" and r.get("sessions") == 3
                            for r in v["sessions"]), "model project presence")
        for mode, label in (("high", "假 Codex 选中会话，双端记录及 GUI 原样理由"),
                            ("low", "把握低"), ("timeout", "超时"),
                            ("missing", "没有 CLI"), ("disabled", "项目 pick = false")):
            suite.case("场景 3 第三阶段：" + label, lambda m=mode: run(m))
    finally:
        for agent in agents:
            agent.close()
        a.config.write_text(original)
        ga.call("remove_project", project="model-routing")


def no_session(a, ga, sender, gb=None):
    before = len(a.banners())
    body = "tabgent 没有会话，也要先收下 " + uuid.uuid4().hex[:8]
    started = time.monotonic()
    result = sender.send(f"{ME}/tabgent", body)
    expect(time.monotonic() - started < 10, result)
    expect(any(r["state"] == "inbox" and "inbox" in r["note"] for r in result["recipients"]), result)
    row = record(ga, result["ids"][0], "incoming")
    expect(row["status"] == "inbox" and row["delivered_session"] is None
           and row["selection"] == "inbox" and row["selection_reason"]
           and row["route_reason_code"] == "no_session" and row["route_reason_args"] == {"project": "tabgent"}, row)
    if gb:
        expect(record(gb, result["ids"][0], "outgoing")["status"] == "inbox", result)
        expect(result["ids"][0] not in {r["message"]["id"] for r in gb.call("messages", filter={"inbox": True})}, result)
    return before, body


def new_session(a, ga, gb, sender):
    """No session of the project open: one is started for the message (the fake claude, as `claude -p`, named for the
    project and the end of its id), the ledger says so on both machines, and the person is told; the sender's
    follow-up, naming what it adds to, resumes that session."""
    path = a.folder("fresh")
    save(ga, path, "fresh")
    try:
        until(lambda: sender.peer.api.call("who"),
              lambda v: any(r["person"] == ME and r["name"] == "fresh" for r in v["sessions"]), "fresh project presence")
        before, seen = len(a.commands()), len(a.banners())
        result = sender.send(f"{ME}/fresh", "没有会话的项目，新开一个处理 " + uuid.uuid4().hex[:8])
        mid = result["ids"][0]
        expect(result["recipients"][0]["state"] == "received"
               and "a new Claude Code session is started for it" in result["recipients"][0]["note"], result)
        row = until(lambda: record(ga, mid, "incoming"),
                    lambda v: v.get("selection") == "new_session" and v.get("delivered_session"),
                    "new session recorded")
        name = row["delivered_session"].split("/", 1)[1]
        expect(re.fullmatch(r"fresh-claude-[0-9a-f]{6}", name) and row["selection"] == "new_session"
               and row["delivery_method"] == "new_session" and row["route_reason_code"] == "new_session"
               and row["route_reason_args"].get("because") == "no_session", row)
        runs = until(lambda: [c for c in a.commands()[before:] if c[:2] == ["claude", "-p"]], bool, "claude -p")
        expect(runs[0][2] == "--session-id" and runs[0][3].endswith(name[-6:])
               and runs[0][4:] == ["--name", name, "--output-format", "json"], runs)
        sent = record(gb, mid, "outgoing")
        expect("started_session" not in sent and "claude --resume" not in json.dumps(sent), sent)
        until(a.banners, lambda v: any(f"took {FRIEND}'s message: fresh" in b for b in v[seen:]),
              "new session banner")
        expect(record(gb, mid, "outgoing")["status"] != "inbox", mid)
        more = sender.send(f"{ME}/fresh", "补充：就在 fresh 里查", reply_to=mid)["ids"][0]
        row = until(lambda: record(ga, more, "incoming"),
                    lambda v: v.get("delivery_method") == "resumed_session",
                    "the follow-up placed")
        expect(row["delivered_session"] == f"{ME}/{name}" and row["route_reason_code"] == "new_session_thread"
               and row["delivery_method"] == "resumed_session", row)
        until(a.commands, lambda v: any(c[:4] == ["claude", "-p", "--resume", runs[0][3]] for c in v[before:]),
              "the started session resumed")
    finally:
        ga.call("remove_project", project="fresh")


def inbox_notification(a, receipt):
    before, body = receipt
    until(a.banners, lambda v: any(body in b for b in v[before:]), "inbox banner")


def sending_permissions(a, b, ga, gb, receiver, sender):
    path = a.folder("permissions")
    save(ga, path, "permissions", senders=["someone-else"])
    worker = Agent(a, "permissions", "permissions-worker")
    try:
        until(lambda: b.api.call("who"),
              lambda v: any(r["person"] == ME and r["name"] == "permissions" and r.get("sessions") == 1
                            for r in v["sessions"]), "permission project presence")

        def refused(to, reason):
            reply = sender.frame("send", **{"from": sender.key, "to": to, "body": "项目权限拒收验收"})
            expect(reply["ok"], reply)  # It reached the peer; local name rejection is insufficient.
            result = reply["result"]
            expect(len(result["ids"]) == 1 and result["recipients"][0]["state"] == "refused"
                   and reason in result["recipients"][0]["note"], result)
            mid = result["ids"][0]
            row = record(ga, mid, "incoming")
            expect(row["status"] == "rejected" and row["delivered_session"] is None
                   and reason in row["timeline"][-1]["evidence"], row)
            expect(record(gb, mid, "outgoing")["status"] == "rejected", mid)
            expect(not any(m["id"] == mid for m in worker.call("inbox", key=worker.key, peek=True)["messages"]), row)

        for target in (f"{ME}/permissions", worker.address):
            refused(target, "takes messages only from someone-else")
        save(ga, path, "permissions", senders=[])
        refused(f"{ME}/permissions", "takes no messages from teammates")
        for allowed in ([FRIEND], None):
            save(ga, path, "permissions", senders=allowed)
            mid = sender.send(f"{ME}/permissions", "允许的同事能发进来")["ids"][0]
            worker.receive(mid)
            expect(record(ga, mid, "incoming")["delivered_session"] == worker.address, mid)

        save(ga, path, "permissions", senders=[])
        own = receiver.send(f"{ME}/permissions", "本人不受同事名单限制")["ids"][0]
        worker.receive(own)
        question = worker.send(sender.address, "即使禁止同事主动发信，也要能收到我问的问题的回答")["ids"][0]
        sender.receive(question)
        refused(f"{ME}/permissions", "takes no messages from teammates")
        mid = sender.send(f"{ME}/permissions", "回答你刚才的问题", reply_to=question)["ids"][0]
        expect(worker.receive(mid)["reply_to"] == question, mid)
        row = record(ga, mid, "incoming")
        expect(row["selection"] == "reply" and row["delivered_session"] == worker.address
               and question in row["selection_reason"], row)
    finally:
        worker.close()
        ga.call("remove_project", project="permissions")


def waking_permissions(a, b, ga, receiver, sender):
    # Cursor's tool hook interrupts a turn; its stop hook is a natural pause.
    # Observe what those hooks actually give it, not the record's original wake flag.
    path = a.folder("wake-policy")
    save(ga, path, "wake-policy", wake=False)
    worker = Agent(a, "wake-policy", "wake-policy-worker", agent="cursor")
    other = None
    try:
        until(lambda: b.api.call("who"),
              lambda v: any(r["person"] == ME and r["name"] == "wake-policy" and r.get("sessions") == 1
                            for r in v["sessions"]), "wake project presence")
        result = sender.send(f"{ME}/wake-policy", "同事不能唤醒，等会话停顿再读")
        mid = result["ids"][0]
        expect("queued as FYI" in result["recipients"][0]["note"], result)
        expect(mid not in worker.hook("tool")["ids"], "teammate interrupted despite wake=false")
        expect(any(m["id"] == mid for m in worker.call("inbox", key=worker.key, peek=True)["messages"]), mid)
        # The probe claims it; release that claim before checking delivery through the stop hook.
        worker.call("stop_waiting", key=worker.key)
        expect(record(ga, mid, "incoming")["message"]["wake"] is True, "sender's flag was overwritten")
        worker.shown_by_hook(mid, "stop")

        save(ga, path, "wake-policy", wake=True)
        mid = sender.send(f"{ME}/wake-policy", "允许同事唤醒")["ids"][0]
        worker.shown_by_hook(mid, "tool")
        save(ga, path, "wake-policy", wake=False)
        mid = receiver.send(f"{ME}/wake-policy", "本人仍可唤醒")["ids"][0]
        worker.shown_by_hook(mid, "tool")

        mid = receiver.send(f"{ME}/wake-policy", "本人明确 FYI 也不唤醒", wake=False)["ids"][0]
        expect(mid not in worker.hook("tool")["ids"], "explicit FYI interrupted the session")
        worker.shown_by_hook(mid, "stop")

        other = Agent(a, "wake-policy", "wake-policy-second", agent="cursor")
        result = sender.send(f"{ME}/wake-policy", "本人在收件箱里交给会话，应照常唤醒")
        mid = result["ids"][0]
        expect(result["recipients"][0]["state"] == "inbox", result)
        expect(mid not in worker.hook("tool")["ids"] and mid not in other.hook("tool")["ids"], mid)
        ga.call("inbox_assign", message_id=mid, session=worker.address)
        worker.shown_by_hook(mid, "tool")
        expect(mid not in other.hook("tool")["ids"], "manual assignment reached another session")
        row = record(ga, mid, "incoming")
        expect(row["selection"] == "manual" and row["delivered_session"] == worker.address
               and row["status"] == "handed_to_session", row)
    finally:
        if other:
            other.close()
        worker.close()
        ga.call("remove_project", project="wake-policy")


def bad_addresses(sender):
    for name in ("never-registered", "old-session-does-not-exist"):
        start = time.monotonic()
        reply = sender.frame("send", **{"from": sender.key, "to": f"{ME}/{name}", "body": "错误地址"})
        text = json.dumps(reply, ensure_ascii=False)
        expect(not reply["ok"] or all(r["state"] == "refused" for r in reply["result"]["recipients"]), reply)
        expect("warehouse" in text and "tabgent" in text and time.monotonic() - start < 10, reply)


def old_unknown_address(a, b, ga, sender):
    # Official 0.12.3 rejects an unknown name locally, before any wire message.
    # Its fixed error points at list_team/who instead of listing projects. The
    # receiving daemon cannot change that text; verify the directory it names.
    listed_projects(a, b)
    for name in ("never-registered", "old-session-does-not-exist"):
        body = "官方旧版本地拒绝 " + uuid.uuid4().hex
        reply = sender.frame("send", **{"from": sender.key, "to": f"{ME}/{name}", "body": body})
        expect(not reply["ok"] and "no session called" in reply.get("error", "")
               and ("list_team" in reply["error"] or "who" in reply["error"]), reply)
        expect(not any(r["message"]["body"] == body for r in ga.call("messages")), "local rejection reached peer")
    print("KNOWN LIMIT: 官方 0.12.3 在本地拒绝未知名字并提示 list_team/who；该目录已验证包含 warehouse/tabgent", flush=True)


def old_stale_address(a, b, ga, sender):
    """Hold an old-client send after it resolved the target, then unregister it.

    Its outbox write holds the daemon's inner lock. A temporary SQLite writer
    lock gates that write; a blocked local Unread request confirms the send is
    in progress. The peer can then remove the project before we release the
    write and let the actual wire message go, without a presence-update race.
    """
    save(ga, a.folder("retired"), "retired")
    stale = Agent(a, "retired", "retired-receiver")
    greeting = stale.send(sender.address, "这个会话稍后退出网络")["ids"][0]
    sender.receive(greeting)  # The old client has actually corresponded with it.
    pending = {}
    body = "旧版误投到未注册项目的旧会话 " + uuid.uuid4().hex

    def send():
        try:
            pending["reply"] = sender.frame("send", **{"from": sender.key, "to": stale.address, "body": body})
        except Exception as error:
            pending["error"] = repr(error)

    thread = threading.Thread(target=send, daemon=True)
    try:
        with sqlite3.connect(b.state / "network.db", timeout=2) as gate:
            gate.execute("BEGIN IMMEDIATE")
            thread.start()
            probe = Local(b)
            probe.sock.settimeout(0.25)
            blocked = False
            try:
                end = time.monotonic() + 2
                while time.monotonic() < end and not pending:
                    try:
                        probe.call("unread", key=sender.key)
                    except socket.timeout:
                        blocked = True
                        break
                    time.sleep(0.01)
            finally:
                probe.close()
            expect(blocked and not pending, f"old send did not reach the outbox gate: {pending}")
            ga.call("remove_project", project="retired")
            expect({p["name"] for p in ga.call("projects")["projects"]} == {"warehouse", "tabgent"},
                   "retired still registered")
            gate.commit()
        thread.join(10)
        expect(not thread.is_alive() and "error" not in pending, pending)
        reply = pending.get("reply", {})
        expect(reply.get("ok"), reply)
        result = reply["result"]
        expect(len(result["ids"]) == 1 and len(result["recipients"]) == 1
               and result["recipients"][0]["state"] == "refused", result)
        note = result["recipients"][0]["note"]
        expect("warehouse" in note and "tabgent" in note, result)
        row = record(ga, result["ids"][0], "incoming")
        expect(row["status"] == "rejected" and row["message"]["body"] == body
               and row["requested_recipient"] == stale.address and row["delivered_session"] is None, row)
        expect("handed_to_session" not in [s["status"] for s in row["timeline"]], row)
        expect("warehouse" in row["timeline"][-1]["evidence"]
               and "tabgent" in row["timeline"][-1]["evidence"], row)
    finally:
        if thread.is_alive():
            sender.sock.shutdown(socket.SHUT_RDWR)
            thread.join(5)


def follow_up(a, ga, receiver, sender):
    gb = Gui(sender.peer)
    _, answer = exchange(a, sender.peer, ga, gb, receiver, sender, project=True, selection=None)
    other = Agent(a, "warehouse", "warehouse-second")
    try:
        result = sender.send(f"{ME}/warehouse", "新的任务：请检查另一批导入")
        mid = result["ids"][0]
        expect(result["recipients"][0]["state"] == "inbox", result)
        row = record(ga, mid, "incoming")
        expect(row["message"]["reply_to"] is None and row["status"] == "inbox"
               and row["delivered_session"] is None and row["selection"] == "inbox", row)
        sent = record(gb, mid, "outgoing")
        expect(sent["message"]["reply_to"] is None, sent)
        for agent in (receiver, other):
            expect(not any(m["id"] == mid for m in agent.call("inbox", key=agent.key, peek=True)["messages"]), row)
        result = sender.send(f"{ME}/warehouse", "追问：下一批也可以吗？", reply_to=answer)
        mid = result["ids"][0]
        expect(receiver.receive(mid)["reply_to"] == answer, result)
        row = record(ga, mid, "incoming")
        expect(row["selection"] == "reply" and row["delivered_session"] == receiver.address
               and answer in row["selection_reason"], row)
        expect(not any(m["id"] == mid for m in other.call("inbox", key=other.key, peek=True)["messages"]), row)
    finally:
        other.close()


def seen_by_model(a, ga, receiver, sender):
    transcript = a.home / ".codex" / "fake-rollout.jsonl"
    transcript.parent.mkdir(parents=True, exist_ok=True)
    transcript.write_text("")
    receiver.call("hook", agent="codex", event="doing", session_id=receiver.session_id,
                  cwd=str(receiver.cwd), mail=False, transcript=str(transcript))
    mid = sender.send(receiver.address, "仅交给会话，还没看到")["ids"][0]
    receiver.receive(mid)
    row = record(ga, mid, "incoming")
    expect(row["status"] == "handed_to_session"
           and all(t["status"] != "seen_by_model" for t in row["timeline"]), row)
    with transcript.open("a") as out:
        out.write(json.dumps({"type": "response_item", "payload": {"type": "message", "role": "user",
                  "content": [{"type": "input_text", "text": mid}]}}) + "\n")
    # In Codex's file, but its model hasn't gone on from it (`codex exec` exiting aborts such a turn unseen): two looks.
    time.sleep(4.5)
    row = record(ga, mid, "incoming")
    expect(row["status"] == "handed_to_session", row)
    with transcript.open("a") as out:
        out.write(json.dumps({"type": "response_item", "payload": {"type": "function_call", "name": "shell"}}) + "\n")
    row = until(lambda: ga.record(mid), lambda v: v["status"] == "seen_by_model", "transcript evidence")
    expect(str(transcript) in row["timeline"][-1]["evidence"], row)


def sender_progress(a, ga, gb, receiver, sender):
    """The sender's machine hears how its message gets on: delivered but unread, with what to expect, then read."""
    transcript = a.home / ".codex" / "progress-rollout.jsonl"
    transcript.parent.mkdir(parents=True, exist_ok=True)
    transcript.write_text("")
    receiver.call("hook", agent="codex", event="doing", session_id=receiver.session_id,
                  cwd=str(receiver.cwd), mail=False, transcript=str(transcript))
    sent = sender.send(receiver.address, "发件方要看到已送达未读，再到已读")
    mid = sent["ids"][0]
    expects = ("woken", "after_turn", "next_activity", "person")
    expect(sent["recipients"][0].get("expect") in expects
           and sent["recipients"][0].get("delivered_session") == receiver.address, sent)
    receiver.receive(mid)
    # Handed over there: the sender's record says delivered, unread, and what to expect.
    row = until(lambda: gb.record(mid), lambda v: v and v["status"] == "handed_to_session", "delivered on the sender")
    expect(row["direction"] == "outgoing" and row["stage"] == "delivered" and row.get("expect") in expects, row)
    expect(row["reports"] is True and row["timeline"][-1]["evidence_kind"] == "peer_handed"
           and row["delivered_session"] == receiver.address, row)
    with transcript.open("a") as out:
        out.write(json.dumps({"type": "response_item", "payload": {"type": "message", "role": "user",
                  "content": [{"type": "input_text", "text": mid}]}}) + "\n")
        out.write(json.dumps({"type": "response_item", "payload": {"type": "function_call", "name": "shell"}}) + "\n")
    until(lambda: ga.record(mid), lambda v: v["status"] == "seen_by_model", "transcript evidence")
    # Read there: read here, as the GUI and the session that sent it see it.
    row = until(lambda: gb.record(mid), lambda v: v["stage"] == "read", "read on the sender")
    expect(row["timeline"][-1]["evidence_kind"] == "peer_seen", row)
    listed = sender.call("sent", **{"from": sender.key, "message_id": mid})
    expect(len(listed) == 1 and listed[0]["stage"] == "read", listed)


def listen_read(a, ga, gb, sender):
    """A `listen` mailbox reads what it prints: the sender hears its message was read, not that it waits."""
    path = a.folder("mailbox")
    save(ga, path, "mailbox")

    def listen(wait):
        return subprocess.run([a.binary, "listen", "--as", "acceptance-mailbox", "--wait", str(wait)], env=a.env,
                              cwd=path, capture_output=True, text=True, timeout=90)

    first = listen(0)
    expect(first.returncode == 0 and f"{ME}/acceptance-mailbox" in first.stdout, first)
    body = "验收：listen 打印出来就算已读"
    # The sender's machine knows the mailbox once the receiving machine's presence names it.
    sent = until(lambda: sender.frame("send", **{"from": sender.key, "to": f"{ME}/acceptance-mailbox", "body": body}),
                 lambda v: v.get("ok"), "the mailbox known to the sender")["result"]
    mid = sent["ids"][0]
    printed = listen(20)
    expect(printed.returncode == 0 and body in printed.stdout, printed)
    row = until(lambda: ga.record(mid), lambda v: v and v["status"] == "seen_by_model", "read where it was printed")
    expect(row["timeline"][-1]["evidence_kind"] == "read_by_listen", row)
    row = until(lambda: gb.record(mid), lambda v: v and v["stage"] == "read", "read on the sender")
    expect(row["timeline"][-1]["evidence_kind"] == "peer_seen", row)
    listed = sender.call("sent", **{"from": sender.key, "message_id": mid})
    expect(len(listed) == 1 and listed[0]["stage"] == "read", listed)


def held_expired(a, ga, gb, sender):
    host = Claude(a)
    try:
        until(lambda: a.api.call("who"),
              lambda v: any(s["address"] == host.address and s["tier"] == "push" for s in v["sessions"]),
              "fake Claude registered without an MCP connection")
        # Presence must reach the sender before using the new session address.
        until(lambda: sender.peer.api.call("who"),
              lambda v: any(s["person"] == ME and s["name"] == "warehouse" and s.get("sessions") == 2
                            for s in v["sessions"]), "project presence includes the fake Claude session")
        before_a, before_b = len(a.banners()), len(sender.peer.banners())
        result = sender.send(host.address, "验收：批准前不要把这条消息交给模型")
        mid = result["ids"][0]
        expect(any("held by Claude Code" in r["note"] and "1 minute" in r["note"]
                   for r in result["recipients"]), result)
        until(lambda: host.messages, lambda v: any(mid in m["message"]["content"] for m in v),
              "daemon wrote to the fake host socket")
        held = until(lambda: ga.record(mid), lambda v: v and v["status"] == "held_by_host", "held status")
        expect(held["delivery_method"] == "daemon_direct", held)
        states = [s["status"] for s in held["timeline"]]
        expect("handed_to_session" in states and "seen_by_model" not in states, states)
        expect(states.index("handed_to_session") < states.index("held_by_host"), states)
        until(a.banners, lambda v: any("去 CC 批准" in b and f"在 {host.name} 里" in b for b in v[before_a:]),
              "held banner to recipient")
        since = next(s["at"] for s in held["timeline"] if s["status"] == "held_by_host")
        print("WAIT: Claude 假会话被扣下，等待真实 60 秒期限及 15 秒宽限期", flush=True)

        def current():
            row = ga.record(mid)
            expect("seen_by_model" not in [s["status"] for s in row["timeline"]], row)
            if int(time.time() * 1000) < since + 75_000:
                expect(row["status"] == "held_by_host", "expired before the deadline and grace: " + repr(row))
            return row

        expired = until(current, lambda v: v["status"] == "expired", "held message expiry", 100)
        expect(mid not in host.transcript.read_text(), "fake host recorded an unapproved message")
        evidence = expired["timeline"][-1]["evidence"]
        expect(str(host.transcript) in evidence and "read through" in evidence, evidence)

        def notices():
            return [r for r in gb.call("message_thread", message_id=mid)
                    if r["direction"] == "incoming" and r["message"]["reply_to"] == mid
                    and r["message"]["body"].startswith("Reason Network: ")]

        notice = until(notices, lambda v: len(v) == 1, "sender's machine kept the expiry notice")[0]
        nid = notice["message"]["id"]
        msg = notice["message"]
        expect(msg["from"] == host.address and msg["to"] == sender.address
               and msg["reply_to"] == mid and msg["wake"] and mid in msg["body"] and "expired" in msg["body"], msg)
        # A notice, its person's: not in the sending session's mailbox (its model never gets it), and no answer to
        # what it is about, whose timeline says what it said.
        inbox = sender.call("inbox", key=sender.key, peek=True)
        expect(all(m["id"] != nid for m in inbox["messages"]), inbox)
        sent = gb.record(mid)
        expect("replied" not in [s["status"] for s in sent["timeline"]]
               and any(s["evidence_kind"] == "peer_notice" for s in sent["timeline"]), sent)
        for gui, direction in ((ga, "outgoing"), (gb, "incoming")):
            until(lambda: record(gui, nid, direction), lambda v: v["status"] == "notice", "kept as a notice")
            expect({mid, nid} <= {r["message"]["id"] for r in gui.call("message_thread", message_id=mid)}, mid)
        # Store reloads notify as false; the banner Peerly showed proves that the ordinary incoming message really
        # requested a notification.
        until(sender.peer.banners, lambda v: any("expired" in b for b in v[before_b:]), "expiry banner to sender")
        # Two more watcher ticks must not emit the failure notice again.
        time.sleep(4.25)
        expect(len(notices()) == 1, "duplicate expiry notice")
        expect(not host.errors, host.errors)
        host.approve(mid)  # A late approval may still add evidence after expiry.
        seen = until(lambda: ga.record(mid), lambda v: v["status"] == "seen_by_model", "late approval evidence")
        states = [s["status"] for s in seen["timeline"]]
        expect(states.index("held_by_host") < states.index("expired") < states.index("seen_by_model"), states)
        expect(str(host.transcript) in seen["timeline"][-1]["evidence"], seen)
    finally:
        host.close()


def restart_daemon(peer):
    """Stops the daemon alone, as a crash would (its clients' connections go with it), and starts it again."""
    for client in peer.clients:
        client.close()
    peer.clients.clear()
    peer.p.terminate()
    peer.p.wait(10)
    peer.children.remove(peer.p)
    peer.start()


def wait_outlives_restart(a, sender):
    """A message waiting for a just-started Claude Code session's own server outlives a daemon restart: with no
    server connecting, the daemon writes it into the session's socket itself."""
    host = Claude(a)
    try:
        until(lambda: a.api.call("who"), lambda v: any(s["address"] == host.address for s in v["sessions"]),
              "fake Claude registered without an MCP connection")
        # Its hooks put it on the network as well: a restart puts it back as they last left it.
        a.api.call("hook", agent="claude-code", event="start", session_id=host.session_id,
                   cwd=str(a.projects / "warehouse"), pid=os.getpid(), mail=False)
        # Its name is new (an earlier fake's is still taken): known to the sender once presence names it.
        until(lambda: sender.peer.api.call("who"),
              lambda v: any(s["person"] == ME and s["name"] == "warehouse"
                            and host.name in [m["name"] for m in s.get("members") or []] for s in v["sessions"]),
              "project presence")
        host.write_registry(started=int(time.time() * 1000))
        result = sender.send(host.address, "验收：会话刚启动，等它自己的工具连上")
        mid = result["ids"][0]
        expect(any("the session just started" in r["note"] for r in result["recipients"]), result)
        restart_daemon(a)
        until(lambda: host.messages, lambda v: any(mid in m["message"]["content"] for m in v),
              "the daemon posted it after the restart, as no server connected", 30)
    finally:
        host.close()


def prompt_hook(agent, prompt):
    """Codex's prompt-submit hook, as Codex runs it for what the person typed in `agent`'s session: what it said."""
    payload = dict(session_id=agent.session_id, cwd=str(agent.cwd), hook_event_name="UserPromptSubmit", prompt=prompt)
    out = subprocess.run([agent.peer.binary, "hook", "codex", "user-prompt-submit"], input=json.dumps(payload),
                         env=agent.peer.env, cwd=agent.cwd, capture_output=True, text=True, timeout=30)
    expect(out.returncode == 0, out)
    return json.loads(out.stdout or "{}")


def bodies(peer, direction, body):
    rows = peer.api.call("messages", filter=dict(direction=direction, limit=500))
    return [r for r in rows if r["message"]["body"] == body]


def kill_daemon(peer):
    """Kills the daemon (SIGKILL, as a crash would: nothing of its own runs on the way out), its clients' connections
    gone with it."""
    for client in peer.clients:
        client.close()
    peer.clients.clear()
    peer.p.kill()
    peer.p.wait(10)
    peer.children.remove(peer.p)


def direct_send_edges(a, b, sender):
    """RN29-01/02/03, through the prompt hook a host runs: two names lead it, refused; Codex's shared-thread tags in the
    message, sent as written; the sending daemon killed once it kept the message, before it said, said to have maybe
    gone (never "not sent") and, tried again once it is back, not sent twice."""
    to = f"@{ME}-warehouse"
    two = [f"{to} @{ME}-tabgent 验收：两个地址", f"@{ME}@{a.machine}/warehouse @{ME}@{a.machine}/tabgent 验收：两个完整地址"]
    for prompt in two:
        said = prompt_hook(sender, prompt)
        expect(said.get("decision") == "block" and "一条消息只能直接发给一个地址" in said.get("reason", ""), said)
    out = b.api.call("messages", filter=dict(direction="outgoing", limit=500))
    expect(not any("两个" in r["message"]["body"] for r in out), "a prompt led by two names went out")
    tagged = "验收：正文里的 <codex_multi_user_message>literal</codex_multi_user_message>"
    said = prompt_hook(sender, f"{to} {tagged}")
    expect(said.get("decision") == "block" and "✅ 已发出：" in said.get("reason", ""), said)
    until(lambda: bodies(a, "incoming", tagged), lambda v: len(v) == 1, "the message with the tags, as written")

    # The receiving daemon paused, so the send waits on it; the sending one killed once it has the message.
    body = f"验收：发送中 daemon 被杀 {uuid.uuid4().hex[:8]}"
    payload = dict(session_id=sender.session_id, cwd=str(sender.cwd), hook_event_name="UserPromptSubmit",
                   prompt=f"{to} {body}")
    stdin = b.root / "hook-stdin.json"
    stdin.write_text(json.dumps(payload))
    os.kill(a.p.pid, signal.SIGSTOP)
    try:
        with stdin.open() as given:
            hook = subprocess.Popen([b.binary, "hook", "codex", "user-prompt-submit"], stdin=given,
                                    stdout=subprocess.PIPE, stderr=subprocess.PIPE, env=b.env, cwd=sender.cwd, text=True)
        end = time.monotonic() + 10
        while not bodies(b, "outgoing", body):
            expect(time.monotonic() < end and hook.poll() is None, "the sending daemon never kept the message")
            time.sleep(0.05)
        kill_daemon(b)
        out, err = hook.communicate(timeout=30)
        said = json.loads(out or "{}")
        reason = said.get("reason", "")
        # Its connection closed after it was asked (not only slow to say): may have gone, never "not sent".
        expect(said.get("decision") == "block" and "结果不确定" in reason and "断开" in reason and "没有发出" not in reason,
               (said, err))
    finally:
        os.kill(a.p.pid, signal.SIGCONT)
    b.start()
    # The session as its host has it again, as after a restart.
    back = Local(b)
    back.call("register", session=dict(key=sender.key, agent="codex", cwd=str(sender.cwd),
                                       agent_session_id=sender.session_id, tier="pull", name="spring-worker-1"))
    kept = until(lambda: bodies(b, "outgoing", body), lambda v: len(v) == 1, "the message kept over the kill")
    said = prompt_hook(sender, f"{to} {body}")
    expect(said.get("decision") == "block" and "已经发出" in said.get("reason", "")
           and kept[0]["message"]["id"] in said.get("reason", ""), said)
    until(lambda: bodies(a, "incoming", body), lambda v: len(v) == 1, "the message, delivered after the restart")
    time.sleep(3)
    expect(len(bodies(a, "incoming", body)) == 1 and len(bodies(b, "outgoing", body)) == 1,
           "the message went twice")


# What the release's install.sh does, for `updates`: puts the release's build in place, a new file renamed over the
# old. The build is this one, saying it is 99.0.0 (`--version`, and REASON_NETWORK_VERSION_AS for what updates compare).
FAKE_INSTALL = r"""set -e
[ "$REASON_NETWORK_VERSION" = v99.0.0 ] || { echo "asked to install $REASON_NETWORK_VERSION" >&2; exit 1; }
[ "$REASON_NETWORK_NO_PROMPT" = 1 ] || { echo "would ask questions" >&2; exit 1; }
dir="$REASON_NETWORK_BIN_DIR"
cat > "$dir/reason-network.new" <<WRAPPER
#!/bin/sh
[ "\$1" = --version ] && { echo "reason-network 99.0.0"; exit 0; }
REASON_NETWORK_VERSION_AS=99.0.0 exec "@REAL@" "\$@"
WRAPPER
chmod 755 "$dir/reason-network.new"
mv -f "$dir/reason-network.new" "$dir/reason-network"
"""


def doctor(peer):
    """`doctor`'s output. What it runs to look (the agents' `--version`, gh) is logged apart from what the machine ran."""
    env = dict(peer.env, E2E_COMMAND_LOG=str(peer.root / "doctor-commands.jsonl"))
    return subprocess.run([peer.binary, "doctor"], env=env, cwd=peer.root, capture_output=True, text=True,
                          timeout=90).stdout


def updates(suite, a, b):
    """Checks by hand and the daemon's: a newer release installed by the daemon, which restarts on it only once nothing
    is under way and says so after; never an older release, nor a prerelease; with no gh, a skip and doctor's fix."""
    # ENOENT interpreter simulates a missing executable without falling back to
    # a gh installed at an absolute host path (agent::find_bin also searches those).
    missing = suite.bin / "missing-gh"
    missing.write_text("#!/nonexistent/acceptance-gh-interpreter\n")
    missing.chmod(0o755)
    expected = [["gh", "auth", "token", "--hostname", "github.com"],
                ["gh", "release", "view", "--repo", "maxgent-ai/reason", "--json", "tagName,isDraft,isPrerelease,assets"]]
    for peer in (a, b):
        peer.stop()
    a.env["REASON_NETWORK_GH"] = str(suite.bin / "gh")
    b.env["REASON_NETWORK_GH"] = str(missing)
    # The latest release older than this one: up to date, nothing downloaded.
    out = a.cli("upgrade")
    expect([c for c in a.commands() if c[0] == "gh"] == expected, a.commands())
    expect(out.returncode == 0 and "up to date" in out.stdout and not out.stderr, out)
    # A prerelease said to be the latest: refused, nothing downloaded.
    a.env.update(E2E_GH_VERSION="v99.0.0", E2E_GH_PRERELEASE="1")
    out = a.cli("upgrade")
    expect(out.returncode != 0 and "v99.0.0, is a prerelease: not installing it" in out.stderr, out)
    del a.env["E2E_GH_PRERELEASE"]
    expect(not any(c[:3] == ["gh", "release", "download"] for c in a.commands()), a.commands())
    out = b.cli("upgrade")
    expect(out.returncode != 0 and not out.stdout and "gh is not installed" in out.stderr
           and "Install gh" in out.stderr and "gh auth login" in out.stderr, out)
    for peer in (a, b):
        peer.env.pop("REASON_NETWORK_NO_UPDATE")
        peer.config.write_text(peer.config.read_text().replace("auto_update = false", "auto_update = true"))
    before_log = b.logs()
    b.start()
    said = doctor(b)
    expect("✗ automatic updates can't run: gh is not installed. Install gh (https://cli.github.com/), then run "
           "`gh auth login`, with a GitHub account that can see maxgent-ai/reason" in said, said)
    # v99.0.0 is out, with its install script. The build it puts in place runs this one: run once here first, as
    # macOS checks a new program the first time it runs.
    version = a.cli("--version").stdout.split()[-1]
    real = a.root / "reason-network.real"
    shutil.copy2(a.binary, real)
    subprocess.run([str(real), "--version"], env=a.env, capture_output=True, timeout=90, check=True)
    script = a.root / "release-install.sh"
    script.write_text(FAKE_INSTALL.replace("@REAL@", str(real)))
    a.env["E2E_GH_INSTALL"] = str(script)
    a.start()
    started = time.monotonic()
    first = Agent(a, "warehouse", "warehouse-update-1")
    second = Agent(a, "warehouse", "warehouse-update-2")
    mid = first.send(second.address, "验收：自动更新时交给会话、还没确认的消息")["ids"][0]
    # Handed to the session before the daemon's first check (90 seconds after it starts), confirmed only once it has
    # installed the release: the restart waits for it.
    time.sleep(max(0.0, started + 45 - time.monotonic()))
    handed = second.hook("stop")
    expect(mid in handed["ids"], handed)
    print("WAIT: 隔离 daemon 的自动更新首次检查（约 90 秒）", flush=True)
    downloads = until(lambda: [c for c in a.commands() if c[:3] == ["gh", "release", "download"]], bool,
                      "automatic install of the newer release", 110)
    expect(downloads == [["gh", "release", "download", "v99.0.0", "--repo", "maxgent-ai/reason", "--pattern",
                          "install.sh", "--output", "-"]], downloads)
    until(a.logs, lambda v: "restarting on 99.0.0 once handing a message to a session is done" in v,
          "restart waiting for the message being handed over", 30)
    # Meanwhile a client of the release installed (a hook, a command: 99.0.0, newer than this daemon) talks to it rather
    # than taking its place (with no login service, a client takes over from an older daemon).
    team = a.cli("team")
    expect(team.returncode == 0, team)
    holder = (a.state / "daemon.lock").read_text().strip()
    if holder != str(a.p.pid):
        # One that took its place is no child of this test: never left running.
        with contextlib.suppress(ValueError, ProcessLookupError):
            os.kill(int(holder), signal.SIGTERM)
        expect(False, f"a client of 99.0.0 took the busy daemon's place: {holder} holds the lock, not {a.p.pid}")
    said = doctor(a)
    expect(f"✓ the daemon running (pid {a.p.pid}) is {version}: it installed 99.0.0 and restarts on it" in said, said)
    spawned = a.state / "daemon.log"
    taken = a.logs() + (spawned.read_text(errors="replace") if spawned.exists() else "")
    expect("to take its place" not in taken, taken[-2000:])
    time.sleep(3)
    expect(a.p.poll() is None, "restarted while a message was being handed to a session")
    second.call("delivered", key=second.key, ids=handed["ids"], via="hook")
    until(lambda: a.p.poll(), lambda v: v is not None, "restart once nothing is under way", 20)
    expect(a.p.returncode == 0, a.logs()[-2000:])
    note = json.loads((a.state / "updated.json").read_text())
    expect((note["from"], note["to"]) == (version, "99.0.0"), note)
    status = json.loads((a.state / "update.json").read_text())
    expect(status["result"] == "installed 99.0.0" and "failed_at" not in status, status)
    # The daemon after it, on the release installed, says so once: in its log, and to its person. It does before Peerly
    # (not Peerly's engine here) can ask for a banner: at the person's next turn of their own in a session, that once.
    a.stop()
    a.start()
    turn = Agent(a, "warehouse", "warehouse-update-3")

    def typed():
        return turn.call("hook", agent=turn.agent, event="prompt", session_id=turn.session_id, cwd=str(turn.cwd),
                         mail=True, typed=True)["text"] or ""

    told = typed()
    expect("Peerly 提醒：" in told and "已更新到 99.0.0" in told, told)
    expect("已更新到" not in typed() and not (a.state / "updated.json").exists(), told)
    expect(not any("已更新到" in b for b in a.banners()), a.banners())
    expect(f"updated from {version} to 99.0.0" in a.logs(), a.logs()[-2000:])
    said = doctor(a)
    expect("✓ automatic updates: on, checked hourly; gh reads maxgent-ai/reason (latest release 99.0.0)" in said
           and "ago: installed 99.0.0" in said, said)
    # b, with no gh: skipped once at its check, no failure, no gh run.
    until(b.logs, lambda v: v[len(before_log):].count("skipping update: gh is not installed") == 1,
          "automatic missing-gh skip", 30)
    expect("checking for updates:" not in b.logs()[len(before_log):], b.logs())
    expect(not any(c[0] == "gh" for c in b.commands()), "missing-gh path used a real or fallback gh")
    for peer in (a, b):
        expect(peer.p.poll() is None and isinstance(peer.api.call("messages"), list), "update check broke daemon")


def mixed(suite, old):
    # Never have more than two daemons running, even for the compatibility pass.
    for peer in suite.peers:
        peer.stop()
    a, b = suite.pair(old)
    try:
        ga = Gui(a)
        for name in ("warehouse", "tabgent"):
            save(ga, a.folder(name), name)
        b.folder("spring")
        receiver = Agent(a, "warehouse", "warehouse-worker")
        sender = Agent(b, "spring", "spring-worker")
        until(lambda: b.api.call("who"),
              lambda v: {r["name"] for r in v["sessions"] if r["person"] == ME} == {"warehouse", "tabgent"},
              "old official build sees projects")
        mid = sender.send(f"{ME}/warehouse", "官方旧版发给唯一会话")["ids"][0]
        receiver.receive(mid)
        reply = receiver.send(sender.address, "新版回复官方旧版", reply_to=mid)["ids"][0]
        sender.receive(reply)
        row = record(ga, mid, "incoming")
        expect(row["selection"] == "only_session" and row["delivered_session"] == receiver.address, row)
        record(ga, reply, "outgoing")
        inbox_notification(a, no_session(a, ga, sender))
        old_unknown_address(a, b, ga, sender)
        old_stale_address(a, b, ga, sender)
    finally:
        a.stop()
        b.stop()


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--keep", action="store_true", help="keep only this run's temporary state after stopping")
    args = parser.parse_args()
    if os.name != "posix" or not hasattr(socket, "AF_UNIX"):
        parser.error("this e2e needs Unix sockets (macOS or Linux)")
    if not BIN.is_file():
        parser.error("run cargo build --locked first (debug build required for the fresh test signing key)")
    # /tmp is intentionally short, including on macOS where TMPDIR is much longer.
    root = Path(tempfile.mkdtemp(prefix="rn-a-", dir="/tmp"))
    suite = Suite(root)
    print(f"Isolated state: {root}; 春林在测试团队里的名字为 {FRIEND}", flush=True)
    try:
        a, b = suite.pair()
        ga, gb = Gui(a), Gui(b)
        suite.case("T1/T5：只注册指定项目，保存权限及唤醒设置，取消注册", lambda: projects(a, b, ga, gb))
        suite.case("项目设置：没有合适的会话时新开会话，并选用 Agent", lambda: new_session_setting(a, ga))
        suite.case("项目设置：表单打开期间命令行改了项目，保存被拒绝，不撤回命令行的修改",
                   lambda: stale_form(a, ga))
        receiver = Agent(a, "warehouse", "warehouse-worker-1")
        sender = Agent(b, "spring", "spring-worker-1")
        until(lambda: b.api.call("who"),
              lambda v: any(r["person"] == ME for r in v["sessions"]), "presence propagated")
        suite.case("场景 1：春林的 list_team 只看到 warehouse/tabgent", lambda: listed_projects(a, b), ("T2",))
        suite.case("昵称：只有本人能设，可以重名，不能是队友账号；同步给队友，@ 搜索、list_team、Codex 地址文件都能找到，总带账号",
                   lambda: display_names(a, b, ga))
        for who, gui in ((ME, ga), (FRIEND, gb)):
            suite.case(f"GUI {who}：一次性令牌、cookie、Host/Origin/防伪令牌", lambda g=gui: gui_security(g))
        # A question without reply_to goes to the project's only session.
        suite.case("场景 2：按项目发给唯一会话，原会话收到回复，双端 GUI 线程",
                   lambda: exchange(a, b, ga, gb, receiver, sender, project=True), ("T2",))
        exchange_ids = []
        suite.case("T3/T5：会话之间收发、双端 GUI 记录和状态时间线",
                   lambda: exchange_ids.extend(exchange(a, b, ga, gb, receiver, sender)))
        if exchange_ids:
            suite.case("GUI：消息方向、人员、状态、时间、分页筛选", lambda: filters(ga, gb, exchange_ids[0]))
        # Verify the first automatic notification before other arrivals share
        # T4's one-minute inbox notification budget.
        inbox_receipts = []
        suite.case("场景 4：没有会话先入收件箱，发送方立即知道",
                   lambda: inbox_receipts.append(no_session(a, ga, sender, gb)), ("T2",))
        suite.case("场景 4 补充：收件箱消息通知本人",
                   lambda: inbox_notification(a, inbox_receipts[0]), ("T2", "T4"))
        suite.case("T4/T5：自动收件箱消息交给会话、本人回复、忽略",
                   lambda: inbox_fixture(a, ga, gb, receiver, sender), ("T4",))
        suite.case("场景 3：三个会话先入收件箱，再由 GUI 交给指定会话",
                   lambda: multiple(a, ga, gb, receiver, sender), ("T2", "T4"))
        suite.case("新开会话：项目里没有会话时新开一个处理，同一线程的后续消息恢复它",
                   lambda: new_session(a, ga, gb, sender))
        suite.case("场景 5：未注册项目和旧会话地址立即拒绝，并列出项目",
                   lambda: bad_addresses(sender), ("T2",))
        suite.case("场景 6：无 reply_to 的新消息不关联旧会话，明确回复才交回原会话",
                   lambda: follow_up(a, ga, receiver, sender), ("T2",))
        suite.case("T4：项目发件名单生效，会话地址不可绕过；本人和回答例外",
                   lambda: sending_permissions(a, b, ga, gb, receiver, sender), ("T4",))
        suite.case("T4：同事按项目唤醒设置，本人和手动分配照常唤醒，FYI 不打断",
                   lambda: waking_permissions(a, b, ga, receiver, sender), ("T4",))
        model_routes(suite, a, ga, gb, sender)
        suite.case("T7：交给会话不算模型看到，只有 transcript 证据才升级状态",
                   lambda: seen_by_model(a, ga, receiver, sender), ("T7",))
        suite.case("发件方进展：已送达未读（附预期）→ 已读，跨机器回告",
                   lambda: sender_progress(a, ga, gb, receiver, sender), ("T7",))
        suite.case("发件方进展：listen 邮箱打印出来就是已读，跨机器回告",
                   lambda: listen_read(a, ga, gb, sender), ("T7",))
        suite.case("T7：Claude 被扣下 → 过期 → 跨机器回告发送方；迟到批准补记证据",
                   lambda: held_expired(a, ga, gb, sender), ("T7",))
        suite.case("P7：等会话自己的工具连上时 daemon 重启，没有工具连上也照样直接写入",
                   lambda: wait_outlives_restart(a, sender), ("T7",))
        # The sending daemon is killed in it: the last to use `sender`.
        suite.case("@ 直发：两个地址拒发，正文里的标签照常发，发送中 daemon 被杀不报没有发出、重试不重复",
                   lambda: direct_send_edges(a, b, sender))
        suite.case("场景 7：已登录假 gh 检查并安装新版，空闲才重启、重启后通知；不降级、不装预发布版；"
                   "缺失 gh 时自动跳过、upgrade 报错、doctor 说怎么修",
                   lambda: updates(suite, a, b), ("R1",))
        old = os.environ.get("REASON_NETWORK_OLD_BIN")
        if not READY["T2"]:
            suite.case("场景 8：官方旧版发送场景 2/4/5", lambda: mixed(suite, old), ("T2",))
        elif old and Path(old).is_file():
            suite.case("场景 8：官方旧版发送场景 2/4/5", lambda: mixed(suite, old))
        else:
            suite.skip("场景 8：官方旧版发送场景 2/4/5", "请提供 REASON_NETWORK_OLD_BIN 官方版夹具")
        # Our own previous release, as teammates who haven't updated have it.
        previous = os.environ.get("REASON_NETWORK_PREVIOUS_BIN")
        for name, binary, suffix in (("官方旧版", old, "-name-old"), ("上一个版本", previous, "-name-prev")):
            if binary and Path(binary).is_file():
                suite.case(f"昵称：对方是{name}时不出错",
                           lambda b=binary, s=suffix: old_display_name(suite, b, s))
            else:
                suite.skip(f"昵称：对方是{name}时不出错",
                           "请提供 " + ("REASON_NETWORK_OLD_BIN" if name == "官方旧版" else "REASON_NETWORK_PREVIOUS_BIN"))
        for peer in (a, b):
            # Sessions started for messages run the fake claude headless (`claude -p`); nothing else runs.
            unexpected = [c for c in peer.commands()
                          if c[0] in ("open", "xdg-open", "reason", "claude") and c[:2] != ["claude", "-p"]]
            expect(not unexpected, f"unexpected external command: {peer.commands()}")
            # Claude Code on Reason Network from before its plugin: the daemon added it once, over its restarts.
            installs = [c for c in peer.plugin_commands() if c[2:3] == ["install"]]
            expect(len(installs) == 1, f"Claude Code's plugin added {len(installs)} times: {peer.plugin_commands()}")
    except (Exception, KeyboardInterrupt):
        suite.failed += 1
        print("FAIL: fixture/setup\n" + traceback.format_exc(), flush=True)
        for peer in suite.peers:
            print(f"{peer.person} isolated daemon log (tail):\n{peer.logs()[-3500:]}", flush=True)
    finally:
        # Descendants are recorded while the daemons are still their parents. After close, one that is
        # still `codex exec` or `claude -p` was left behind. The person's own Codex is not in that tree.
        roots = [peer.p.pid for peer in suite.peers if peer.p is not None and peer.p.poll() is None]
        owned = live_descendants(roots)
        suite.close()
        left = [f"{pid} {cmd}" for pid, cmd in headless_launches(root, owned)]
        if args.keep:
            print(f"Kept isolated state: {root}", flush=True)
        else:
            shutil.rmtree(root)
            expect(not root.exists(), "temporary state survived cleanup")
        print("Cleanup: owned daemons, fake agents and socket readers stopped; " +
              ("state kept by --keep" if args.keep else "temporary state removed"), flush=True)
        # A failure already recorded must stay the failure. Printing a leftover here must not replace it.
        detail = "codex exec or claude -p still running:\n" + "\n".join(left)
        if suite.failed:
            if left:
                print(detail, flush=True)
        else:
            expect(not left, detail)
    print(f"\n{suite.passed} PASS / {suite.failed} FAIL / {suite.skipped} SKIP", flush=True)
    return int(suite.failed != 0)


if __name__ == "__main__":
    sys.exit(main())
