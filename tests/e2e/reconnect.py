"""A reconnect never delivers a message twice: not when the receiving machine comes back, not when both daemons restart
after delivery, and not when the sender resends a message whose ack it never saw (its outbox as a lost ack leaves it:
the messages put back while its daemon is stopped). Two machines (two REASON_NETWORK_HOMEs) on one box, over iroh,
with a session of each kind: a pull session (check_inbox), a pushed one (`codex queue`), a hooked one (Claude Code's
hooks) and `listen` mailboxes, both ways, with a reply. Each session works in a project of its own, registered on its
machine (projects are off the network until registered), and teammates write to the project: with one session in it,
that session gets the message.

    cargo build && env -u CLAUDE_CODE_MESSAGING_SOCKET python3 tests/e2e/reconnect.py

Uses an explicit loopback relay; its first build needs crates.io.
"""
import json, os, queue, re, signal, sqlite3, subprocess, sys, tempfile, threading, time
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from proofs import TRUST, proof
from pathlib import Path
from relay import Relay, relay_binary

ROOT = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
BIN = os.path.join(ROOT, "target", "debug", "reason-network")
D = tempfile.mkdtemp(prefix="reason-network-reconnect-")
RELAY = Relay(relay_binary(), Path(D))
RELAY.start()
MACHINE = {"alex": "laptop", "alice": "desktop"}
FAKE_BIN = os.path.join(D, "bin")
UNEXPECTED = os.path.join(D, "unexpected.log")
# Stands in for `codex queue`: each push into the Codex session is a line here.
FAKE_CODEX = os.path.join(D, "fake-codex.sh")
QUEUE_LOG = os.path.join(D, "codex-queue.log")
PULL, PUSH, HOOKED = (os.path.join(D, d) for d in ("pull", "push", "hooked"))
# The `listen` mailboxes' projects: named apart from the mailboxes (`desk`, `later`, `lap`), which are sessions in them.
DESK, LATER, LAP = (os.path.join(D, d) for d in ("desk-inbox", "later-inbox", "lap-inbox"))
# A person's terminal: none of the variables agents set for their commands (this test may run in an agent's).
AGENT_VARS = ("CLAUDE", "AI_AGENT", "CODEX_", "GEMINI_CLI", "REASON_NETWORK_AGENT", "TINCAN_AGENT", "GROK_", "CURSOR_AGENT",
              "OPENCODE", "COPILOT_")
META = {"sessionId": "pull-thread", "threadId": "pull-thread"}
results = []


def check(name, ok, detail=""):
    results.append(ok)
    print(f"{'PASS' if ok else 'FAIL'}: {name}" + ("" if ok else f"\n      {detail}"))


def env(who):
    e = {k: v for k, v in os.environ.items() if not k.startswith(AGENT_VARS)}
    e.update(HOME=os.path.join(D, "home"), PATH=FAKE_BIN + os.pathsep + os.environ["PATH"], CLAUDE_CONFIG_DIR=os.path.join(D, "claude"),
             REASON_NETWORK_HOME=os.path.join(D, who), REASON_NETWORK_MACHINE=MACHINE[who], REASON_NETWORK_NO_MDNS="1",
             REASON_NETWORK_NO_SERVICE="1", REASON_NETWORK_NO_UPDATE="1", REASON_NETWORK_NO_TRAY="1",
             REASON_NETWORK_TRUST_KEYS=TRUST, REASON_NETWORK_CODEX_BIN=FAKE_CODEX,
             REASON_NETWORK_OSASCRIPT_BIN=os.path.join(FAKE_BIN, "osascript"))
    return e


def cli(who, *args, cwd=D):
    r = subprocess.run([BIN, *args], env=env(who), capture_output=True, text=True, timeout=90, cwd=cwd)
    return (r.stdout + r.stderr).strip()


def hook(who, agent, event, sid, cwd):
    """A hook of `agent`'s session `sid` working in `cwd`; what it prints."""
    r = subprocess.run([BIN, "hook", agent, event], env=env(who), capture_output=True, text=True,
                       input=json.dumps({"session_id": sid, "cwd": cwd}), timeout=30, cwd=cwd)
    return r.stdout.strip()


class Mcp:
    """Codex's MCP server, a pull session: it sees mail when it calls check_inbox. Each request has a deadline: a server
    (or daemon) that stops answering during a reconnect fails the test instead of hanging it, as one that exits does."""

    WAIT = 120  # longer than any call here takes: a send to a machine that is off answers once it gives up on it

    def __init__(self, who, cwd):
        self.p = subprocess.Popen([BIN, "mcp"], stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
                                  env=env(who), cwd=cwd, text=True, bufsize=1)
        # Read on a thread of its own, so a request can stop waiting.
        self.lines = queue.Queue()
        self.reader = threading.Thread(target=self.read, daemon=True)
        self.reader.start()
        self.id = 0
        try:
            self.req("initialize", {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "codex-mcp-client", "version": "1"}})
            self.send({"jsonrpc": "2.0", "method": "notifications/initialized"})
        except BaseException:
            self.close()  # never handed to the caller, whose cleanup can't reach it
            raise

    def read(self):
        for line in self.p.stdout:
            self.lines.put(line)
        self.lines.put(None)

    def send(self, msg):
        self.p.stdin.write(json.dumps(msg) + "\n")
        self.p.stdin.flush()

    def req(self, method, params):
        self.id += 1
        self.send({"jsonrpc": "2.0", "id": self.id, "method": method, "params": params})
        end = time.monotonic() + self.WAIT
        while True:
            try:
                line = self.lines.get(timeout=max(0.01, end - time.monotonic()))
            except queue.Empty:
                raise TimeoutError(f"MCP server: no answer to {method} in {self.WAIT} s") from None
            if line is None:
                raise EOFError(f"MCP server exited during {method} (exit code {self.p.poll()})")
            msg = json.loads(line)
            if msg.get("id") == self.id:
                return msg

    def tool(self, name, args):
        res = self.req("tools/call", {"name": name, "arguments": args, "_meta": META}).get("result", {})
        return "\n".join(c.get("text", "") for c in res.get("content", []))

    def close(self):
        """Closes its input, and stops it if it doesn't exit; again does nothing more."""
        try:
            self.p.stdin.close()
        except OSError:
            pass
        try:
            self.p.wait(5)
        except subprocess.TimeoutExpired:
            self.p.terminate()
            try:
                self.p.wait(5)
            except subprocess.TimeoutExpired:
                self.p.kill()
                self.p.wait(5)
        self.reader.join(5)


def until(fn, ok, secs=45):
    deadline = time.time() + secs
    while True:
        out = fn()
        if ok(out) or time.time() > deadline:
            return out
        time.sleep(1)


def db(who):
    return sqlite3.connect(os.path.join(D, who, "network.db"), timeout=10)


def outbox(who):
    """`who`'s outbox: the messages it keeps until the receiving machine acks them."""
    with db(who) as con:
        return con.execute("SELECT id, target, msg, created_at FROM outbox ORDER BY created_at, rowid").fetchall()


def unacked(who, rows):
    """Puts `rows` back in `who`'s outbox (its daemon stopped): as if it sent them but never saw the acks."""
    with db(who) as con:
        con.executemany("INSERT OR REPLACE INTO outbox (id, target, msg, created_at) VALUES (?1, ?2, ?3, ?4)", rows)


def times(out, msg_id):
    """Actual delivery headers, excluding the short unanswered/retry reminders."""
    plain = out.replace(r"\n", "\n")
    return len(re.findall(rf'(?:^|")Peerly 来信：[^\n]* · {msg_id}(?:\n|$)', plain, re.M))


def queued():
    return open(QUEUE_LOG).read() if os.path.exists(QUEUE_LOG) else ""


def listen(who, mailbox, folder, wait):
    """`listen --as mailbox` from its project's folder."""
    return cli(who, "listen", "--as", mailbox, "--wait", str(wait), cwd=folder)


def project_row(name, out):
    """Whether `out` (a directory listing) has a row for the project `name`."""
    return re.search(rf"^\s+{re.escape(name)}\s+project\s", out, re.M) is not None


def online_in(name, out):
    """How many sessions the project `name` has online, as `out` (a directory listing) says; None without its row."""
    m = re.search(rf"^\s+{re.escape(name)}\s+project\s.*\n\s+↳ (\d+) sessions? online", out, re.M)
    return int(m.group(1)) if m else None


def stop(who):
    """Stops `who`'s daemon: `stop`, then, if it is still up (or `stop` failed), its process (the pid in its lock file,
    while that is still this test's daemon), terminated and if need be killed."""
    try:
        cli(who, "stop")
    except subprocess.SubprocessError as e:
        print(f"cleanup: {who} stop: {e!r}", flush=True)
    try:
        pid = int(open(os.path.join(D, who, "daemon.lock")).read().strip())
    except (OSError, ValueError):
        return
    for sig in (signal.SIGTERM, signal.SIGKILL):
        args = subprocess.run(["ps", "-o", "args=", "-p", str(pid)], capture_output=True, text=True).stdout.strip()
        if not args.startswith(f"{BIN} daemon"):
            return
        os.kill(pid, sig)
        deadline = time.time() + 5
        while time.time() < deadline and subprocess.run(["ps", "-p", str(pid)], capture_output=True).returncode == 0:
            time.sleep(0.1)


def linked(a, b):
    return until(lambda: cli(a, "team"), lambda o: re.search(rf"{b} \(verified\)\s+{MACHINE[b]}\s+(direct|relay)", o) is not None)


for d in (FAKE_BIN, os.path.join(D, "home"), os.path.join(D, "claude", "sessions"), PULL, PUSH, HOOKED, DESK, LATER, LAP):
    os.makedirs(d)
for name in ("open", "xdg-open", "osascript", "notify-send"):
    with open(os.path.join(FAKE_BIN, name), "w") as f:
        f.write(f'#!/bin/sh\nprintf "{name} %s\\n" "$*" >> {UNEXPECTED}\n')
    os.chmod(os.path.join(FAKE_BIN, name), 0o755)
with open(FAKE_CODEX, "w") as f:
    f.write(f'#!/bin/sh\nprintf "%s\\n" "$*" >> {QUEUE_LOG}\necho "Queued message"\n')
os.chmod(FAKE_CODEX, 0o755)

pull = None
try:
    ep = {w: cli(w, "endpoint") for w in MACHINE}
    out = cli("alex", "init", "again", "--relay", RELAY.url, "--proof", proof("u_alex", "alex", ep["alex"]), "--no-setup")
    check("a team", "You are alex on laptop." in out, out)
    link = re.search(r"(https://\S+#rn1-\S+)", cli("alex", "link")).group(1)
    out = cli("alice", "join", link, "--proof", proof("u_alice", "alice", ep["alice"]), "--no-setup")
    check("alice joins", "Joined team again as alice on desktop." in out, out)
    linked("alex", "alice")

    # Each session in a project of its own: alice's pull, pushed, hooked, and two mailboxes; alex's hooked, and a mailbox.
    for who, folders in (("alice", (PULL, PUSH, HOOKED, DESK, LATER)), ("alex", (HOOKED, LAP))):
        for folder in folders:
            out = cli(who, "project", "add", folder)
            check(f"{who} registers {os.path.basename(folder)}", "Registered " in out, out)
    pull = Mcp("alice", PULL)
    pull.tool("list_team", {})
    hook("alice", "codex", "session-start", "push-thread", PUSH)
    hook("alice", "claude-code", "session-start", "alice-conv", HOOKED)
    listen("alice", "desk", DESK, 0)
    listen("alice", "later", LATER, 0)
    hook("alex", "claude-code", "session-start", "alex-conv", HOOKED)
    listen("alex", "lap", LAP, 0)
    # Teammates write to the projects.
    to_alice = ["alice/pull", "alice/push", "alice/hooked", "alice/desk-inbox", "alice/later-inbox"]
    seen = lambda o: all(online_in(s.split("/")[1], o) == 1 for s in to_alice)
    out = until(lambda: cli("alex", "who"), seen)
    check("alex sees alice's projects, each with its session", seen(out), out)
    out = until(lambda: cli("alice", "who"), lambda o: project_row("hooked", o) and project_row("lap-inbox", o))
    check("…and alice alex's", project_row("hooked", out) and project_row("lap-inbox", out), out)

    # --- 1. the receiving machine is off: what waits in the sender's outbox reaches each session once ---
    pull.close()
    cli("alice", "stop")
    time.sleep(1)
    for to in to_alice:
        out = cli("alex", "send", to, f"for {to} while alice is off (e2e test, ignore)")
        check(f"a message for {to} waits while alice's machine is off", "not connected" in out or "no answer" in out, out)
    sent = outbox("alex")
    check("…in alex's outbox", len(sent) == 5, sent)
    ids = {json.loads(r[2])["to"]: r[0] for r in sent}
    check("…addressed to the projects", sorted(ids) == sorted(to_alice), sorted(ids))
    # alex's machine restarts too, so they go out only once alice's sessions are back: the Codex one gets its message pushed.
    cli("alex", "stop")
    cli("alice", "team")
    pull = Mcp("alice", PULL)
    pull.tool("list_team", {})
    hook("alice", "codex", "session-start", "push-thread", PUSH)
    hook("alice", "claude-code", "session-start", "alice-conv", HOOKED)
    # The mailboxes listen again, as their user would: today a daemon restart forgets a `listen` mailbox until it does
    # (a known gap, reported apart from this test; hook-known sessions whose agent still runs come back by themselves).
    # Nothing has come yet, so this takes nothing.
    listen("alice", "desk", DESK, 0)
    listen("alice", "later", LATER, 0)
    cli("alex", "team")
    linked("alex", "alice")
    left = until(lambda: outbox("alex"), lambda o: not o)
    check("alice comes back: alex's outbox empties, each acked", left == [], left)
    out = pull.tool("check_inbox", {})
    check("check_inbox shows it once", times(out, ids["alice/pull"]) == 1, out)
    out = pull.tool("check_inbox", {})
    check("…and not again", out.startswith("No messages."), out)
    until(lambda: queued(), lambda o: ids["alice/push"] in o, secs=10)
    shown = hook("alice", "codex", "post-tool-use", "push-thread", PUSH) + hook("alice", "codex", "stop", "push-thread", PUSH)
    check("the Codex session gets it pushed, once", times(queued(), ids["alice/push"]) == 1 and times(shown, ids["alice/push"]) == 0,
          (queued(), shown))
    out = hook("alice", "claude-code", "stop", "alice-conv", HOOKED)
    check("the hooked session gets it once", times(out, ids["alice/hooked"]) == 1, out)
    out = hook("alice", "claude-code", "stop", "alice-conv", HOOKED)
    check("…and not again", times(out, ids["alice/hooked"]) == 0, out)
    out = listen("alice", "desk", DESK, 5)
    check("listen shows it once", times(out, ids["alice/desk-inbox"]) == 1, out)
    out = listen("alice", "desk", DESK, 1)
    check("…and not again", out.startswith("No messages"), out)
    # (alice/later-inbox stays unread: it is read only after the resends below.)

    # --- the other way, with a reply ---
    cli("alex", "stop")
    time.sleep(1)
    out = pull.tool("send_message", {"to": "alex/lap-inbox", "message": "a reply while alex is off (e2e test, ignore)", "reply_to": ids["alice/pull"]})
    check("a reply for alex waits while his machine is off", "not connected" in out or "no answer" in out, out)
    out = cli("alice", "send", "alex/hooked", "--from", "alice/desk", "for alex's hooked session while he is off (e2e test, ignore)")
    check("…and a message for his hooked session", "not connected" in out or "no answer" in out, out)
    sent_back = outbox("alice")
    check("…in alice's outbox", len(sent_back) == 2, sent_back)
    back = {json.loads(r[2])["to"]: r[0] for r in sent_back}
    # Its mailbox listens again as alex's daemon starts (this starts it), before alice's machine reaches it.
    listen("alex", "lap", LAP, 0)
    linked("alice", "alex")
    left = until(lambda: outbox("alice"), lambda o: not o)
    check("alex comes back: alice's outbox empties", left == [], left)
    out = listen("alex", "lap", LAP, 5)
    check("listen shows the reply once, naming what it answers",
          times(out, back["alex/lap-inbox"]) == 1 and f'reply_to={ids["alice/pull"]}' in out, out)
    out = hook("alex", "claude-code", "stop", "alex-conv", HOOKED)
    check("alex's hooked session gets its message once", times(out, back["alex/hooked"]) == 1, out)

    # --- 2. both daemons restart after delivery: nothing comes again ---
    pull.close()
    cli("alex", "stop")
    cli("alice", "stop")
    time.sleep(1)
    cli("alice", "team")
    cli("alex", "team")
    linked("alex", "alice")
    linked("alice", "alex")
    time.sleep(35)  # past the next outbox flush (every 30 s)
    pull = Mcp("alice", PULL)
    out = pull.tool("check_inbox", {})
    check("after both restart: check_inbox has nothing again", out.startswith("No messages."), out)
    shown = hook("alice", "codex", "session-start", "push-thread", PUSH) + hook("alice", "codex", "stop", "push-thread", PUSH)
    time.sleep(2)
    check("…nor the pushed session", times(shown, ids["alice/push"]) == 0 and times(queued(), ids["alice/push"]) == 1, (shown, queued()))
    shown = hook("alice", "claude-code", "session-start", "alice-conv", HOOKED) + hook("alice", "claude-code", "stop", "alice-conv", HOOKED)
    check("…nor the hooked session", times(shown, ids["alice/hooked"]) == 0, shown)
    out = listen("alice", "desk", DESK, 1)
    check("…nor listen", out.startswith("No messages"), out)
    shown = hook("alex", "claude-code", "session-start", "alex-conv", HOOKED) + hook("alex", "claude-code", "stop", "alex-conv", HOOKED)
    out = listen("alex", "lap", LAP, 1)
    check("…nor anything the other way", times(shown, back["alex/hooked"]) == 0 and out.startswith("No messages"), (shown, out))
    check("…and both outboxes are empty", outbox("alex") == [] and outbox("alice") == [], (outbox("alex"), outbox("alice")))

    # --- 3. the acks were lost: the sender resends on reconnect, and no session sees any of it twice ---
    hook("alice", "codex", "stop", "push-thread", PUSH)
    cli("alex", "stop")
    unacked("alex", sent)
    cli("alex", "team")
    linked("alex", "alice")
    left = until(lambda: outbox("alex"), lambda o: not o)
    check("alex resends what he never saw acked, and alice acks it", left == [], left)
    time.sleep(2)
    out = pull.tool("check_inbox", {})
    check("a resend isn't shown again: check_inbox", out.startswith("No messages."), out)
    shown = hook("alice", "codex", "post-tool-use", "push-thread", PUSH) + hook("alice", "codex", "stop", "push-thread", PUSH)
    check("…nor pushed again", times(shown, ids["alice/push"]) == 0 and times(queued(), ids["alice/push"]) == 1, (shown, queued()))
    out = hook("alice", "claude-code", "stop", "alice-conv", HOOKED)
    check("…nor handed to the hooked session", times(out, ids["alice/hooked"]) == 0, out)
    out = listen("alice", "desk", DESK, 1)
    check("…nor shown by listen", out.startswith("No messages"), out)
    out = listen("alice", "later", LATER, 5)
    check("one that came but wasn't read yet is shown once", times(out, ids["alice/later-inbox"]) == 1, out)
    out = listen("alice", "later", LATER, 1)
    check("…and not again", out.startswith("No messages"), out)
    # The other way: alice resends the reply and the message to alex's hooked session.
    cli("alice", "stop")
    unacked("alice", sent_back)
    cli("alice", "team")
    linked("alice", "alex")
    left = until(lambda: outbox("alice"), lambda o: not o)
    check("alice resends, and alex acks it", left == [], left)
    time.sleep(2)
    out = listen("alex", "lap", LAP, 1)
    check("the resent reply isn't shown again", out.startswith("No messages"), out)
    out = hook("alex", "claude-code", "stop", "alex-conv", HOOKED)
    check("…nor the resent message to the hooked session", times(out, back["alex/hooked"]) == 0, out)
finally:
    # Each step on its own, so one that fails doesn't skip the rest: the daemons run in process groups of their own,
    # and one left running keeps the temporary team on the relays.
    for step in ((lambda: pull and pull.close()), (lambda: stop("alex")), (lambda: stop("alice")), RELAY.close):
        try:
            step()
        except Exception as e:
            print(f"cleanup: {e!r}", flush=True)

log = open(UNEXPECTED).read() if os.path.exists(UNEXPECTED) else ""
check("nothing opened a browser or reached the real notifications", log == "", log)
print(f"\n{sum(results)}/{len(results)} checks passed  (state in {D})")
raise SystemExit(0 if all(results) else 1)
