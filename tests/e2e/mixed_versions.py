"""This build and an older one in one team: sign-in proofs and rn1 links leave older machines working, and an older
machine sees this build's projects (not its sessions) and messages them.

    cargo build && REASON_NETWORK_OLD_BIN=<an older reason-network, e.g. 0.12.3> \
        env -u CLAUDE_CODE_MESSAGING_SOCKET python3 tests/e2e/mixed_versions.py

Uses an explicit loopback relay; its first build needs crates.io.
"""
import json, os, re, subprocess, sys, tempfile, time
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from proofs import TRUST, proof
from pathlib import Path
from relay import Relay, relay_binary

ROOT = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
NEW = os.path.join(ROOT, "target", "debug", "reason-network")
OLD = os.environ["REASON_NETWORK_OLD_BIN"]
D = tempfile.mkdtemp(prefix="reason-network-mixed-")
RELAY = Relay(relay_binary(), Path(D))
RELAY.start()
FAKE_BIN = os.path.join(D, "bin")
UNEXPECTED = os.path.join(D, "unexpected.log")
# Stands in for osascript / notify-send, so the test shows nothing on screen: each machine logs what it would show.
FAKE_NOTIFY = os.path.join(D, "fake-notify.sh")
# alex and nina run this build, olga the older one.
WHO = {"alex": (NEW, "laptop"), "olga": (OLD, "oldbox"), "nina": (NEW, "desk"), "nina2": (NEW, "pad"), "nina3": (NEW, "tab"), "mal": (NEW, "evil")}
results = []


def check(name, ok, detail=""):
    results.append(ok)
    print(f"{'PASS' if ok else 'FAIL'}: {name}" + ("" if ok else f"\n      {detail}"))


def env(who):
    # A person's terminal: none of the variables agents set for their commands (this test may run in an agent's).
    agents = ("CLAUDE", "CODEX_", "GEMINI_CLI", "AI_AGENT", "REASON_NETWORK_AGENT", "TINCAN_AGENT", "GROK_", "CURSOR_AGENT",
              "OPENCODE", "COPILOT_")
    e = {k: v for k, v in os.environ.items() if not k.startswith(agents)}
    e.update(HOME=os.path.join(D, "home"), PATH=FAKE_BIN + os.pathsep + os.environ["PATH"], CLAUDE_CONFIG_DIR=os.path.join(D, "claude"),
             REASON_NETWORK_HOME=os.path.join(D, who), REASON_NETWORK_MACHINE=WHO[who][1], REASON_NETWORK_NO_MDNS="1",
             REASON_NETWORK_NO_SERVICE="1", REASON_NETWORK_NO_UPDATE="1", REASON_NETWORK_NO_TRAY="1",
             REASON_NETWORK_TRUST_KEYS=TRUST)
    if WHO[who][0] == OLD:
        # The older release still fetches its list before joining our loopback team.
        e["REASON_NETWORK_RELAYS_URL"] = "http://127.0.0.1:9/none.json"
    e.update({"REASON_NETWORK_OSASCRIPT_BIN": FAKE_NOTIFY, "REASON_NETWORK_NOTIFY-SEND_BIN": FAKE_NOTIFY,
              "DBUS_SESSION_BUS_ADDRESS": "test", "NOTIFY_LOG": os.path.join(D, f"notify-{who}.log")})
    return e


# Where the older build's sessions work: a folder it registers, if it is one that takes sessions only from those.
OLD_WORK = os.path.join(D, "old-work")
os.makedirs(OLD_WORK, exist_ok=True)


def cli(who, *args, cwd=None):
    cwd = cwd or (OLD_WORK if WHO[who][0] == OLD else None)
    r = subprocess.run([WHO[who][0], *args], env=env(who), capture_output=True, text=True, timeout=90, cwd=cwd)
    return (r.stdout + r.stderr).strip()


def until(who, args, ok, secs=45):
    """Runs the command until its output passes `ok` (machines find each other in their own time); the last output."""
    deadline = time.time() + secs
    while True:
        out = cli(who, *args)
        if ok(out) or time.time() > deadline:
            return out
        time.sleep(1)


def shown(who, text, secs=10):
    """What `who`'s machine showed on screen, once it shows `text` (it does so in the background), or after `secs`."""
    p = os.path.join(D, f"notify-{who}.log")
    deadline = time.time() + secs
    while True:
        out = open(p).read() if os.path.exists(p) else ""
        if text in out or time.time() > deadline:
            return out
        time.sleep(0.25)


def logged(who):
    p = os.path.join(D, who, "daemon.log")
    return open(p, errors="replace").read() if os.path.exists(p) else ""


def link_of(out):
    m = re.search(r"https://\S+/join/#\S+", out)
    return m.group(0) if m else ""


with open(FAKE_NOTIFY, "w") as f:
    f.write('#!/bin/sh\nprintf "%s\\n" "$*" >> "$NOTIFY_LOG"\nexit 0\n')
os.chmod(FAKE_NOTIFY, 0o755)
os.makedirs(FAKE_BIN)
os.makedirs(os.path.join(D, "home"))
for name in ("open", "xdg-open", "osascript", "notify-send"):
    with open(os.path.join(FAKE_BIN, name), "w") as f:
        f.write(f'#!/bin/sh\nprintf "{name} %s\\n" "$*" >> {UNEXPECTED}\n')
    os.chmod(os.path.join(FAKE_BIN, name), 0o755)

try:
    print(f"this build: {cli('alex', '--version')} · older: {cli('olga', '--version')}")
    ep = {w: cli(w, "endpoint") for w in ("alex", "nina", "nina2", "nina3", "mal")}
    out = cli("alex", "init", "mixed", "--relay", RELAY.url, "--proof", proof("u_alex", "alex", ep["alex"]), "--no-setup")
    check("this build starts a team, signed in", "You are alex on laptop." in out, out)
    link = link_of(cli("alex", "link"))
    out = cli("olga", "join", link, "--as", "olga", "--no-setup")
    if "Joined" not in out:
        # Builds before rn1 links (0.10.x) take the same link as tincan1.
        out = cli("olga", "join", link.replace("#rn1-", "#tincan1"), "--as", "olga", "--no-setup")
    check("the older build joins with the team link (as tincan1 before rn1)", "Joined team mixed as olga on oldbox." in out, out)
    out = until("alex", ["team"], lambda o: re.search(r"olga\s+oldbox\s+(direct|relay)", o))
    check("the older machine is connected, and alex still verified after its state came back",
          re.search(r"olga\s+oldbox\s+(direct|relay)", out) is not None and "alex (verified)" in out, out)
    out = until("olga", ["team"], lambda o: re.search(r"alex\s+laptop\s+(direct|relay)", o))
    check("the older machine sees alex, connected", re.search(r"alex\s+laptop\s+(direct|relay)", out) is not None, out)

    # A machine of this build joins through the older one, which knows nothing of proofs.
    old_link = link_of(cli("olga", "link"))
    out = cli("nina", "join", old_link, "--proof", proof("u_nina", "nina", ep["nina"]), "--no-setup")
    check("this build joins, signed in, through the older machine", "Joined team mixed as nina on desk." in out, out)
    check("…and its proof goes along anyway", "nina (verified)" in out, out)
    out = until("alex", ["team"], lambda o: re.search(r"nina \(verified\)\s+desk\s+(direct|relay)", o))
    check("alex's machine sees nina verified", re.search(r"nina \(verified\)\s+desk\s+(direct|relay)", out) is not None, out)
    three = lambda o: all(re.search(rf"{p}\s+{m}\s+(direct|relay|this machine)", o) for p, m in [("alex", "laptop"), ("olga", "oldbox"), ("nina", "desk")])
    out = until("olga", ["team"], three)
    check("the older machine has all three, every signed entry checking out", three(out), out)
    # nina's second computer, through the older machine's link: it asks the link's machines for one of nina's own,
    # whose word the older machine takes too.
    # (nina's machine is up and reachable: every machine sees it connected.)
    until("alex", ["team"], lambda o: re.search(r"nina \(verified\)\s+desk\s+(direct|relay)", o))
    old_link = link_of(cli("olga", "link"))  # now listing nina's machine too
    out = cli("nina2", "join", old_link, "--proof", proof("u_nina", "nina", ep["nina2"]), "--no-setup")
    check("another computer of nina's account joins through the older machine's link", "Joined team mixed as nina on pad." in out, out)
    check("…let in by nina's own machine", "joined team mixed as nina: let in by nina on desk" in logged("nina2"), logged("nina2")[-2000:])
    out = until("olga", ["team"], lambda o: re.search(r"nina\s+pad\s+(direct|relay)", o))
    check("…so the older machine takes it too", re.search(r"nina\s+pad\s+(direct|relay)", out) is not None, out)
    cli("nina2", "leave")
    cli("nina2", "stop")
    # With nina's machine off, the older machine first on its link says the name is taken; alex's machine, further
    # down, lets the new computer in on its proof (which the older machine doesn't take, as documented).
    cli("nina", "stop")
    until("olga", ["team"], lambda o: not re.search(r"nina\s+desk\s+(direct|relay)", o))
    out = cli("nina3", "join", link_of(cli("olga", "link")), "--proof", proof("u_nina", "nina", ep["nina3"]), "--no-setup")
    check("past the older machine's refusal, a machine of this build lets nina's computer in", "Joined team mixed as nina on tab." in out, out)
    check("…alex's, on its proof", "joined team mixed as nina: let in by alex on laptop" in logged("nina3"), logged("nina3")[-2000:])
    out = until("alex", ["team"], lambda o: re.search(r"nina \(verified\)\s+tab\s+(direct|relay)", o))
    check("…which this build's machines take", re.search(r"nina \(verified\)\s+tab\s+(direct|relay)", out) is not None, out)
    # (tab stays in the team, off for now: nina's group message from it comes later.)
    cli("nina3", "stop")
    out = subprocess.run([NEW, "join", old_link, "--proof", proof("u_mal", "alex", ep["mal"]), "--no-setup", "--json"],
                         env=env("mal"), capture_output=True, text=True, timeout=90).stdout.strip()
    check("a taken name through the older machine is name_taken", out == '{"error":"name_taken"}', out)

    # alex puts three projects on the network (only their sessions are on it); his session t works in lobby. No CLI picks
    # among a project's sessions on his machine (T6 has its own tests; the real codex may be on PATH): one several could
    # take waits in his inbox, and says why.
    with open(os.path.join(D, "alex", "config.toml"), "a") as f:
        f.write(f'\n[picker]\ncommand = "{os.path.join(D, "no-picker").replace(os.sep, "/")}"\n')
    LOBBY, WH, TG = (os.path.join(D, "projects", p) for p in ("lobby", "warehouse", "tabgent"))
    for f in (LOBBY, WH, TG):
        os.makedirs(f)
        out = cli("alex", "project", "add", f)
        check(f"alex registers {os.path.basename(f)}", "Registered " in out, out)

    # Messages both ways, and the state kept across restarts.
    cli("olga", "project", "add", OLD_WORK)
    cli("olga", "listen", "--as", "t", "--wait", "0")
    cli("alex", "listen", "--as", "t", "--wait", "0", cwd=LOBBY)
    out = until("alex", ["send", "olga/t", "--from", "alex/t", "hello old friend"], lambda o: "→ olga/t" in o and "no session" not in o)
    check("this build sends to the older one", "→ olga/t" in out, out)
    out = cli("olga", "listen", "--as", "t", "--wait", "10")
    check("…which gets it", "hello old friend" in out, out)
    cli("olga", "send", "alex/t", "--from", "olga/t", "hello back")
    out = cli("alex", "listen", "--as", "t", "--wait", "10", cwd=LOBBY)
    check("and back", "hello back" in out, out)

    # Files: an engine that fetches none gets text in the message itself, and is sent nothing it couldn't take; what it
    # sends, in the message itself, is still taken.
    def saved_text(out):
        paths = re.findall(r"^\s*(?:- |file: )(/.+)$", out, re.M)
        return [open(p, "rb").read() for p in paths if os.path.isfile(p)]
    with open(os.path.join(LOBBY, "notes.md"), "w") as f:
        f.write("# notes for an older engine\n")
    with open(os.path.join(LOBBY, "plan.pdf"), "wb") as f:
        f.write(b"%PDF-1.7\n\x00\xff not text")
    out = cli("alex", "send", "olga/t", "--from", "alex/t", "--file", "notes.md", "with a text file", cwd=LOBBY)
    check("this build sends a text file to the older one", "→ olga/t" in out and "refused" not in out, out)
    out = cli("olga", "listen", "--as", "t", "--wait", "10")
    check("…which saves it, as before", "with a text file" in out and saved_text(out) == [b"# notes for an older engine\n"], out)
    out = cli("alex", "send", "olga/t", "--from", "alex/t", "--file", "plan.pdf", "with a PDF", cwd=LOBBY)
    check("a PDF isn't sent to an engine that can't fetch it, and its sender hears why",
          "needs to update Peerly to receive these files" in out, out)
    out = cli("olga", "listen", "--as", "t", "--wait", "3")
    check("…nor does a message without its file arrive", "with a PDF" not in out, out)
    out = cli("olga", "send", "alex/t", "--from", "olga/t", "--file", os.path.join(LOBBY, "notes.md"), "a text file back")
    check("the older build sends a text file", "→ alex/t" in out and "refused" not in out, out)
    out = cli("alex", "listen", "--as", "t", "--wait", "10", cwd=LOBBY)
    check("…and this build saves it", "a text file back" in out and saved_text(out) == [b"# notes for an older engine\n"], out)

    # The older engine sees alex's projects, never his sessions, and messages a project.
    cli("alex", "listen", "--as", "wh", "--wait", "0", cwd=WH)
    out = until("olga", ["who"], lambda o: "1 session online" in o and "tabgent" in o)
    check("scenario 1: the older engine lists alex's projects", all(re.search(rf"^\s+{p}\s+project\s", out, re.M) for p in ("lobby", "warehouse", "tabgent")), out)
    check("…with what they are, and how many sessions are on them", "1 session online" in out and "no session online" in out, out)
    alex_rows = out.split("alex · laptop", 1)[-1].split("\n\n", 1)[0]
    check("…and none of alex's sessions", not re.search(r"^\s+(wh|t|terminal)\s", alex_rows, re.M), out)
    out = cli("olga", "send", "alex/warehouse", "--from", "olga/t", "the warehouse import is failing")
    # Not left in alex's inbox. (What the session is told can say inbox: the older engine shows alex's machine's own
    # words, "queued, held on laptop for the session: this agent only sees it when it checks its inbox".)
    check("scenario 2: the older engine sends to a project", "→ alex/warehouse" in out and "in alex's inbox" not in out and "refused" not in out, out)
    out = cli("alex", "listen", "--as", "wh", "--wait", "10", cwd=WH)
    check("…which hands it to its one session", "the warehouse import is failing" in out and 'from="olga/t"' in out, out)
    answer = cli("alex", "send", "olga/t", "--from", "alex/wh", "fixed: a missing column")
    answer_id = next((line.split()[-1] for line in answer.splitlines() if line.startswith("message id ")), "?")
    out = cli("olga", "listen", "--as", "t", "--wait", "10")
    check("…whose answer reaches the session that asked", "fixed: a missing column" in out and 'from="alex/wh"' in out, out)
    # A second session in warehouse: only an explicit reply goes back to wh.
    cli("alex", "listen", "--as", "wh2", "--wait", "0", cwd=WH)
    out = cli("olga", "send", "alex/warehouse", "--from", "olga/t", "--reply-to", answer_id, "thanks, works now")
    check("scenario 6: an explicit reply to the project goes back to the session it answers",
          answer_id != "?" and "in alex's inbox" not in out and "refused" not in out, out)
    out = cli("alex", "listen", "--as", "wh", "--wait", "10", cwd=WH)
    check("…wh", "thanks, works now" in out, out)
    # From another of olga's sessions, which asked nobody there: two sessions could take it, so alex's inbox.
    cli("olga", "listen", "--as", "u", "--wait", "0")
    out = cli("olga", "send", "alex/warehouse", "--from", "olga/u", "who knows the import?")
    check("scenario 3: to a project with several sessions online, it waits in alex's inbox, and olga hears so",
          "in alex's inbox: 2 sessions of warehouse are online" in out, out)
    out = cli("olga", "send", "alex/tabgent", "--from", "olga/t", "anyone on tabgent?")
    check("scenario 4: to a project with no session online, it waits in alex's inbox, and olga hears so", "in alex's inbox" in out, out)
    out = shown("alex", "olga 的消息待分配")
    check("…and alex's screen says something waits there", "olga 的消息待分配" in out, out)
    out = cli("olga", "send", "alex/nope", "--from", "olga/t", "x")
    check("scenario 5: an address alex has no project for is refused at once", "→ alex/nope" not in out and "no session called" in out, out)
    want = "alex has no project or session called 'nope'; alex's projects: lobby, tabgent, warehouse"
    out = until("nina", ["send", "alex/nope", "x"], lambda o: want in o)
    check("…and a machine of this build lists his projects", want in out, out)
    # nina's own group message, from her machine tab, to her project on desk that has no session: skipped there, as
    # she hears; never in her inbox, nor on desk's screen.
    NOTES = os.path.join(D, "projects", "notes")
    os.makedirs(NOTES)
    out = cli("nina", "project", "add", NOTES)
    check("nina registers notes on desk, with no session in it", "Registered " in out, out)
    cli("nina3", "listen", "--as", "terminal", "--wait", "0")
    out = until("nina3", ["send", "nina/*", "--from", "nina/terminal", "standup in 5 (e2e test, ignore)"], lambda o: "notes" in o)
    check("nina's group message from tab skips her project on desk no one session takes, and she hears so",
          "skipped: no one session of notes on desk" in out, out)
    shown_desk = shown("nina", "standup in 5", secs=3)
    check("…which doesn't pop up on desk", "standup in 5" not in shown_desk, shown_desk)
    for w in ("alex", "olga"):
        cli(w, "stop")
    cli("olga", "team")
    out = until("alex", ["team"], lambda o: re.search(r"olga\s+oldbox\s+(direct|relay)", o))
    check("after both restart, people stay verified", "alex (verified)" in out and "nina (verified)" in out
          and re.search(r"olga\s+oldbox\s+(direct|relay)", out) is not None, out)
finally:
    for w in WHO:
        subprocess.run([WHO[w][0], "stop"], env=env(w), capture_output=True, timeout=30)
    RELAY.close()
log = open(UNEXPECTED).read() if os.path.exists(UNEXPECTED) else ""
check("nothing opened a browser or reached the real notifications", log == "", log)
print(f"\n{sum(results)}/{len(results)} checks passed  (state in {D})")
raise SystemExit(0 if all(results) else 1)
