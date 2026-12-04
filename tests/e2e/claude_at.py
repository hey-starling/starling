"""Claude Code's own @ finds teammates' projects, and picking one sends the prompt, with no model turn: in its terminal
TUI (driven in tmux), and in the Claude desktop app's own engine as far as an engine goes (its search, as the app asks
it for a remote conversation; a prompt the app hands it). The address files this rests on (`.md` files in a folder of
Claude Code's skills folder, which its @ lists beside a project's files) are no promise of Claude Code's: run this
before every release, and whenever Claude Code or its desktop app updates.

The desktop app's own conversations don't ask the engine what @ lists: the app lists what git tracks in the folder
itself, and in a repository just below it (the daemon's `.rnc`, where the app is). doctor says so (checked here); what
the app shows is checked by hand in it.

    cargo build && python3 tests/e2e/claude_at.py

Needs tmux and `claude` on PATH; on macOS with Claude's desktop app, its engine is checked too (skipped without it).
Isolated: a home of its own (its own ~/.claude, no keychain), its own daemon and one-off team. Claude Code gets a fake
API key and an API at 127.0.0.1:1: nothing reaches a model, and a turn that started would fail at once.
"""
import atexit, glob, json, os, re, shutil, subprocess, sys, tempfile, time, uuid

from pathlib import Path
from relay import Relay, relay_binary

ROOT = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
BIN = os.path.join(ROOT, "target", "debug", "reason-network")
CLAUDE = shutil.which("claude")
DESKTOP = sorted(glob.glob(os.path.expanduser(
    "~/Library/Application Support/Claude/claude-code/*/*/claude.app/Contents/MacOS/claude")),
    key=lambda p: [int(x) if x.isdigit() else 0 for x in re.split(r"[.-]", p.split("/claude-code/")[1].split("/")[0])])
KEY = "sk-ant-api03-reason-network-e2e-fake-key-000000000000"
D = os.path.realpath(tempfile.mkdtemp(prefix="reason-network-claude-at-"))
HOME = os.path.join(D, "home")
TMUX = ["tmux", "-f", os.devnull, "-L", f"rn-claude-at-{os.getpid()}"]
bindir = os.path.join(D, "bin")
os.makedirs(bindir)
if CLAUDE:
    os.symlink(os.path.realpath(CLAUDE), os.path.join(bindir, "claude"))
env = {
    "HOME": HOME, "USER": os.environ.get("USER", "e2e"), "LANG": "en_US.UTF-8", "LC_ALL": "en_US.UTF-8",
    "TERM": "xterm-256color", "TMPDIR": os.path.join(D, "tmp"), "SHELL": "/bin/sh",
    # Ours first; claude alone of the agents (setup wires what it finds).
    "PATH": os.pathsep.join([os.path.dirname(BIN), bindir, "/usr/bin", "/bin", "/usr/sbin", "/sbin"]),
    "REASON_NETWORK_HOME": os.path.join(D, "net"), "REASON_NETWORK_MACHINE": "box", "REASON_NETWORK_NO_MDNS": "1",
    "REASON_NETWORK_NO_SERVICE": "1", "REASON_NETWORK_NO_UPDATE": "1", "REASON_NETWORK_NO_TRAY": "1",
    "GIT_CONFIG_GLOBAL": os.path.join(D, "gitconfig"), "GIT_CONFIG_NOSYSTEM": "1",
    "ANTHROPIC_API_KEY": KEY, "ANTHROPIC_BASE_URL": "http://127.0.0.1:1", "DISABLE_AUTOUPDATER": "1",
    "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC": "1",
}
os.makedirs(env["TMPDIR"])
results = []


def check(name, ok, detail=""):
    results.append(ok)
    print(f"{'PASS' if ok else 'FAIL'}: {name}" + ("" if ok else f"\n      {detail}"), flush=True)


def run(*args, cwd=None, timeout=60):
    r = subprocess.run(list(args), env=env, capture_output=True, text=True, cwd=cwd or D, timeout=timeout)
    return (r.stdout + r.stderr).strip()


def cleanup():
    subprocess.run([*TMUX, "kill-server"], capture_output=True)
    try:
        run(BIN, "stop", timeout=20)
    except Exception:
        pass
    shutil.rmtree(D, ignore_errors=True)


atexit.register(cleanup)

if not CLAUDE or not shutil.which("tmux"):
    print("SKIP: needs `claude` and tmux on PATH")
    sys.exit(0)

# Two projects of ours, in git; the second with nobody working in it (what is sent to it waits in its inbox).
with open(env["GIT_CONFIG_GLOBAL"], "w") as f:
    f.write("[user]\n\tname = e2e\n\temail = e2e@example.invalid\n[init]\n\tdefaultBranch = main\n")
projects = {name: os.path.join(D, "work", name) for name in ("alpha", "beta")}
for name, path in projects.items():
    os.makedirs(os.path.join(path, "src"))
    for rel, text in (("README.md", f"# {name}\n"), ("src/main.rs", "fn main() {}\n")):
        with open(os.path.join(path, rel), "w") as f:
            f.write(text)
    for cmd in (["git", "init", "-q"], ["git", "add", "."], ["git", "commit", "-qm", "init"]):
        subprocess.run(cmd, cwd=path, env=env, check=True)
os.makedirs(env["REASON_NETWORK_HOME"])
with open(os.path.join(env["REASON_NETWORK_HOME"], "config.toml"), "w") as f:
    f.write("reason = false\ntray = false\nlan = false\nauto_update = false\n")
    for name, path in projects.items():
        f.write(f'\n[[project]]\npath = {json.dumps(path)}\nname = "{name}"\n')
    f.write(f'\n[new_session]\noff = ["alpha", "beta"]\ncodex = "{D}/none"\nclaude = "{D}/none"\n')
# Claude Code as a person who has used it: onboarded, the folders trusted, the (fake) key approved.
os.makedirs(os.path.join(HOME, ".claude"))
with open(os.path.join(HOME, ".claude.json"), "w") as f:
    json.dump({"hasCompletedOnboarding": True, "lastOnboardingVersion": "9.9.9", "theme": "dark", "numStartups": 5,
               "customApiKeyResponses": {"approved": [KEY[-20:]], "rejected": []},
               "projects": {p: {"hasTrustDialogAccepted": True, "allowedTools": []} for p in projects.values()}}, f)
with open(os.path.join(HOME, ".claude", "settings.json"), "w") as f:
    json.dump({}, f)

RELAY = Relay(relay_binary(), Path(D))
RELAY.start()
out = run(BIN, "init", "e2e", "--relay", RELAY.url, "--as", "陈汉斌", "--no-setup")
check("a team, as 陈汉斌 (chen-han-bin)", "chen-han-bin" in out, out)
out = run(BIN, "setup", "--no-service", timeout=180)
check("setup wires Claude Code", "Claude Code" in out and "plugin" in out, out)

# The daemon writes the address files within a pass (15 s), as `.md` in Claude Code's skills folder.
ours = os.path.join(HOME, ".claude", "skills", "reason-network")
want = {f"chen-han-bin-{p}.md" for p in projects}
deadline = time.time() + 60
while time.time() < deadline and not want <= set(os.listdir(ours) if os.path.isdir(ours) else []):
    time.sleep(1)
have = sorted(os.listdir(ours)) if os.path.isdir(ours) else []
check("address files in ~/.claude/skills/reason-network, this machine's projects named by handle alone, no SKILL.md",
      want <= set(have) and "SKILL.md" not in have, have)
beta_file = os.path.join(ours, "chen-han-bin-beta.md")


def suggestions(engine, queries, cwd):
    """What `@` and each query lists in the engine at `engine` (as the desktop app asks it), its barest mode."""
    args = [engine, "-p", "--bare", "--verbose", "--no-session-persistence", "--strict-mcp-config", "--mcp-config",
            '{"mcpServers":{}}', "--input-format", "stream-json", "--output-format", "stream-json"]
    p = subprocess.Popen(args, cwd=cwd, env=env, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                         stderr=subprocess.DEVNULL, text=True)
    out = {}

    def ask(rid, req):
        p.stdin.write(json.dumps({"type": "control_request", "request_id": rid, "request": req}) + "\n")
        p.stdin.flush()
        for line in p.stdout:
            try:
                v = json.loads(line)
            except ValueError:
                continue
            if v.get("type") == "control_response" and v["response"].get("request_id") == rid:
                return v["response"]

    try:
        ask("init", {"subtype": "initialize"})
        for n, q in enumerate(queries):
            for attempt in range(20):
                r = ask(f"q{n}-{attempt}", {"subtype": "file_suggestions", "query": q}) or {}
                out[q] = [s["path"] for s in r.get("response", {}).get("suggestions", [])]
                if out[q]:
                    break
                time.sleep(0.3)
    finally:
        p.kill()
    return out


engines = [("terminal", os.path.realpath(CLAUDE))] + ([("desktop app's engine", DESKTOP[-1])] if DESKTOP else [])
if not DESKTOP:
    print("SKIP: Claude's desktop app isn't here; its engine isn't checked")
for label, engine in engines:
    found = suggestions(engine, ["chen-han-bin-be", "beta"], projects["alpha"])
    for q, paths in found.items():
        top = [os.path.basename(p) for p in paths[:5]]
        check(f"{label} Claude Code: @{q} lists our file in its first 5 rows",
              any(p.endswith("/reason-network/chen-han-bin-beta.md") for p in paths[:5]), top)


def screen(name):
    return subprocess.run([*TMUX, "capture-pane", "-p", "-t", name], capture_output=True, text=True).stdout


def keys(name, *k, literal=False):
    subprocess.run([*TMUX, "send-keys", "-t", name, *(["-l"] if literal else []), *k], check=True)


# The terminal's TUI, as a person uses it: type a name, take the row, write the message, Enter.
shell = " ".join(f"{k}={json.dumps(v)}" for k, v in env.items())
subprocess.run([*TMUX, "new-session", "-d", "-s", "tui", "-x", "200", "-y", "50", "-c", projects["alpha"],
                f"env -i {shell} claude"], check=True)
deadline = time.time() + 60
while time.time() < deadline and "❯" not in screen("tui"):
    time.sleep(1)
time.sleep(3)
keys("tui", "@chen-han-bin-be", literal=True)
rows = []
deadline = time.time() + 15
while time.time() < deadline:
    time.sleep(1)
    rows = [l.strip() for l in screen("tui").splitlines() if l.strip().startswith(("+ ", "* ", "@", "◇"))]
    if any("chen-han-bin-beta" in r for r in rows):
        break
check("TUI: @chen-han-bin-be shows our address file among the rows it shows",
      any("reason-network/chen-han-bin-beta.md" in r for r in rows[:5]), rows)
pick = next((i for i, r in enumerate(rows) if "chen-han-bin-beta" in r), 0)
for _ in range(pick + 1):
    keys("tui", "Down")
    time.sleep(0.3)
keys("tui", "Enter")
time.sleep(1)
keys("tui", " [e2e] 接口更新了", literal=True)
time.sleep(0.5)

def prompt_box(name):
    """The prompt box's text, its lines (wrapped where long) joined."""
    lines = screen(name).splitlines()
    # `❯` and a no-break space lead it.
    at = next((i for i, l in enumerate(lines) if l.startswith("❯")), None)
    if at is None:
        return ""
    box = [lines[at][1:].lstrip(" \u00a0")]
    for l in lines[at + 1:]:
        if l.startswith("─"):
            break
        box.append(l.strip())
    return "".join(box)


box = prompt_box("tui")
check("TUI: taking it puts the file's full path in", box.startswith(f"@{beta_file}"), box)
keys("tui", "Enter")
text = ""
deadline = time.time() + 30
while time.time() < deadline and "✅ 已发出：" not in text:
    time.sleep(1)
    text = screen("tui")
check("TUI: Enter sends it to beta, with no turn of the model",
      "✅ 已发出：" in text and "chen-han-bin" in text and " / beta / 等待分配" in text.replace("\n  ", "")
      and "API Error" not in text, text[-800:])
inbox = run(BIN, "who", "--all")
check("…and beta has it waiting", "beta" in inbox, inbox)

# The desktop app's engine: the prompt as the app hands it over, with its plugins and hooks, ends in a send. Started as
# the app starts one for a conversation: its entrypoint, and its id for the conversation (`local_` and a UUID), which
# Claude Code records as the session's `hostSessionId`. Without that id a young `claude-desktop` session is one of the
# app's own short queries, which isn't on the network and sends nothing.
if DESKTOP:
    desktop = dict(env, CLAUDE_CODE_ENTRYPOINT="claude-desktop", CLAUDE_CODE_HOST_SESSION_ID=f"local_{uuid.uuid4()}")
    p = subprocess.Popen([DESKTOP[-1], "-p", "--verbose", "--input-format", "stream-json", "--output-format",
                          "stream-json", "--no-session-persistence"], cwd=projects["alpha"], env=desktop,
                         stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True)
    prompt = f"@{beta_file} [e2e] from the desktop app"
    p.stdin.write(json.dumps({"type": "user", "message": {"role": "user", "content": prompt}}) + "\n")
    p.stdin.flush()
    result = {}
    deadline = time.time() + 60
    for line in p.stdout:
        try:
            v = json.loads(line)
        except ValueError:
            continue
        if v.get("type") == "result":
            result = v
            break
        if time.time() > deadline:
            break
    p.kill()
    check("desktop app's engine: a picked address file's prompt is sent, no model turn",
          "✅ 已发出：" in str(result.get("result")) and " / beta / 等待分配" in str(result.get("result"))
          and result.get("num_turns") == 0
          and not result.get("duration_api_ms"), json.dumps(result, ensure_ascii=False)[:600])

out = run(BIN, "doctor", cwd=projects["alpha"], timeout=120)
terminal, _, desktop_app = out.partition("Claude desktop app")
check("doctor: the terminal's Claude Code @ finds teammates", "✓ its @ finds teammates" in terminal,
      terminal)
if DESKTOP:
    # The desktop app lists what git tracks in a conversation's folder and in a repository just below it: teammates'
    # projects where the daemon placed its folder for the app (`.rnc`, only where the app is: #133, #135), else none.
    # Either is how it is, not a fault (no ✗, no ✓); a typed @person sends there all the same. As the manifest has it
    # now, which is what doctor read.
    desktop_line = next((l for l in desktop_app.splitlines() if "its @" in l), "")
    try:
        placed = json.load(open(os.path.join(env["REASON_NETWORK_HOME"], "address-files.json"))).get("desktop_dirs")
    except (OSError, ValueError):
        placed = None
    said = "shows teammates, a row a person" if placed else "doesn't show teammates"
    check(f"doctor: the desktop app's @ is said as it is ({'.rnc placed' if placed else 'no .rnc'}: {said!r}; typed "
          "@person sends)",
          desktop_line.startswith("  - its @ list") and said in desktop_line and "type @person" in desktop_line
          and "✗" not in desktop_line and "✓" not in desktop_line, desktop_line)
run(BIN, "setup", "--remove", "--no-service", timeout=180)
left = os.listdir(ours) if os.path.isdir(ours) else []
check("setup --remove takes the address files out", not os.path.exists(ours), left)

print(f"\n{sum(results)}/{len(results)} passed")
sys.exit(0 if all(results) else 1)
