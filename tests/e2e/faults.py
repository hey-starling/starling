"""Fault injection against a disposable two-machine team, never the real network.

    cargo build --locked
    python3 tests/e2e/faults.py --output /absolute/path/to/results [--only CASE ...] [--strict] [--keep]
    python3 tests/e2e/faults.py --self-test

Cases: the team's relay refusing or resetting connections, a peer that keeps dropping (SIGTERM, SIGKILL, SIGSTOP as a
sleeping machine), malformed and tampered frames from a teammate, a database another process holds locked, a read-only
or full state folder, SIGTERM while a model picks, daemons racing for one lock, launchd restarting after SIGTERM, and
clock jumps on either side. Each looks at whether a daemon died or stopped answering, and whether a message was lost
or handed over twice: the sender's record and outbox, the receiver's record, and what a fake session took.

Unix only; the clock interposer (clang), the full disk (hdiutil) and launchd cases need macOS and are skips elsewhere,
never passes. Everything lives under one temporary root: HOME, REASON_NETWORK_HOME, CLAUDE_CONFIG_DIR, CODEX_HOME,
TMPDIR and the team are disposable (acceptance.py's Peer), notification and model CLIs are fakes, proxies are unset,
and the team's own relay is a local `iroh-relay --dev` on 127.0.0.1 (built once into target/e2e-relay from the
iroh-relay version in Cargo.lock; needs crates.io the first time), so the team never touches a public relay:
without it, no case runs.
The launchd case loads a uniquely labelled job for the disposable daemon and always boots it out; the full disk case
mounts a small disk image under the temporary root and always detaches it. No production code is patched; helpers
are compiled into the temporary root.

`bug` marks an observed defect; --strict exits non-zero when any case saw one. Results go to <output>/faults.json,
with each daemon's log. --binary tests another build (say, a release, to compare); --keep keeps the temporary root (it
holds the disposable team's keys).
"""

import argparse
from contextlib import closing
import copy
import errno
import json
import os
from pathlib import Path
import plistlib
import re
import resource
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
import uuid

from acceptance import Gui, Local, Peer, ROOT, Suite, expect, save, until
from proofs import proof


BINARY = ROOT / "target" / "debug" / "reason-network"
PROXIES = ("http_proxy", "https_proxy", "all_proxy", "no_proxy")
B32 = "0123456789ABCDEFGHJKMNPQRSTVWXYZ"


def nofile():
    # launchd's limit for the real service.
    resource.setrlimit(resource.RLIMIT_NOFILE, (256, 256))


def free_port():
    with closing(socket.socket()) as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


def ulid():
    value = (int(time.time() * 1000) << 80) | int.from_bytes(os.urandom(10), "big")
    return "".join(B32[(value >> (5 * i)) & 31] for i in reversed(range(26)))


class Daemon(Peer):
    """acceptance.py's isolated peer, with launchd's open-file limit, its own TMPDIR and no proxy, stopped by signal."""

    def start(self, wait=True):
        tmp = self.root / "tmp"
        tmp.mkdir(exist_ok=True)
        self.env["TMPDIR"] = str(tmp)
        for key in [k for k in self.env if k.lower() in PROXIES]:
            del self.env[key]
        self.p = subprocess.Popen([self.binary, "daemon"], env=self.env, cwd=self.root, stdin=subprocess.DEVNULL,
                                  stdout=self.log, stderr=self.log, preexec_fn=nofile, start_new_session=True)
        self.children.append(self.p)
        if wait:
            self.api = until(self.connect, bool, f"{self.person} daemon socket", 30)

    def connect(self):
        expect(self.p.poll() is None, f"{self.person} daemon exited: {self.logs()[-2500:]}")
        try:
            return Local(self)
        except (FileNotFoundError, ConnectionRefusedError):
            return None

    def alive(self):
        return self.p.poll() is None

    def kill(self, sig=signal.SIGTERM):
        # Stopped and continued, as a machine that sleeps: its local clients stay connected.
        if sig in (signal.SIGSTOP, signal.SIGCONT):
            if self.alive():
                os.kill(self.p.pid, sig)
            return
        for client in self.clients:
            try:
                client.close()
            except OSError:
                pass
        self.clients.clear()
        if self.alive():
            os.kill(self.p.pid, sig)
            self.p.wait(15)

    def restart(self, sig=signal.SIGTERM):
        self.kill(sig)
        self.start()


class Terminal(Local):
    """`<person>/terminal`: what a person sends, which the agent loop guard leaves alone."""

    def __init__(self, peer):
        super().__init__(peer)
        self.call("hook", agent="cli", event="stop", session_id="terminal", cwd="/", mail=False, name="terminal")

    def send(self, to, body, files=None):
        return self.frame("send", **{"from": "cli:terminal", "to": to, "body": body, "wake": False,
                                     "files": files or []})


class Consumer:
    """A pull session in a project, taking what it is handed; it registers again under the same key after restarts."""

    def __init__(self, peer, project, name):
        self.peer, self.project, self.name = peer, project, name
        self.session_id = str(uuid.uuid4())
        self.key = "codex:" + self.session_id
        self.seen = []
        self.api = None
        self.connect()

    def connect(self):
        self.api = Local(self.peer)
        self.address = self.api.call("register", session=dict(
            key=self.key, agent="codex", cwd=str(self.peer.projects / self.project),
            agent_session_id=self.session_id, tier="pull", name=self.name))["address"]

    def drain(self):
        try:
            messages = self.api.call("inbox", key=self.key, peek=True)["messages"]
            ids = [m["id"] for m in messages]
            if ids:
                self.api.call("delivered", key=self.key, ids=ids, via="pull")
        except (OSError, AssertionError, ValueError):
            return []  # Its daemon went away: what it didn't confirm is offered again.
        self.seen.extend(ids)
        return ids


def sql(peer, statement, args=()):
    with closing(sqlite3.connect(f"file:{peer.state / 'network.db'}?mode=ro", uri=True, timeout=5)) as db:
        return db.execute(statement, args).fetchall()


def record(peer, mid):
    rows = sql(peer, "SELECT status, delivered_session FROM messages WHERE id=?", (mid,))
    return dict(status=rows[0][0], session=rows[0][1]) if rows else None


def queued(peer, mid):
    return sql(peer, "SELECT count(*) FROM outbox WHERE id=?", (mid,))[0][0]


def handed(peer, mid):
    return sql(peer, "SELECT count(*) FROM message_status WHERE message_id=? AND status='handed_to_session'",
               (mid,))[0][0]


def latency(peer, op="who", timeout=60):
    """Seconds a fresh local connection waits for an answer; None if none came."""
    started = time.monotonic()
    try:
        with closing(socket.socket(socket.AF_UNIX)) as s:
            s.settimeout(timeout)
            s.connect(str(peer.state / "network.sock"))
            s.sendall((json.dumps(dict(id=1, op=op)) + "\n").encode())
            with s.makefile("rb") as f:
                return round(time.monotonic() - started, 3) if f.readline() else None
    except OSError:
        return None


def usage(peer):
    if not peer.alive():
        return dict(alive=False)
    fields = subprocess.check_output(["ps", "-p", str(peer.p.pid), "-o", "rss=,%cpu="], text=True).split()
    files = subprocess.run(["lsof", "-nP", "-p", str(peer.p.pid)], capture_output=True, text=True).stdout
    return dict(alive=True, rss_kib=int(fields[0]), cpu_pct=float(fields[1]), open_files=len(files.splitlines()) - 1,
                log_bytes=(peer.root / "daemon.log").stat().st_size)


def online(peer, other):
    try:
        who = peer.api.call("who")
    except (OSError, AssertionError, ValueError):
        return False
    return any(m["person"] == other.person and m["online"] for m in who["machines"])


def connected(a, b, timeout=120):
    started = time.monotonic()
    for p, other in ((a, b), (b, a)):
        until(lambda: online(p, other), bool, f"{p.person} sees {other.person} online", timeout)
    return round(time.monotonic() - started, 1)


class Ledger:
    """Messages sent in one case, and what became of each on both machines."""

    def __init__(self):
        self.sent, self.failed = [], []

    def send(self, terminal, sender, receiver, to, body, files=None):
        try:
            reply = terminal.send(to, body, files)
        except (OSError, AssertionError, ValueError) as error:
            self.failed.append(dict(body=body, error=repr(error)))
            return None
        if not reply.get("ok"):
            self.failed.append(dict(body=body, error=reply.get("error")))
            return None
        result = reply["result"]
        mid = result["ids"][0]
        self.sent.append(dict(id=mid, sender=sender, receiver=receiver, state=result["recipients"][0]["state"],
                              note=result["recipients"][0]["note"]))
        return mid

    def fate(self, m):
        return dict(id=m["id"], sent_state=m["state"], sender=record(m["sender"], m["id"]),
                    outbox=queued(m["sender"], m["id"]), receiver=record(m["receiver"], m["id"]),
                    handed=handed(m["receiver"], m["id"]))

    def settle(self, timeout=150):
        """Waits until each message is on its receiver and out of its sender's outbox (or the time is up)."""
        def done():
            return all(record(m["receiver"], m["id"]) and not queued(m["sender"], m["id"]) for m in self.sent)
        end = time.monotonic() + timeout
        while time.monotonic() < end and not done():
            time.sleep(1)
        return self.summary()

    def summary(self):
        fates = [self.fate(m) for m in self.sent]
        lost = [f for f in fates if not f["receiver"] and not f["outbox"]]
        return dict(sent=len(fates), send_errors=self.failed,
                    delivered=sum(1 for f in fates if f["receiver"]),
                    still_queued=[f["id"] for f in fates if f["outbox"]],
                    lost=lost,
                    sender_rejected=[f for f in fates
                                     if f["sender"] and f["sender"]["status"] in ("rejected", "expired")],
                    handed_twice=[f for f in fates if f["handed"] > 1])


def lossy(summary, errors_expected=False):
    """Once recovery had its time: a message not on its receiver (lost, or still waiting in its sender's outbox),
    handed over twice or given up on, or a send that failed where none should have."""
    return bool(summary["lost"] or summary["still_queued"] or summary["delivered"] < summary["sent"]
                or summary["handed_twice"] or summary["sender_rejected"]
                or (summary["send_errors"] and not errors_expected))


# --- the disposable team ---------------------------------------------------------------------------------------------

def picker(suite):
    """A fake Codex for model picks: the first candidate, after the delay in pick-delay (seconds)."""
    path, delay = suite.bin / "codex", suite.root / "pick-delay"
    delay.write_text("0")
    path.write_text(f'''#!{sys.executable}
import json, os, sys, time
from pathlib import Path
if sys.argv[1:] == ["--version"]:
    print("codex-cli 0.0.0-e2e")
    sys.exit(0)
with open(os.environ["E2E_COMMAND_LOG"], "a") as out:
    out.write(json.dumps(["codex", *sys.argv[1:]]) + "\\n")
if "--output-schema" in sys.argv:
    time.sleep(float(Path({str(delay)!r}).read_text()))
    schema = json.loads(Path(sys.argv[sys.argv.index("--output-schema") + 1]).read_text())
    address = schema["properties"]["session"]["enum"][0]
    Path(sys.argv[sys.argv.index("-o") + 1]).write_text(json.dumps(dict(
        session=address, confidence="high", reason="disposable fault selection")))
else:
    print("Queued message")
''')
    path.chmod(0o755)
    return delay


def pair(suite, relay):
    a, b = Daemon(suite, "fault-a", "test-a", BINARY), Daemon(suite, "fault-b", "test-b", BINARY)
    endpoints = [p.cli("endpoint").stdout.strip() for p in (a, b)]
    expect(all(re.fullmatch(r"[0-9a-f]{64}", ep) for ep in endpoints), endpoints)
    a.api.call("create_team", name="disposable-faults", person=a.person, relay=relay,
               proof=proof("fault-a", a.person, endpoints[0]))
    a.restart_after_membership()
    b.api.call("join", ticket=a.api.call("link")["url"], person=b.person,
               proof=proof("fault-b", b.person, endpoints[1]))
    b.restart_after_membership()
    connected(a, b)
    for p in (a, b):
        p.config.write_text(re.sub(r'(?m)^command = .*$', 'command = ' + json.dumps(str(suite.bin / "codex")),
                                   p.config.read_text()))
        gui = Gui(p)
        for name in ("active", "empty"):
            save(gui, p.folder(name), name)
    until(lambda: a.api.call("who"), lambda v: any(
        s["person"] == b.person and s["name"] == "active" for s in v["sessions"]), "test project presence", 60)
    return a, b


class Team:
    """The pair and their terminals, brought back to running and connected before each case."""

    def __init__(self, suite, relay):
        self.suite, self.relay = suite, relay
        self.a, self.b = pair(suite, relay.url)
        self.terminals = {}

    def terminal(self, peer):
        t = self.terminals.get(peer.person)
        if t is None or t.sock.fileno() < 0 or t not in peer.clients:
            t = self.terminals[peer.person] = Terminal(peer)
        return t

    def heal(self):
        if not (self.relay.p and self.relay.p.poll() is None):
            self.relay.start()
        for p in (self.a, self.b):
            if p.alive():
                os.kill(p.p.pid, signal.SIGCONT)
            else:
                p.start()
        connected(self.a, self.b)


# --- 1. relay ---------------------------------------------------------------------------------------------------------

def relay_outage(team):
    a, b, relay = team.a, team.b, team.relay
    ledger = Ledger()
    ledger.send(team.terminal(a), a, b, f"{b.person}/empty", "before the relay outage")
    expect(ledger.settle(60)["delivered"] == 1, "baseline message")
    relay.stop()
    # B forgets A's addresses; with the relay gone and no mDNS, neither can find the other.
    b.restart()
    offline = until(lambda: online(a, b), lambda v: not v, "A sees B offline", 120) is False
    phases = []
    for mode in ("refused", "reset"):
        if mode == "reset":
            relay.reset()
        for i in range(3):
            ledger.send(team.terminal(a), a, b, f"{b.person}/empty", f"relay {mode} A->B {i}")
            ledger.send(team.terminal(b), b, a, f"{a.person}/empty", f"relay {mode} B->A {i}")
        time.sleep(20)
        phases.append(dict(relay=mode, a=usage(a), b=usage(b), a_who_s=latency(a), b_who_s=latency(b),
                           states=sorted({m["state"] for m in ledger.sent[1:]})))
    restored = time.monotonic()
    relay.start()
    reconnect = connected(a, b, 180)
    summary = ledger.settle(120)
    return dict(a_saw_b_offline=offline, phases=phases, reconnect_after_restore_s=reconnect,
                drained_after_restore_s=round(time.monotonic() - restored, 1), ledger=summary,
                bug=lossy(summary) or not all(p["a"]["alive"] and p["b"]["alive"] for p in phases))


# --- 2. flapping peer -------------------------------------------------------------------------------------------------

def peer_flapping(team):
    a, b = team.a, team.b
    consumer = Consumer(b, "active", "flap-consumer")
    ledger, stop, sending = Ledger(), threading.Event(), threading.Lock()
    def sender():
        n = 0
        while not stop.is_set():
            # Held while A itself restarts: a send then would fail as it should, and not be a finding.
            with sending:
                try:
                    terminal = team.terminal(a)
                except (OSError, AssertionError, ValueError) as error:
                    ledger.failed.append(dict(body=f"flapping A->B {n}", error=repr(error)))
                else:
                    ledger.send(terminal, a, b, f"{b.person}/active", f"flapping A->B {n}")
            n += 1
            stop.wait(1.3)  # Under the 60-a-minute limit per machine.
    thread = threading.Thread(target=sender, daemon=True)
    thread.start()
    cycles = []
    for action in ("SIGTERM", "SIGKILL", "SIGSTOP", "SIGTERM-A", "SIGKILL", "SIGTERM"):
        time.sleep(8)
        consumer.drain()
        started = time.monotonic()
        if action == "SIGSTOP":
            # A sleeping machine: frozen past the connection's idle timeout, then thawed.
            b.kill(signal.SIGSTOP)
            time.sleep(45)
            b.kill(signal.SIGCONT)
        elif action == "SIGTERM-A":
            with sending:
                a.restart(signal.SIGTERM)
        else:
            b.kill(getattr(signal, action))
            time.sleep(2)
            b.start()
        if action not in ("SIGSTOP", "SIGTERM-A"):
            consumer.connect()
        back = connected(a, b, 180)
        cycles.append(dict(action=action, reconnect_s=back, total_s=round(time.monotonic() - started, 1),
                           a=usage(a), b=usage(b)))
        # The B side talks too, between cycles.
        ledger.send(team.terminal(b), b, a, f"{a.person}/empty", f"flapping B->A after {action}")
    stop.set()
    thread.join(30)
    end = time.monotonic() + 150
    summary = ledger.settle(150)
    while time.monotonic() < end and len(set(consumer.seen)) < sum(
            1 for m in ledger.sent if (record(b, m["id"]) or {}).get("session")):
        consumer.drain()
        time.sleep(1)
    consumer.drain()
    to_b = [m["id"] for m in ledger.sent if m["receiver"] is b]
    taken = [mid for mid in consumer.seen if mid in to_b]
    in_inbox = [mid for mid in to_b if (record(b, mid) or {}).get("status") == "inbox"]
    double = sorted({mid for mid in taken if taken.count(mid) > 1} | (set(taken) & set(in_inbox)))
    consumer.api.close()
    states = {}
    for m in ledger.sent:
        states[m["state"]] = states.get(m["state"], 0) + 1
    return dict(cycles=cycles, ledger=summary, sent_states=states, to_b=len(to_b), taken_by_session=len(set(taken)),
                left_in_inbox=len(in_inbox), taken_twice_or_also_in_inbox=double,
                bug=lossy(summary) or bool(double))


# --- 3. malformed and tampered frames from a teammate -----------------------------------------------------------------

def compile_probe(root):
    deps = ROOT / "target/debug/deps"
    command = ["rustc", "--edition=2024", str(Path(__file__).with_name("wire_probe.rs")),
               "-L", f"dependency={deps}", "-o", str(root / "wire-probe")]
    for lib in ("iroh", "tokio"):
        choices = list(deps.glob(f"lib{lib}-*.rlib"))
        expect(len(choices) == 1, f"expected one {lib} artifact after cargo build")
        command += ["--extern", f"{lib}={choices[0]}"]
    subprocess.run(command, check=True, capture_output=True, text=True)
    return root / "wire-probe"


def framed(*items):
    out = b""
    for item in items:
        data = item if isinstance(item, bytes) else json.dumps(item).encode()
        out += len(data).to_bytes(4, "big") + data
    return out


def probe(helper, a, b, data, listen=8, finish=True, answered=False):
    """Speaks as B (whose daemon is stopped) to A; A's answers, as parsed frames, and how the stream ended. With
    `answered` (True, or a test of the frames), a link A said nothing on (or not that) is tried again: A dialing B's
    key at that moment can make it drop ours as the second of two connections."""
    endpoint = a.cli("endpoint").stdout.strip()
    ports = subprocess.check_output(["lsof", "-nP", "-a", "-p", str(a.p.pid), "-iUDP", "-Fn"], text=True)
    port = next(int(m[1]) for m in re.finditer(r"^n.*:(\d+)$", ports, re.M))
    path = b.root / "probe.bin"
    path.write_bytes(data)
    for _ in range(4):
        result = subprocess.run([str(helper), str(b.state / "machine.key"), endpoint, f"127.0.0.1:{port}",
                                 str(path), str(listen), "finish" if finish else "open"], cwd=b.root, env=b.env,
                                capture_output=True, text=True, timeout=listen + 40)
        frames, end = [], None
        for line in result.stdout.splitlines():
            if line.startswith("frame "):
                frames.append(json.loads(line[6:]))
            elif line.startswith("end "):
                end = line[4:]
        if not answered or (result.returncode == 0 and frames and (answered is True or answered(frames))):
            break
        time.sleep(3)
    expect(result.returncode == 0, result.stderr[-2000:])
    return frames, end


def wire_message(b, a, **over):
    m = {"id": ulid(), "from": f"{b.person}/terminal", "from_agent": "cli", "from_repo": None,
         "to": f"{a.person}/empty", "via": None, "reply_to": None, "body": "probe", "wake": False,
         "notify": False, "sent_at": int(time.time() * 1000)}
    m.update(over)
    return {"t": "msg", "msg": m}


def fresh_endpoint(peer):
    """A valid endpoint id no machine of the team has."""
    home = peer.root / ("stranger-" + uuid.uuid4().hex[:6])
    home.mkdir()
    out = subprocess.run([peer.binary, "endpoint"], env=dict(peer.env, REASON_NETWORK_HOME=str(home)),
                         capture_output=True, text=True, timeout=30).stdout.strip()
    expect(re.fullmatch(r"[0-9a-f]{64}", out), out)
    return out


def malformed_peer_frames(team, helper):
    a, b = team.a, team.b
    b.kill(signal.SIGTERM)
    # 1. Frames that can't be read: that link drops, the daemon carries on.
    broken = {
        "oversize_length": (4 * 1024 * 1024 + 1).to_bytes(4, "big"),
        "length_past_end": (100).to_bytes(4, "big") + b"{",
        "bad_json": framed(b"{"),
        "zero_length": (0).to_bytes(4, "big"),
        "unknown_type": framed({"t": "unknown_test_variant"}),
        "wrong_field_types": framed({"t": "ack", "id": 5, "state": None, "note": []}),
        "invalid_endpoint_in_state": framed({"t": "state", "state": {"id": "x", "founder": "not-a-key"}}),
        "hello_other_team": framed({"t": "hello", "team": "0" * 24, "proto": 1}),
        "random_bytes": os.urandom(64),
    }
    unreadable = {}
    for name, data in broken.items():
        frames, end = probe(helper, a, b, data, listen=5)
        unreadable[name] = dict(end=end, a_alive=a.alive(), a_who_s=latency(a))
    # 2. Messages that are read and refused, on one link that should stay open; then a good one on it.
    first, _ = probe(helper, a, b, framed({"t": "ack", "id": ulid(), "state": "stored", "note": ""}), listen=3,
                     answered=lambda frames: {"state", "presence"} <= {f.get("t") for f in frames})
    state = next((f["state"] for f in first if f.get("t") == "state"), None)
    presence = next((f["presence"] for f in first if f.get("t") == "presence"), None)
    expect(state and presence, "A sent no state or presence to its teammate")
    cases = {
        "id_not_ulid": wire_message(b, a, id="not-a-ulid"),
        "id_lowercase": wire_message(b, a, id=ulid().lower()),
        "sender_spoofs_a": wire_message(b, a, **{"from": f"{a.person}/terminal"}),
        "for_another_person": wire_message(b, a, to="someone-else/empty"),
        "for_no_project": wire_message(b, a, to=f"{a.person}/no-such-project"),
        "path_traversal_names": wire_message(b, a, files=[
            {"name": "../../escaped.txt", "content": "x"}, {"name": ".hidden", "content": "x"},
            {"name": "/etc/absolute.txt", "content": "x"}]),
        "eleven_files": wire_message(b, a, files=[{"name": f"f{i}.txt", "content": "x"} for i in range(11)]),
        "control_bytes_in_file": wire_message(b, a, files=[{"name": "ctl.txt", "content": "a\u0000b"}]),
        "body_3_mib": wire_message(b, a, body="x" * (3 * 1024 * 1024)),
    }
    duplicate = wire_message(b, a, body="sent twice")
    good = wire_message(b, a, body="good after refused messages")
    unknown_ack = {"t": "ack", "id": ulid(), "state": "refused", "note": "for a message never sent"}
    frames, end = probe(helper, a, b, framed(*cases.values(), duplicate, duplicate, unknown_ack, good),
                        listen=15, finish=False, answered=True)
    acks = {}
    for f in frames:
        if f.get("t") == "ack":
            acks.setdefault(f["id"], []).append([f["state"], f["note"][:160]])
    verdicts = {name: dict(acks=acks.get(m["msg"]["id"]), stored=record(a, m["msg"]["id"]))
                for name, m in cases.items()}
    body = sql(a, "SELECT length(body) FROM messages WHERE id=?", (cases["body_3_mib"]["msg"]["id"],))
    escaped = [str(p) for p in a.root.rglob("*") if p.name in ("escaped.txt", "absolute.txt", ".hidden")
               and (a.state / "inbox") not in p.parents]
    messages = dict(link_end=end, verdicts=verdicts, duplicate_acks=acks.get(duplicate["msg"]["id"]),
                    duplicate_rows=sql(a, "SELECT count(*) FROM messages WHERE id=?",
                                       (duplicate["msg"]["id"],))[0][0],
                    good_after=dict(acks=acks.get(good["msg"]["id"]), stored=record(a, good["msg"]["id"])),
                    stored_body_bytes=body[0][0] if body else None, files_outside_inbox=escaped)
    # 3. A tampered roster, then a flood of presence: each on a link of its own, with a good message after.
    team_before = a.api.call("team")
    stranger = fresh_endpoint(b)
    renamed = copy.deepcopy(state)
    renamed["meta"]["body"]["name"] = "tampered-name"
    forged = copy.deepcopy(state)
    entry = copy.deepcopy(forged["members"][next(k for k in forged["members"] if not k.startswith(a.cli(
        "endpoint").stdout.strip()))])
    entry["body"].update(endpoint=stranger, person="intruder", machine="intruder")
    forged["admissions"][stranger] = forged["members"][stranger] = entry
    flood = []
    for i in range(1500):  # Under the 4 MiB frame limit, so it is read, not dropped.
        s = copy.deepcopy(presence["sessions"][0])
        s.update(name=f"flood-{i}-" + "n" * 100, address=f"{b.person}/flood-{i}", person=b.person,
                 machine="test-b", doing="d" * 1000)
        flood.append(s)
    later = {
        "state_renamed_unsigned": {"t": "state", "state": renamed},
        "state_forged_member": {"t": "state", "state": forged},
        "presence_flood": {"t": "presence", "presence": dict(sessions=flood, known=["k" * 200] * 2000,
                                                             features=presence.get("features", []))},
    }
    tampered = {}
    for name, frame in later.items():
        after = wire_message(b, a, body=f"good after {name}")
        seen = {}
        def look():
            time.sleep(4)
            seen["who_s"] = latency(a)
            who = a.api.call("who")
            seen["sessions_shown"] = sum(1 for s in who["sessions"] if s["person"] == b.person)
            seen["longest_name"] = max((len(s["name"]) for s in who["sessions"]), default=0)
        watcher = threading.Thread(target=look)
        watcher.start()
        frames, end = probe(helper, a, b, framed(frame, after), listen=8, finish=False, answered=True)
        watcher.join()
        tampered[name] = dict(link_end=end, good_after=record(a, after["msg"]["id"]), **seen)
    team_after = a.api.call("team")
    who_all = a.api.call("who", all=True)
    tampered.update(team_name=team_after.get("name"),
                    intruder_listed=stranger in json.dumps(team_after) or stranger in json.dumps(who_all)
                    or "intruder" in json.dumps(who_all))
    a_log = a.logs()
    b.start()
    connected(a, b)
    ledger = Ledger()
    ledger.send(team.terminal(b), b, a, f"{a.person}/empty", "B again, after the probes")
    after = ledger.settle(60)
    findings = []
    if body and body[0][0] > 64 * 1024:
        findings.append(f"a teammate's {body[0][0]}-byte body was stored; local sends stop at 64 KiB")
    if escaped:
        findings.append(f"files outside the inbox folder: {escaped}")
    if tampered["intruder_listed"]:
        findings.append("a forged roster entry was taken in")
    if team_after.get("name") != team_before.get("name"):
        findings.append("an unsigned team-name change was taken in")
    if messages["duplicate_rows"] != 1:
        findings.append("a repeated message id was kept twice")
    for name, t in [("messages", messages), *((k, v) for k, v in tampered.items() if isinstance(v, dict))]:
        if t["link_end"] != "open":
            findings.append(f"{name}: the link ended on frames that could be refused: {t['link_end']}")
    return dict(unreadable=unreadable, messages=messages, tampered=tampered, a_usage=usage(a), a_who_s=latency(a),
                b_after=after,
                log_lines=[l for l in a_log.splitlines() if "disconnected:" in l or "ignoring" in l][-20:],
                findings=findings,
                bug=bool(findings) or lossy(after) or not all(u["a_alive"] for u in unreadable.values()))


# --- 4. a database another process holds ------------------------------------------------------------------------------

def hold_database(peer, seconds, started):
    with closing(sqlite3.connect(peer.state / "network.db", timeout=1, isolation_level=None)) as db:
        db.execute("BEGIN IMMEDIATE")
        started.set()
        time.sleep(seconds)
        db.execute("ROLLBACK")


def watch_latency(peer, stop, samples):
    while not stop.is_set():
        samples.append(latency(peer, timeout=40))
        stop.wait(0.5)


def sqlite_lock(team):
    a, b = team.a, team.b
    observations = []
    for side, seconds in (("receiver", 2), ("receiver", 8), ("receiver", 20), ("sender", 8)):
        locked, other = (b, a) if side == "receiver" else (a, b)
        team.terminal(a)  # Registered before the lock: registering writes too.
        ledger, held, stop, samples, others = Ledger(), threading.Event(), threading.Event(), [], []
        # The message goes once the daemon's own writes have given up on the lock (SQLite waits 5 seconds), so it is
        # the one that waits, for `seconds`.
        holder = threading.Thread(target=hold_database, args=(locked, seconds + 6, held))
        holder.start()
        held.wait(5)
        time.sleep(6)
        watchers = [threading.Thread(target=watch_latency, args=(locked, stop, samples)),
                    threading.Thread(target=watch_latency, args=(other, stop, others))]
        for w in watchers:
            w.start()
        started = time.monotonic()
        ledger.send(team.terminal(a), a, b, f"{b.person}/empty", f"while the {side} database is locked {seconds}s")
        reply_s = round(time.monotonic() - started, 2)
        holder.join()
        time.sleep(2)
        stop.set()
        for w in watchers:
            w.join()
        # Long enough for the sender's 30-second outbox flush.
        summary = ledger.settle(70)
        answered = [s for s in samples if s is not None]
        observations.append(dict(
            locked=side, seconds=seconds, send_reply_s=reply_s, sent=ledger.sent, send_errors=ledger.failed,
            fates=[ledger.fate(m) for m in ledger.sent],
            locked_side_api_max_s=max(answered) if answered else None, locked_side_api_unanswered=samples.count(None),
            other_side_api_max_s=max([s for s in others if s is not None], default=None),
            alive=dict(a=a.alive(), b=b.alive()), lost=lossy(summary, errors_expected=side == "sender")))
    return dict(observations=observations, bug=any(o["lost"] for o in observations))


# --- 5. read-only and full storage ------------------------------------------------------------------------------------

def readonly_storage(team):
    a, b = team.a, team.b
    result = {}
    # a. The folder attachments are saved in can't be written. The daemon makes it 0700 again itself, so a mode
    # alone doesn't stop it: the folder is made immutable (macOS and BSD flags; without them, only the mode).
    inbox = b.state / "inbox"
    inbox.mkdir(exist_ok=True)
    mode = inbox.stat().st_mode & 0o777
    immutable = shutil.which("chflags") is not None
    ledger = Ledger()
    try:
        inbox.chmod(0o500)
        if immutable:
            subprocess.run(["chflags", "uchg", str(inbox)], check=True)
        ledger.send(team.terminal(a), a, b, f"{b.person}/empty", "attachment while inbox folder is read-only",
                    [dict(name="fixture.txt", content="disposable fixture\n")])
        time.sleep(3)
        during = [ledger.fate(m) for m in ledger.sent]
    finally:
        if immutable:
            subprocess.run(["chflags", "nouchg", str(inbox)], check=True)
        inbox.chmod(mode)
    retry = ledger.settle(70)
    later = Ledger()
    later.send(team.terminal(a), a, b, f"{b.person}/empty", "attachment after the folder is writable again",
               [dict(name="fixture.txt", content="restored\n")])
    after = later.settle(60)
    result["inbox_folder_read_only"] = dict(immutable=immutable, during=during, after_restore=retry,
                                            new_message=after, b_alive=b.alive(), lost=lossy(retry) or lossy(after))
    # b. The database files turn read-only, then the daemon restarts on them.
    b.kill(signal.SIGTERM)
    files = [p for p in b.state.glob("network.db*")]
    modes = {p: p.stat().st_mode & 0o777 for p in files}
    ledger = Ledger()
    try:
        for p in files:
            p.chmod(0o400)
        b.start(wait=False)
        time.sleep(5)
        state = dict(alive=b.alive(), who_s=latency(b, timeout=10), log=b.logs()[-600:])
        if b.alive():
            ledger.send(team.terminal(a), a, b, f"{b.person}/empty", "while B's database is read-only")
            time.sleep(15)
            state["fates"] = [ledger.fate(m) for m in ledger.sent]
    finally:
        for p, m in modes.items():
            p.chmod(m)
    if b.alive():
        b.kill(signal.SIGTERM)
    b.start()
    connected(a, b)
    retry = ledger.settle(70)
    state.update(after_restore=retry, lost=lossy(retry))
    result["database_read_only_at_start"] = state
    # c. The whole state folder read-only at start.
    b.kill(signal.SIGTERM)
    mode = b.state.stat().st_mode & 0o777
    try:
        b.state.chmod(0o500)
        b.start(wait=False)
        time.sleep(5)
        result["state_folder_read_only_at_start"] = dict(alive=b.alive(), exit=b.p.poll(), log=b.logs()[-400:])
    finally:
        b.state.chmod(mode)
    if b.alive():
        b.kill(signal.SIGTERM)
    b.start()
    connected(a, b)
    result["bug"] = any(v.get("lost") for v in result.values() if isinstance(v, dict))
    return result


def disk_full(team):
    a, b = team.a, team.b
    if sys.platform != "darwin" or not shutil.which("hdiutil"):
        return dict(skip="the disk image needs macOS hdiutil")
    image, mount = b.root / "small.dmg", b.root / "vol"
    mount.mkdir()
    subprocess.run(["hdiutil", "create", "-size", "48m", "-fs", "HFS+", "-volname", "rnfault", "-layout", "NONE",
                    str(image)], check=True, capture_output=True)
    subprocess.run(["hdiutil", "attach", str(image), "-mountpoint", str(mount), "-nobrowse", "-noautoopen"],
                   check=True, capture_output=True)
    home, log = b.env["REASON_NETWORK_HOME"], b.log
    result = {}
    try:
        b.kill(signal.SIGTERM)
        shutil.copytree(b.state, mount / "network", symlinks=True, ignore=shutil.ignore_patterns("network.sock"))
        b.env["REASON_NETWORK_HOME"] = str(mount / "network")
        b.state = mount / "network"
        # Its log on that disk too, as the service's is.
        b.log = (mount / "daemon.log").open("a")
        b.start()
        connected(a, b)
        team.terminals.pop(b.person, None)
        team.terminal(a), team.terminal(b)  # Registering writes too: before the disk fills.
        filler = mount / "filler"
        fd = os.open(filler, os.O_WRONLY | os.O_CREAT, 0o600)
        try:
            for size in (1 << 20, 1 << 12, 1 << 9):
                while True:
                    try:
                        os.write(fd, b"\0" * size)
                    except OSError as error:
                        expect(error.errno in (errno.ENOSPC, errno.EDQUOT), error)
                        break
        finally:
            os.close(fd)
        result["free_bytes_left"] = shutil.disk_usage(mount).free
        ledger = Ledger()
        for i in range(3):
            ledger.send(team.terminal(a), a, b, f"{b.person}/empty", f"while B's disk is full {i}")
        ledger.send(team.terminal(a), a, b, f"{b.person}/empty", "file while B's disk is full",
                    [dict(name="fixture.txt", content="y" * 4096)])
        b_side = Ledger()
        b_side.send(team.terminal(b), b, a, f"{a.person}/empty", "B sends while its disk is full")
        time.sleep(10)
        result["full"] = dict(fates=[ledger.fate(m) for m in ledger.sent], b_alive=b.alive(), b_who_s=latency(b),
                              b_send=dict(sent=b_side.sent, errors=b_side.failed))
        filler.unlink()
        retry = ledger.settle(70)
        later = Ledger()
        later.send(team.terminal(a), a, b, f"{b.person}/empty", "after space is freed")
        after = later.settle(60)
        result["freed"] = dict(retried=retry, new_message=after, b_alive=b.alive(), reconnected_s=connected(a, b))
        result["bug"] = lossy(retry) or lossy(after) or not result["full"]["b_alive"]
    finally:
        if (mount / "daemon.log").exists():
            result["log_on_full_disk_tail"] = (mount / "daemon.log").read_text(errors="replace")[-3000:]
        if b.alive():
            b.kill(signal.SIGTERM)
        b.log.close()
        b.log = log
        state = Path(home)
        if (mount / "network" / "network.db").exists():
            shutil.rmtree(state)
            shutil.copytree(mount / "network", state, symlinks=True, ignore=shutil.ignore_patterns("network.sock"))
        b.env["REASON_NETWORK_HOME"], b.state = home, state
        subprocess.run(["hdiutil", "detach", str(mount), "-force"], capture_output=True)
        b.start()
        connected(a, b)
    return result


# --- 6. SIGTERM, restarts and the daemon lock -------------------------------------------------------------------------

def pickers_running(suite):
    out = subprocess.run(["ps", "-axo", "pid=,command="], capture_output=True, text=True).stdout
    return [line.strip() for line in out.splitlines() if str(suite.bin / "codex") in line and "--output-schema" in line]


def sigterm_during_pick(team, delay_file):
    a, b = team.a, team.b
    first, second = Consumer(b, "active", "pick-one"), Consumer(b, "active", "pick-two")
    delay_file.write_text("12")
    ledger = Ledger()
    try:
        mid = ledger.send(team.terminal(a), a, b, f"{b.person}/active", "a model picks while B gets SIGTERM")
        expect(mid, ledger.failed)
        until(lambda: record(b, mid), lambda v: v and v["status"] == "routing", "message waiting on the picker", 30)
        time.sleep(1)
        b.kill(signal.SIGTERM)
        orphans = pickers_running(team.suite)
        leftovers = [p.name for p in (b.root / "tmp").glob("reason-network-pick-*")]
    finally:
        delay_file.write_text("0")
    b.start()
    for c in (first, second):
        c.connect()
    connected(a, b)
    placed = until(lambda: (first.drain(), second.drain(), record(b, mid))[2],
                   lambda v: v and (v["session"] or v["status"] == "inbox"), "placed after restart", 90)
    for _ in range(5):
        first.drain()
        second.drain()
        time.sleep(1)
    taken = first.seen.count(mid) + second.seen.count(mid)
    time.sleep(13)  # The orphaned picker's own sleep.
    return dict(record_after=placed, taken=taken, handed=handed(b, mid), orphan_pickers_after_sigterm=orphans,
                orphans_later=pickers_running(team.suite), pick_folders_left=leftovers,
                picks=sum(1 for c in b.commands() if "--output-schema" in c),
                sender=record(a, mid), bug=taken > 1 or (taken == 0 and placed["status"] != "inbox"))


class Strays:
    """Processes a case starts besides the two daemons, and daemons those start: each is noted as it starts, and all
    are stopped and waited for however the case ends (and again when the run ends). Only what can still be told to be
    one of them is signalled: a daemon a client started is checked by its program first (its pid, once it exited, may
    be anyone's), and what has exited is let go of."""

    def __init__(self):
        self.procs, self.pids = [], {}

    def popen(self, *args, **kwargs):
        p = subprocess.Popen(*args, **kwargs)
        self.procs.append(p)
        return p

    def note(self, pids, program):
        """Daemons found running `program`, started by a client, so not our children."""
        for pid in pids:
            self.pids[pid] = program

    @staticmethod
    def runs(pid, program):
        """Whether `pid` still runs `program`."""
        out = subprocess.run(["ps", "-o", "command=", "-p", str(pid)], capture_output=True, text=True).stdout.split()
        return bool(out) and os.path.realpath(out[0]) == os.path.realpath(program)

    def alive(self):
        # Our children's pids aren't reused until we reap them, which poll() does once they exit.
        children = {p.pid for p in self.procs if p.poll() is None}
        return sorted(children | {pid for pid, program in self.pids.items() if self.runs(pid, program)})

    def stop(self):
        for p in self.procs:
            p.kill()  # Nothing, once reaped.
        for pid, program in self.pids.items():
            if self.runs(pid, program):
                try:
                    os.kill(pid, signal.SIGKILL)
                except ProcessLookupError:
                    pass
        for p in self.procs:
            try:
                p.wait(10)
            except subprocess.TimeoutExpired:
                pass
        # Daemons a client started aren't our children: their parent reaps them.
        end = time.monotonic() + 10
        while self.alive() and time.monotonic() < end:
            time.sleep(0.2)
        left = self.alive()
        self.procs = [p for p in self.procs if p.pid in left]
        self.pids = {pid: program for pid, program in self.pids.items() if pid in left}
        return left


def strays_self_test():
    """Stopping twice, or a noted pid that is now another program's, signals nothing that isn't the test's."""
    sleep = shutil.which("sleep")
    strays = Strays()
    child = strays.popen([sleep, "60"])
    daemon = subprocess.Popen([sleep, "61"])  # A daemon a client started: not the strays' child.
    other = subprocess.Popen([sleep, "62"])  # Has the pid a noted daemon had: someone else's now.
    try:
        strays.note([daemon.pid], sleep)
        strays.note([other.pid], "/nonexistent/reason-network")
        expect(strays.stop() == [], "a noted process survived stop()")
        expect(child.poll() is not None and daemon.wait(5) == -signal.SIGKILL, "stop() left a noted process running")
        expect(other.poll() is None, "stop() signalled a pid it couldn't tell was the test's")
        expect(not strays.procs and not strays.pids, "stop() kept what had exited")
        # Stopped again (as the run's end does after a case's): nothing is left to signal.
        expect(strays.stop() == [] and other.poll() is None, "a second stop() signalled someone")
    finally:
        for p in (child, daemon, other):
            if p.poll() is None:
                p.kill()
            p.wait(5)


STRAYS = Strays()


def daemons_racing(team):
    b = team.b
    home = team.suite.root / "race"
    home.mkdir()
    state = home / "network"
    env = dict(b.env, REASON_NETWORK_HOME=str(state), HOME=str(home))
    def holders():
        out = subprocess.run(["lsof", "-nP", "-Fp", str(state / "daemon.lock")], capture_output=True, text=True,
                             timeout=15).stdout
        return {int(line[1:]) for line in out.splitlines() if line.startswith("p")}
    def healthy():
        try:
            with closing(socket.socket(socket.AF_UNIX)) as s:
                s.settimeout(10)
                s.connect(str(state / "network.sock"))
                s.sendall(b'{"id":1,"op":"who"}\n')
                return bool(json.loads(s.makefile("rb").readline())["ok"])
        except (OSError, ValueError, KeyError):
            return False
    def launch(n, round_):
        logs = [home / f"round{round_}-{i}.log" for i in range(n)]
        procs = []
        for log in logs:
            with log.open("w") as out:
                procs.append(STRAYS.popen([b.binary, "daemon"], env=env, cwd=home, stdin=subprocess.DEVNULL,
                                          stdout=out, stderr=out, preexec_fn=nofile, start_new_session=True))
        time.sleep(6)
        alive = [p for p in procs if p.poll() is None]
        exits = [(p.returncode, log.read_text().strip()[-200:]) for p, log in zip(procs, logs) if p.poll() is not None]
        return alive, exits
    try:
        rounds = []
        for round_, n in enumerate((8, 6)):
            alive, exits = launch(n, round_)
            lock = state / "daemon.lock"
            holder = lock.read_text().strip() if lock.exists() else None
            rounds.append(dict(started=n, alive=len(alive), exit_codes=sorted({e[0] for e in exits}),
                               messages=sorted({re.sub(r"^\[\d+\] ", "", e[1]) for e in exits}),
                               lock_files=[p.name for p in state.iterdir() if "lock" in p.name],
                               lock_holder_is_alive=bool(alive) and holder == str(alive[0].pid),
                               socket_ok=bool(alive) and healthy()))
            for p in alive:
                p.send_signal(signal.SIGKILL)  # The next round starts on a lock file a dead daemon wrote.
                p.wait(10)
        # Clients starting the daemon on demand, all at once, with none running. (`team`: `who` from an agent's
        # shell outside a registered project stops before it connects.)
        clients = [STRAYS.popen([b.binary, "team"], env=env, cwd=home, stdin=subprocess.DEVNULL,
                                stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True) for _ in range(8)]
        outputs = [c.communicate(timeout=90) for c in clients]
        time.sleep(3)
        owned = holders()
        STRAYS.note(owned, b.binary)
        on_demand = dict(clients=8, client_exits=sorted({c.returncode for c in clients}),
                         client_said=sorted({o[0][-200:] for o in outputs}), daemons_holding_lock=len(owned),
                         socket_ok=bool(owned) and healthy())
        # A second daemon on B's live state folder leaves B's socket alone.
        second = STRAYS.popen([b.binary, "daemon"], env=b.env, cwd=b.root, stdin=subprocess.DEVNULL,
                              stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, preexec_fn=nofile)
        said = second.communicate(timeout=15)[0]
        live = dict(second_exit=second.returncode, said=re.sub(r"^\[\d+\] ", "", said.strip())[-200:],
                    b_alive=b.alive(), b_who_s=latency(b))
    finally:
        STRAYS.note(holders(), b.binary)
        left = STRAYS.stop()
    bug = any(r["alive"] != 1 or not r["socket_ok"] for r in rounds) or on_demand["daemons_holding_lock"] != 1 \
        or not live["b_alive"] or live["b_who_s"] is None or bool(left)
    return dict(rounds=rounds, on_demand=on_demand, second_on_live_state=live, processes_left=left, bug=bug)


def launchd_sigterm(team):
    a, b = team.a, team.b
    if sys.platform != "darwin" or not shutil.which("launchctl"):
        return dict(skip="launchd is macOS only")
    label = "dev.reason-network.fault-" + uuid.uuid4().hex
    domain = f"gui/{os.getuid()}"
    target = domain + "/" + label
    plist = b.root / "test-launchd.plist"
    # Only this test's constructed environment goes in the job.
    environment = {k: v for k, v in b.env.items() if k.startswith("REASON_NETWORK_") or k in (
        "HOME", "USERPROFILE", "PATH", "TMPDIR", "XDG_CONFIG_HOME", "XDG_DATA_HOME", "XDG_CACHE_HOME",
        "CLAUDE_CONFIG_DIR", "CODEX_HOME", "CURSOR_CONFIG_DIR", "GH_CONFIG_DIR", "GH_PROMPT_DISABLED",
        "E2E_COMMAND_LOG", "E2E_GH_VERSION", "DBUS_SESSION_BUS_ADDRESS", "GIT_CONFIG_GLOBAL", "GIT_CONFIG_NOSYSTEM")}
    plist.write_bytes(plistlib.dumps(dict(
        Label=label, ProgramArguments=[b.binary, "daemon"], EnvironmentVariables=environment,
        WorkingDirectory=str(b.root), RunAtLoad=True, KeepAlive=True, ThrottleInterval=1,
        StandardOutPath=str(b.root / "launchd.log"), StandardErrorPath=str(b.root / "launchd.log"),
        SoftResourceLimits=dict(NumberOfFiles=256), HardResourceLimits=dict(NumberOfFiles=256))))
    b.kill(signal.SIGTERM)
    def pid():
        out = subprocess.run(["launchctl", "print", target], capture_output=True, text=True, timeout=10).stdout
        found = re.search(r"\bpid = (\d+)", out)
        return int(found[1]) if found else None
    def api():
        try:
            return Local(b)
        except (FileNotFoundError, ConnectionRefusedError):
            return None
    bootstrapped = False
    try:
        result = subprocess.run(["launchctl", "bootstrap", domain, str(plist)], capture_output=True, text=True,
                                timeout=20)
        if result.returncode:
            return dict(skip="isolated launchd job unavailable: " + result.stderr.strip())
        bootstrapped = True
        before = until(pid, bool, "test launchd PID", 20)
        b.api = until(api, bool, "test launchd socket", 30)
        connected(a, b)
        ledger = Ledger()
        first = ledger.send(team.terminal(a), a, b, f"{b.person}/empty", "durable before SIGTERM")
        until(lambda: record(b, first), bool, "kept before SIGTERM")
        os.kill(before, signal.SIGTERM)
        after = until(pid, lambda v: v and v != before, "launchd restarted the disposable daemon", 30)
        b.api = until(api, bool, "restarted launchd socket", 30)
        team.terminals.pop(b.person, None)
        connected(a, b)
        ledger.send(team.terminal(a), a, b, f"{b.person}/empty", "after the launchd restart")
        summary = ledger.settle(60)
        integrity = sql(b, "PRAGMA integrity_check")
        return dict(before_pid=before, after_pid=after, ledger=summary, integrity=integrity[0][0],
                    bug=lossy(summary) or integrity != [("ok",)])
    finally:
        for client in b.clients:
            client.close()
        b.clients.clear()
        team.terminals.pop(b.person, None)
        if bootstrapped:
            result = subprocess.run(["launchctl", "bootout", target], capture_output=True, text=True, timeout=20)
            expect(result.returncode == 0, "failed to remove the disposable launchd job: " + result.stderr)
            until(pid, lambda v: v is None, "disposable launchd job removed", 20)
        b.start()
        connected(a, b)


# --- 7. clock jumps ---------------------------------------------------------------------------------------------------

def with_clock(peer, library, offset_file):
    peer.kill(signal.SIGTERM)
    offset_file.write_text("0")
    peer.env.update(DYLD_INSERT_LIBRARIES=str(library), FAULT_CLOCK_FILE=str(offset_file))
    peer.start()


def without_clock(peer):
    peer.kill(signal.SIGTERM)
    peer.env.pop("DYLD_INSERT_LIBRARIES", None)
    peer.env.pop("FAULT_CLOCK_FILE", None)
    peer.start()


def clock_receiver(team, library):
    a, b = team.a, team.b
    if not library:
        return dict(skip="the clock interposer needs macOS and clang")
    offset = b.root / "clock-offset"
    with_clock(b, library, offset)
    observations = []
    try:
        connected(a, b)
        for seconds in (3600, -3600, 8 * 86400, -2 * 86400, 0):
            offset.write_text(str(seconds))
            time.sleep(3)
            ledger = Ledger()
            mid = ledger.send(team.terminal(a), a, b, f"{b.person}/empty", f"receiver clock {seconds:+d}s")
            summary = ledger.settle(60)
            at = sql(b, "SELECT at FROM message_status WHERE message_id=? ORDER BY seq", (mid,))
            observations.append(dict(offset_s=seconds, receiver_stamp_minus_now_s=round(at[0][0] / 1000 - time.time())
                                     if at else None, connected=online(a, b), ledger=summary))
    finally:
        offset.write_text("0")
        without_clock(b)
        connected(a, b)
    expect(all(o["receiver_stamp_minus_now_s"] is None or abs(o["receiver_stamp_minus_now_s"] - o["offset_s"]) < 15
               for o in observations), "the clock interposer didn't take")
    return dict(observations=observations, bug=any(lossy(o["ledger"]) for o in observations))


def burst(team, n, label):
    """More than the receiver's 60 a minute: the rest are told to retry and stay in the outbox."""
    a, b = team.a, team.b
    ledger = Ledger()
    for i in range(n):
        ledger.send(team.terminal(a), a, b, f"{b.person}/empty", f"{label} {i}")
    retried = [m["id"] for m in ledger.sent if m["state"] == "retry" or queued(a, m["id"])]
    return ledger, retried


def drained(ledger, ids, timeout):
    started = time.monotonic()
    while time.monotonic() - started < timeout:
        if all(record(ledger.sent[0]["receiver"], mid) for mid in ids):
            return round(time.monotonic() - started, 1)
        time.sleep(1)
    return None


def clock_sender(team, library):
    a, b = team.a, team.b
    if not library:
        return dict(skip="the clock interposer needs macOS and clang")
    offset = a.root / "clock-offset"
    result = {}
    # Control: retries go out at the 30-second flush once the receiver's minute passes.
    ledger, retried = burst(team, 66, "control burst")
    result["control"] = dict(retried=len(retried), delivered_after_s=drained(ledger, retried, 150))
    time.sleep(65)
    with_clock(a, library, offset)
    team.terminals.pop(a.person, None)
    try:
        connected(a, b)
        # The sender's clock runs an hour ahead while it sends, then is put right.
        offset.write_text("3600")
        time.sleep(2)
        ledger, retried = burst(team, 66, "burst sent an hour ahead")
        offset.write_text("0")
        stuck_s = drained(ledger, retried, 150)
        reconnect = None
        if stuck_s is None:
            b.restart()
            connected(a, b)
            reconnect = drained(ledger, retried, 60)
        result["ahead_then_corrected"] = dict(retried=len(retried), delivered_within_150s=stuck_s is not None,
                                              delivered_after_peer_reconnect_s=reconnect,
                                              summary=ledger.summary())
        # A week passes on the sender's clock (wrongly) while a message waits for an offline peer.
        b.kill(signal.SIGTERM)
        until(lambda: online(a, b), lambda v: not v, "A sees B offline", 60)
        week = Ledger()
        mid = week.send(team.terminal(a), a, b, f"{b.person}/empty", "queued, then the clock jumps 8 days")
        offset.write_text(str(8 * 86400))
        time.sleep(2)
        b.start()
        connected(a, b)
        time.sleep(5)
        offset.write_text("0")
        summary = week.settle(45)
        result["week_jump_while_queued"] = dict(id=mid, sender=record(a, mid), receiver=record(b, mid),
                                                lost=lossy(summary))
    finally:
        offset.write_text("0")
        without_clock(a)
        team.terminals.pop(a.person, None)
        connected(a, b)
    ahead = result["ahead_then_corrected"]
    result["bug"] = result["control"]["delivered_after_s"] is None or not ahead["delivered_within_150s"] \
        or lossy(ahead["summary"]) or result["week_jump_while_queued"]["lost"]
    return result


# --- 8. the local socket ----------------------------------------------------------------------------------------------

def local_frames(team):
    a = team.a
    with closing(socket.socket(socket.AF_UNIX)) as client:
        client.settimeout(10)
        client.connect(str(a.state / "network.sock"))
        stream = client.makefile("rwb")
        replies = []
        for frame in (b"{\n", b'{"op":"bogus"}\n', b"[]\n", b'{"id":7,"op":"who"}\n'):
            stream.write(frame)
            stream.flush()
            replies.append(json.loads(stream.readline()))
        stream.close()
    before = usage(a)
    sent, closed = 0, None
    with closing(socket.socket(socket.AF_UNIX)) as held:
        held.settimeout(30)
        held.connect(str(a.state / "network.sock"))
        # 64 MiB with no line end: bounded, so the probe can't take the host's memory.
        try:
            for _ in range(64):
                held.sendall(b"x" * (1 << 20))
                sent += 1 << 20
        except OSError as error:
            closed = repr(error)
        time.sleep(1)
        during = usage(a)
        who_s = latency(a)
    time.sleep(2)
    after = usage(a)
    grew = during["rss_kib"] - before["rss_kib"]
    return dict(malformed_replies=replies[:3], good_after_bad=replies[3].get("ok"), unterminated_bytes_sent=sent,
                daemon_closed_it=closed, rss_kib=dict(before=before["rss_kib"], during=during["rss_kib"],
                                                      after_close=after["rss_kib"]),
                who_s_while_held=who_s, bug=grew > 32 * 1024 or not a.alive())


# --- running it -------------------------------------------------------------------------------------------------------

CASES = ("relay_outage", "peer_flapping", "malformed_peer_frames", "sqlite_lock", "readonly_storage", "disk_full",
         "sigterm_during_pick", "daemons_racing", "launchd_sigterm", "clock_receiver", "clock_sender", "local_frames")


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--output", type=Path)
    parser.add_argument("--only", nargs="*", choices=CASES)
    parser.add_argument("--relay-bin", help="an iroh-relay binary with --dev, instead of building one")
    parser.add_argument("--binary", type=Path, help="the reason-network to test (default: target/debug's)")
    parser.add_argument("--keep", action="store_true")
    parser.add_argument("--strict", action="store_true")
    parser.add_argument("--self-test", action="store_true", help="only check the helpers that stop processes")
    args = parser.parse_args()
    # Every run first: what stops processes must stop only the test's own.
    strays_self_test()
    if args.self_test:
        print(json.dumps(dict(self_test="ok")), flush=True)
        return
    if not args.output:
        parser.error("--output is required")
    global BINARY
    BINARY = (args.binary or BINARY).resolve()
    output = args.output.resolve()
    output.mkdir(parents=True, exist_ok=True)
    root = Path(tempfile.mkdtemp(prefix="rnf-", dir="/tmp"))
    suite = Suite(root, relay_bin=args.relay_bin)
    results = dict(started=time.strftime("%Y-%m-%dT%H:%M:%S%z"), binary=str(BINARY), commit=subprocess.run(
        ["git", "rev-parse", "HEAD"], cwd=ROOT, capture_output=True, text=True).stdout.strip())
    relay = suite.relay
    signal.signal(signal.SIGTERM, lambda s, f: (_ for _ in ()).throw(KeyboardInterrupt()))
    wanted = args.only or CASES
    def save_results():
        (output / "faults.json").write_text(json.dumps(results, indent=2, default=str))
    try:
        delay = picker(suite)
        helper = compile_probe(root)
        library = None
        if sys.platform == "darwin" and shutil.which("clang"):
            library = root / "clock.dylib"
            subprocess.run(["clang", "-Wall", "-Werror", "-dynamiclib", "-o", str(library),
                            str(Path(__file__).with_name("fault_clock.c"))], check=True, capture_output=True)
        team = Team(suite, relay)
        run = {
            "relay_outage": lambda: relay_outage(team),
            "peer_flapping": lambda: peer_flapping(team),
            "malformed_peer_frames": lambda: malformed_peer_frames(team, helper),
            "sqlite_lock": lambda: sqlite_lock(team),
            "readonly_storage": lambda: readonly_storage(team),
            "disk_full": lambda: disk_full(team),
            "sigterm_during_pick": lambda: sigterm_during_pick(team, delay),
            "daemons_racing": lambda: daemons_racing(team),
            "launchd_sigterm": lambda: launchd_sigterm(team),
            "clock_receiver": lambda: clock_receiver(team, library),
            "clock_sender": lambda: clock_sender(team, library),
            "local_frames": lambda: local_frames(team),
        }
        for name in wanted:
            started = time.monotonic()
            try:
                team.heal()
                results[name] = run[name]()
            except Exception:
                results[name] = dict(error=traceback.format_exc())
            results[name]["seconds"] = round(time.monotonic() - started, 1)
            save_results()
            print(json.dumps(dict(case=name, bug=results[name].get("bug"), skip=results[name].get("skip"),
                                  error="error" in results[name], seconds=results[name]["seconds"])), flush=True)
    finally:
        for p in suite.peers:
            (output / (p.person + ".log")).write_text(p.logs())
        try:
            suite.close()
        except AssertionError as error:
            results["cleanup_error"] = repr(error)
        strays = STRAYS.stop()
        if relay:
            relay.stop()
            relay.log.close()
        if (root / "relay.log").exists():
            shutil.copy(root / "relay.log", output / "relay.log")
        stopped = all(p.p.poll() is not None for p in suite.peers) and not strays
        # A process still running keeps its folder: removing it from under it would hide that it is still running.
        if not args.keep and stopped:
            shutil.rmtree(root, ignore_errors=True)
        results["cleanup"] = dict(daemons_stopped=stopped, processes_left=strays,
                                  temporary_root_removed=not root.exists())
        save_results()
    failed = any(isinstance(r, dict) and "error" in r for r in results.values()) \
        or not results["cleanup"]["daemons_stopped"]
    bugs = [k for k, r in results.items() if isinstance(r, dict) and r.get("bug")]
    print(json.dumps(dict(errors=failed, bugs=bugs)), flush=True)
    raise SystemExit(1 if failed or (args.strict and bugs) else 0)


if __name__ == "__main__":
    main()
