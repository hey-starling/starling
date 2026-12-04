"""Two disposable daemons under RLIMIT_NOFILE=256, with session churn and GUI polling.

    cargo build --locked
    python3 tests/e2e/soak.py --minutes 31 --output /absolute/path/to/results

Unix only; standard library only. Uses acceptance.py's isolated HOME, test signing
key, fake notification commands and disposable team. Never invokes setup, touches
the real daemon, calls a real model, or changes the system clock. Internet is needed
only to build the loopback relay the first time. Output contains metrics and message IDs,
not the temporary team's keys. Temporary homes are removed after owned children
stop, even on failure. --keep retains them explicitly for diagnosis.

The default 40 live sessions are half Claude Code, half Codex. Every 30 seconds
four leave and four new sessions join. Both machines send every two seconds;
traffic cycles through session, model-selected project and empty-project inbox
delivery. Attachments accompany every tenth cycle. Each fake host writes actual
transcript evidence after consuming messages. GUI pages poll every second.
Unknown target names may wait up to 60 seconds for presence; final outboxes and
message histories get up to 90 seconds to drain before the run is judged.
"""

import argparse
from contextlib import closing
import csv
import hashlib
import json
import math
import os
from pathlib import Path
import re
import resource
import shutil
import signal
import socket
import sqlite3
import subprocess
import tempfile
import time

from acceptance import Agent, Gui, Local, Peer, Suite, expect, save, until
from proofs import proof


def nofile():
    resource.setrlimit(resource.RLIMIT_NOFILE, (256, 256))


class LimitedPeer(Peer):
    def start(self):
        self.p = subprocess.Popen([self.binary, "daemon"], env=self.env, cwd=self.root,
                                  stdin=subprocess.DEVNULL, stdout=self.log, stderr=self.log,
                                  preexec_fn=nofile, start_new_session=True)
        self.children.append(self.p)

        def connect():
            expect(self.p.poll() is None, f"isolated daemon exited: {self.logs()[-2500:]}")
            try:
                return Local(self)
            except (FileNotFoundError, ConnectionRefusedError):
                return None

        self.api = until(connect, bool, "limited daemon socket", 30)


class Host(Agent):
    def __init__(self, peer, index):
        agent = "claude-code" if index % 2 else "codex"
        super().__init__(peer, "active", f"host-{index}", agent)
        self.transcript = peer.home / "transcripts" / (self.session_id + ".jsonl")
        self.transcript.parent.mkdir(exist_ok=True)
        self.transcript.write_text("")
        self.call("hook", agent=agent, event="doing", session_id=self.session_id,
                  cwd=str(self.cwd), mail=False, transcript=str(self.transcript))

    def consume(self):
        messages = self.call("inbox", key=self.key, peek=True)["messages"]
        if not messages:
            return []
        ids = [m["id"] for m in messages]
        self.call("delivered", key=self.key, ids=ids, via="pull")
        with self.transcript.open("a") as out:
            for mid in ids:
                row = dict(type="user", message=dict(content=mid), origin=dict(kind="peer"))
                # Its model going on from it, which is what makes it seen.
                went_on = dict(type="assistant", message=dict(role="assistant", content=[dict(type="text", text="ok")]))
                if self.agent == "codex":
                    row = dict(type="response_item", payload=dict(type="message", role="user",
                               content=[dict(type="input_text", text=mid)]))
                    went_on = dict(type="response_item", payload=dict(type="reasoning", summary=[]))
                out.write(json.dumps(row) + "\n")
                out.write(json.dumps(went_on) + "\n")
        return ids

    def leave(self):
        ids = self.consume()
        self.call("hook", agent=self.agent, event="end", session_id=self.session_id, mail=False)
        self.close()
        self.peer.clients.remove(self)
        return ids


def pair(suite):
    peers = [LimitedPeer(suite, person, machine) for person, machine in
             (("soak-a", "test-a"), ("soak-b", "test-b"))]
    a, b = peers
    endpoints = [p.cli("endpoint").stdout.strip() for p in peers]
    expect(all(re.fullmatch(r"[0-9a-f]{64}", ep) for ep in endpoints), endpoints)
    a.api.call("create_team", name="disposable-soak", person=a.person, relay=suite.relay.url,
               proof=proof("soak-a", a.person, endpoints[0]))
    a.restart_after_membership()
    b.api.call("join", ticket=a.api.call("link")["url"], person=b.person,
               proof=proof("soak-b", b.person, endpoints[1]))
    b.restart_after_membership()
    connected(a, b)
    return peers


def connected(a, b):
    for p, other in ((a, b), (b, a)):
        until(lambda: p.api.call("who"), lambda v: any(
            m["person"] == other.person and m["online"] for m in v["machines"]),
            "disposable peer connected", 90)


def picker(suite):
    path = suite.bin / "codex"
    path.write_text(f'''#!{os.sys.executable}
import json, os, sys
from pathlib import Path
if sys.argv[1:] == ["--version"]:
    print("codex-cli 0.0.0-e2e")
    sys.exit(0)
with open(os.environ["E2E_COMMAND_LOG"], "a") as out:
    out.write(json.dumps(["codex", *sys.argv[1:]]) + "\\n")
if "--output-schema" in sys.argv:
    schema = json.loads(Path(sys.argv[sys.argv.index("--output-schema") + 1]).read_text())
    address = schema["properties"]["session"]["enum"][0]
    Path(sys.argv[sys.argv.index("-o") + 1]).write_text(json.dumps(dict(
        session=address, confidence="high", reason="disposable soak selection")))
else:
    print("Queued message")
''')
    path.chmod(0o755)


def configure(suite, peers):
    guis = []
    for p in peers:
        text = re.sub(r'(?m)^command = .*$', 'command = ' + json.dumps(str(suite.bin / "codex")),
                      p.config.read_text())
        p.config.write_text(text)
        g = Gui(p)
        for name in ("active", "empty"):
            save(g, p.folder(name), name)
        guis.append(g)
    until(lambda: peers[0].api.call("who"), lambda v: any(
        s["person"] == peers[1].person and s["name"] == "active" for s in v["sessions"]),
        "test project presence", 45)
    return guis


def sql(peer, statement, args=()):
    with closing(sqlite3.connect(f"file:{peer.state / 'network.db'}?mode=ro", uri=True, timeout=1)) as db:
        return db.execute(statement, args).fetchall()


def metrics(peer, elapsed):
    row = dict(seconds=round(elapsed, 3), peer=peer.person, pid=peer.p.pid, alive=peer.p.poll() is None)
    if row["alive"]:
        result = subprocess.run(["lsof", "-nP", "-a", "-p", str(peer.p.pid), "-Fft"],
                                capture_output=True, text=True, timeout=15)
        expect(result.returncode == 0, f"lsof failed for owned daemon: {result.stderr}")
        fd, types = None, {}
        for line in result.stdout.splitlines():
            if line.startswith("f"):
                fd = line[1:]
            elif line.startswith("t") and fd and fd.isdigit():
                types[line[1:]] = types.get(line[1:], 0) + 1
        row.update(fd_total=sum(types.values()), fd_types=json.dumps(types, sort_keys=True))
        if os.sys.platform == "darwin":
            fields = subprocess.check_output(["ps", "-p", str(peer.p.pid), "-o", "rss=,vsz=,%cpu="], text=True).split()
            threads = subprocess.check_output(["ps", "-M", "-p", str(peer.p.pid)], text=True).splitlines()
            row["threads"] = max(0, len(threads) - 1)
        else:
            fields = subprocess.check_output(["ps", "-p", str(peer.p.pid), "-o", "rss=,vsz=,%cpu="], text=True).split()
            row["threads"] = len(list(Path(f"/proc/{peer.p.pid}/task").iterdir()))
        row.update(rss_kib=int(fields[0]), vsz_kib=int(fields[1]), cpu_pct=float(fields[2]))
    for key, path in (("db_bytes", peer.state / "network.db"),
                      ("wal_bytes", peer.state / "network.db-wal"),
                      ("log_bytes", peer.root / "daemon.log")):
        row[key] = path.stat().st_size if path.exists() else 0
    row["attachment_bytes"] = sum(p.stat().st_size for p in (peer.state / "inbox").rglob("*") if p.is_file())
    if row["alive"]:
        try:
            row["messages"] = sql(peer, "SELECT count(*) FROM messages")[0][0]
            row["timeline"] = sql(peer, "SELECT count(*) FROM message_status")[0][0]
            row["sessions"] = sql(peer, "SELECT count(*) FROM sessions")[0][0]
            row["statuses"] = json.dumps(dict(sql(peer, "SELECT status, count(*) FROM messages GROUP BY status")))
        except sqlite3.Error as error:
            row["db_error"] = str(error)
    return row


def write_metrics(output, rows):
    fields = list(dict.fromkeys(k for row in rows for k in row))
    with (output / "metrics.csv").open("w", newline="") as out:
        writer = csv.DictWriter(out, fieldnames=fields)
        writer.writeheader()
        writer.writerows(rows)


def send_when_known(source, args, timeout=60):
    deadline = time.monotonic() + timeout
    person, name = args["to"].split("/", 1)
    while True:
        reply = source.frame("send", **args)
        if reply.get("ok"):
            return reply.get("result")
        error = reply.get("error", "")
        unknown = (f"{person} has no project or session called '{name}'" in error
                   or f"the session {args['to']} isn't on Peerly" in error
                   or f"no session called '{args['to']}'" in error)
        # Resolution failed before creating a message. Other errors, including
        # an uncertain connection failure, must not create a duplicate send.
        expect(unknown and time.monotonic() < deadline, f"send: {reply}")
        time.sleep(0.25)


def drain(peers, hosts, sent, timeout=90):
    deadline = time.monotonic() + timeout
    consumed = set()
    expected = {m["id"] for m in sent}
    while True:
        for group in hosts:
            for host in group:
                consumed.update(host.consume())
        outboxes, missing = [], []
        for peer in peers:
            outboxes.append(sql(peer, "SELECT count(*) FROM outbox")[0][0])
            ids = {r[0] for r in sql(peer, "SELECT id FROM messages")}
            missing.append(sorted(expected - ids))
        if not any(outboxes) and not any(missing):
            return consumed
        expect(time.monotonic() < deadline,
               f"drain timed out: outbox_remaining={outboxes}, missing={missing}")
        time.sleep(0.25)


def soak(peers, guis, minutes, sessions, output):
    hosts = [[Host(p, i) for i in range(sessions // 2)] for p in peers]
    serial = sessions // 2
    sent, consumed, rows, errors = [], set(), [], []
    started = time.monotonic()
    sample_at = send_at = poll_at = churn_at = 0
    cycle = joins = leaves = polls = 0
    while time.monotonic() - started < minutes * 60:
        elapsed = time.monotonic() - started
        if elapsed >= sample_at or any(p.p.poll() is not None for p in peers):
            rows.extend(metrics(p, elapsed) for p in peers)
            write_metrics(output, rows)
            print(json.dumps(dict(event="sample", seconds=round(elapsed), metrics=rows[-2:])), flush=True)
            sample_at += 60
            expect(all(p.p.poll() is None for p in peers), "soak daemon exited; see metrics")
        if elapsed >= send_at:
            for side, (p, other) in enumerate(zip(peers, reversed(peers))):
                source = hosts[side][(cycle + side * 7) % len(hosts[side])]
                target = hosts[1 - side][cycle % len(hosts[1 - side])]
                to = target.address if cycle % 3 == 0 else f"{other.person}/{'active' if cycle % 3 == 1 else 'empty'}"
                args = dict(to=to, body=f"disposable-soak {side}:{cycle} " + "x" * 1024, wake=False)
                args["from"] = source.key
                if cycle % 10 == 0:
                    args["files"] = [dict(name="fixture.txt", content="test attachment\n" * 256)]
                result = send_when_known(source, args)
                expect(result.get("ids"), result)
                expect(all(r["state"] != "refused" for r in result["recipients"]), result)
                sent.extend(dict(id=mid, sender=side, cycle=cycle) for mid in result["ids"])
            cycle += 1
            send_at = elapsed + 2
        if elapsed >= poll_at:
            for side, g in enumerate(guis):
                for op, args in (("messages", {}), ("messages", {"filter": {"inbox": True}}),
                                 ("projects", {}), ("who", {})):
                    g.call(op, **args)
                    polls += 1
                for host in hosts[side]:
                    consumed.update(host.consume())
            poll_at = elapsed + 1
        if elapsed >= churn_at:
            for side, p in enumerate(peers):
                for _ in range(2):
                    consumed.update(hosts[side].pop(0).leave())
                    hosts[side].append(Host(p, serial))
                    serial += 1
                    joins += 1
                    leaves += 1
            churn_at = elapsed + 30
        time.sleep(0.05)
    workload_seconds = time.monotonic() - started
    drain_started = time.monotonic()
    consumed.update(drain(peers, hosts, sent))
    drain_seconds = time.monotonic() - drain_started
    time.sleep(3)  # Let the daemon's two-second transcript watcher catch up.
    rows.extend(metrics(p, time.monotonic() - started) for p in peers)
    write_metrics(output, rows)
    for side, p in enumerate(peers):
        ids = {r[0] for r in sql(p, "SELECT id FROM messages")}
        missing = [m["id"] for m in sent if m["id"] not in ids]
        if missing:
            errors.append(dict(peer=p.person, missing=missing))
    result = dict(duration_seconds=time.monotonic() - started, live_sessions=sessions,
                  workload_seconds=workload_seconds, drain_seconds=drain_seconds,
                  sent=len(sent), consumed=len(consumed), joins=joins, leaves=leaves,
                  gui_requests=polls, errors=errors,
                  model_picks=[len([c for c in p.commands() if "--output-schema" in c]) for p in peers],
                  attachments_sent=sum(m["cycle"] % 10 == 0 for m in sent),
                  final_statuses=[dict(sql(p, "SELECT status, count(*) FROM messages GROUP BY status")) for p in peers],
                  outbox_remaining=[sql(p, "SELECT count(*) FROM outbox")[0][0] for p in peers])
    (output / "soak.json").write_text(json.dumps(result, indent=2))
    expect(not errors, errors)
    expect(all(n > 0 for n in result["model_picks"]), "fake model never ran")
    expect(not any(result["outbox_remaining"]), "messages remain in the sending queue")
    expect(all(sql(p, "SELECT count(*) FROM messages WHERE status='seen_by_model'")[0][0] > 0 for p in peers),
           "transcript evidence was never detected")
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--minutes", type=float, default=31)
    parser.add_argument("--sessions", type=int, default=40, choices=range(30, 51, 2))
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--keep", action="store_true")
    args = parser.parse_args()
    expect(math.isfinite(args.minutes) and args.minutes > 0, "minutes must be finite and positive")
    output = args.output.resolve()
    output.mkdir(parents=True, exist_ok=True)
    root = Path(tempfile.mkdtemp(prefix="rns-", dir="/tmp"))
    suite = Suite(root)
    result = dict(root=str(root), nofile=256, binary="debug", success=False,
                  platform=os.uname().sysname + " " + os.uname().release,
                  binary_sha256=None)
    def interrupted(signum, frame):
        raise KeyboardInterrupt()
    signal.signal(signal.SIGTERM, interrupted)
    try:
        picker(suite)
        peers = pair(suite)
        result["binary_sha256"] = hashlib.sha256(Path(peers[0].binary).read_bytes()).hexdigest()
        guis = configure(suite, peers)
        result["soak"] = soak(peers, guis, args.minutes, args.sessions, output)
        result["success"] = True
    except BaseException as error:
        result["error"] = repr(error)
        for p in suite.peers:
            (output / (p.person + "-failure.log")).write_text(p.logs()[-20000:])
        raise
    finally:
        suite.close()
        if not args.keep:
            shutil.rmtree(root)
        result["cleanup"] = dict(daemons_stopped=all(p.p.poll() is not None for p in suite.peers),
                                 temporary_home_removed=not root.exists())
        (output / "summary.json").write_text(json.dumps(result, indent=2))
        print(json.dumps(result), flush=True)


if __name__ == "__main__":
    main()
