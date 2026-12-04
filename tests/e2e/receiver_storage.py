"""A receiving machine that can't keep a message just now (its database locked by another process, its inbox folder
not writable) has the sender try again: the message arrives once, after the fault ends. Before, the sender was told
"refused", marked the message rejected and dropped it from its outbox.

    cargo build --locked && python3 tests/e2e/receiver_storage.py
    REASON_NETWORK_OLD_BIN=/path/to/official/0.12.3/reason-network python3 tests/e2e/receiver_storage.py
    python3 tests/e2e/receiver_storage.py --receiver /path/to/1.0.0/reason-network    # how it went before

Unix only; the inbox case needs chflags (macOS, BSD). acceptance.py's isolated peers and disposable team: temporary
HOME and state folders, fake notification and model CLIs, an explicit loopback relay (built once from Cargo.lock). The
sender is this build, and with REASON_NETWORK_OLD_BIN also that older one (joined unsigned, as in acceptance.py).
Exits non-zero if a message is lost or kept twice. --keep keeps the temporary folder (it holds the team's keys).
"""

import argparse
from contextlib import closing
import json
import os
from pathlib import Path
import shutil
import sqlite3
import subprocess
import tempfile
import threading
import time
import uuid

from acceptance import BIN, FRIEND, ME, Gui, Peer, Suite, save, until
from proofs import proof


def sql(peer, statement, args=()):
    with closing(sqlite3.connect(f"file:{peer.state / 'network.db'}?mode=ro", uri=True, timeout=5)) as db:
        return db.execute(statement, args).fetchall()


def hold(peer, seconds, held):
    with closing(sqlite3.connect(peer.state / "network.db", timeout=1, isolation_level=None)) as db:
        db.execute("BEGIN IMMEDIATE")
        held.set()
        time.sleep(seconds)
        db.execute("ROLLBACK")


def pair(suite, receiver, sender, old, n):
    a = Peer(suite, ME, "laptop", binary=receiver, suffix=f"-{n}")
    b = Peer(suite, FRIEND, "desktop", binary=sender, suffix=f"-{n}")
    endpoints = {p: p.cli("endpoint").stdout.strip() for p in (a, b)}
    a.api.call("create_team", name="storage-" + uuid.uuid4().hex[:8], person=ME, relay=suite.relay.url,
               proof=proof("storage-me", ME, endpoints[a]))
    a.restart_after_membership()
    b.api.call("join", ticket=a.api.call("link")["url"], person=FRIEND,
               **({} if old else {"proof": proof("storage-friend", FRIEND, endpoints[b])}))
    b.restart_after_membership()
    save(Gui(a), a.folder("target"), "target")
    if not old:
        save(Gui(b), b.folder("here"), "here")
    until(lambda: b.api.call("who"), lambda v: any(s["person"] == ME and s["name"] == "target" for s in v["sessions"]),
          f"{FRIEND} sees {ME}'s project", 90)
    return a, b


def send(b, body, files=()):
    # From the sender's own project folder: a terminal outside every project isn't on the network from an agent's shell.
    folder = b.folder("here")
    args = [b.binary, "send", f"{ME}/target", body]
    for name, content in files:
        (folder / name).write_text(content)
        args += ["--file", name]
    out = subprocess.run(args, env=b.env, cwd=folder, capture_output=True, text=True, timeout=90)
    return (out.stdout + out.stderr).strip()


def kept(a, body):
    return sql(a, "SELECT id, status, attachments FROM messages WHERE body = ?", (body,))


def queued(b):
    return sql(b, "SELECT count(*) FROM outbox")[0][0]


def outcome(a, b, body, said, during):
    """Waits for the message to reach the receiver (its sender retries every 30 seconds) and the outbox to empty."""
    started = time.monotonic()
    while time.monotonic() - started < 120 and not (kept(a, body) and not queued(b)):
        time.sleep(1)
    rows = kept(a, body)
    return dict(sender_said=said[-300:], outbox_while_failing=during, kept_by_receiver=len(rows),
                receiver_status=rows[0][1] if rows else None, outbox_after=queued(b),
                arrived_after_s=round(time.monotonic() - started, 1) if rows else None,
                ok=len(rows) == 1 and not queued(b))


def locked_database(a, b):
    body = "while the receiver's database is locked " + uuid.uuid4().hex[:6]
    held = threading.Event()
    # Locked long past SQLite's 5-second wait: a copy sent again at once can't land either, only a later retry. The
    # message goes once the receiver's own writes have given up, so it is the one that waits on the lock.
    holder = threading.Thread(target=hold, args=(a, 25, held))
    holder.start()
    held.wait(5)
    time.sleep(6)
    said = send(b, body)
    during = queued(b)
    holder.join()
    return outcome(a, b, body, said, during)


def unwritable_inbox(a, b):
    if not shutil.which("chflags"):
        return dict(skip="needs chflags")
    body = "a file while the receiver's inbox folder can't be written " + uuid.uuid4().hex[:6]
    inbox = a.state / "inbox"
    inbox.mkdir(exist_ok=True)
    # Immutable: the daemon makes the folder 0700 again itself, so a mode alone wouldn't stop it.
    subprocess.run(["chflags", "uchg", str(inbox)], check=True)
    try:
        said = send(b, body, [("notes.txt", "a disposable fixture\n")])
        time.sleep(2)
        during = queued(b)
    finally:
        subprocess.run(["chflags", "nouchg", str(inbox)], check=True)
    result = outcome(a, b, body, said, during)
    rows = kept(a, body)
    result["attachments"] = json.loads(rows[0][2]) if rows else None
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--receiver", type=Path, default=BIN, help="the receiving machine's reason-network")
    parser.add_argument("--keep", action="store_true")
    args = parser.parse_args()
    root = Path(tempfile.mkdtemp(prefix="rnr-", dir="/tmp"))
    suite = Suite(root)
    senders = [("this build", BIN, False)]
    if os.environ.get("REASON_NETWORK_OLD_BIN"):
        senders.append(("older build", Path(os.environ["REASON_NETWORK_OLD_BIN"]), True))
    results = dict(receiver=str(args.receiver))
    try:
        for n, (name, binary, old) in enumerate(senders):
            version = subprocess.run([str(binary), "--version"], capture_output=True, text=True).stdout.strip()
            a, b = pair(suite, args.receiver, binary, old, n)
            cases = {"locked_database": lambda: locked_database(a, b)}
            if not old:
                cases["unwritable_inbox"] = lambda: unwritable_inbox(a, b)
            results[name] = dict(version=version, **{k: run() for k, run in cases.items()})
            print(json.dumps({name: results[name]}, indent=2), flush=True)
            a.stop()
            b.stop()
    finally:
        suite.close()
        if not args.keep:
            shutil.rmtree(root, ignore_errors=True)
    failed = [f"{s}: {c}" for s, r in results.items() if isinstance(r, dict)
              for c, v in r.items() if isinstance(v, dict) and not v.get("skip") and not v.get("ok")]
    print("FAIL: " + ", ".join(failed) if failed else "PASS: every message arrived once", flush=True)
    raise SystemExit(1 if failed else 0)


if __name__ == "__main__":
    main()
