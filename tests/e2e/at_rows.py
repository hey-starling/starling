"""One row a person in every host's @ list, with the real hosts: a team with 春林（chunlin）, whose computer takes
messages as a whole (Lead on) and has three projects on the network; typing @春林, @chun and @chunlin, of what Reason
Network puts in each host's list, exactly one row is chunlin's. Run before every release, and whenever Claude Code or
Codex update.

    cargo build && python3 tests/e2e/at_rows.py

Hosts asked, each the way it searches for its @ list:
- Codex CLI, and the ChatGPT/Codex desktop app's own codex where it is installed: `codex app-server`'s
  `fuzzyFileSearch`, the file search behind their @, rooted at the session's folder;
- Claude Code in a terminal: its engine's `file_suggestions` (as a host asks it), and its TUI typing `@春林` in tmux;
- Claude's desktop app: its local conversations list what `git ls-files` gives in the folder and in each repository one
  level below it (no engine, no skills folder); that rule is applied here, as the app has no way to be driven.
From the project's main checkout, from a linked worktree beside it, from one inside it that its git ignores (where
Claude Code puts its own, `.claude/worktrees/…`), and from one inside it that it doesn't: Codex's search, which goes
into every folder below the session's, finds no file of ours there (they would be a second row from the main
checkout), so a person is no row in a Codex session in that one; typed out, `@chunlin` sends all the same.

Isolated as tests/e2e/acceptance.py is (two daemons, a one-off team, a home each); the hosts get a home of their own
too, a fake API key and an API at 127.0.0.1:1: nothing reaches a model. Needs `claude`, `codex` and tmux on PATH.
"""
import glob
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import time

sys.path.insert(0, str(Path(__file__).resolve().parent))
import acceptance as A  # noqa: E402

CLAUDE, CODEX = shutil.which("claude"), shutil.which("codex")
APP_CODEX = next(iter(glob.glob("/Applications/ChatGPT.app/Contents/Resources/codex-cli/bin/codex")
                      + glob.glob("/Applications/Codex.app/Contents/Resources/codex")), None)
KEY = "sk-ant-api03-reason-network-e2e-fake-key-000000000000"
QUERIES = ["春林", "chun", "chunlin"]
OURS = ("/.rn/", "/.rnet/", "/.rnc/", "/.rn-claude/", "/.reason-addresses/", "/skills/reason-network/",
        "/skills/reason-network-addresses/")
results = []


def check(name, ok, detail=""):
    results.append(ok)
    print(f"{'PASS' if ok else 'FAIL'}: {name}" + ("" if ok else f"\n      {detail}"), flush=True)


def chunlins(paths):
    """Of the paths a host lists, those Reason Network put there for chunlin."""
    return [p for p in paths if any(o in "/" + p for o in OURS) and "chunlin" in p]


def git(cwd, *args):
    subprocess.run(["git", "-C", str(cwd), *args], check=True, capture_output=True,
                   env=dict(os.environ, GIT_CONFIG_GLOBAL=os.devnull, GIT_CONFIG_NOSYSTEM="1"))


def codex_search(binary, home, root, queries):
    """What Codex's @ file search finds for each query, rooted at `root`: `codex app-server`'s `fuzzyFileSearch`."""
    # Its own folder first: an npm install of codex is a script run by the node beside it.
    path = os.pathsep.join([os.path.dirname(os.path.realpath(binary)), os.path.dirname(shutil.which("node") or "/"),
                            "/usr/bin", "/bin"])
    env = {"HOME": str(home), "CODEX_HOME": str(home / ".codex"), "PATH": path, "LANG": "en_US.UTF-8"}
    p = subprocess.Popen([binary, "app-server"], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                         stderr=subprocess.DEVNULL, text=True, env=env, cwd=str(root))

    def ask(i, method, params):
        p.stdin.write(json.dumps({"jsonrpc": "2.0", "id": i, "method": method, "params": params}) + "\n")
        p.stdin.flush()
        for line in p.stdout:
            v = json.loads(line)
            if v.get("id") == i:
                return v.get("result") or {}
        return {}

    out = {}
    try:
        ask(1, "initialize", {"clientInfo": {"name": "reason-network-e2e", "version": "0.0.1"}})
        p.stdin.write(json.dumps({"jsonrpc": "2.0", "method": "initialized"}) + "\n")
        for n, q in enumerate(queries, start=2):
            files = ask(n, "fuzzyFileSearch", {"query": q, "roots": [str(root)], "cancellationToken": None})
            out[q] = [f"{f['root']}/{f['path']}" for f in files.get("files", [])]
    finally:
        p.kill()
    return out


def claude_env(home):
    return {"HOME": str(home), "CLAUDE_CONFIG_DIR": str(home / ".claude"), "USER": os.environ.get("USER", "e2e"),
            "LANG": "en_US.UTF-8", "LC_ALL": "en_US.UTF-8", "TERM": "xterm-256color", "SHELL": "/bin/sh",
            "PATH": "/usr/bin:/bin", "ANTHROPIC_API_KEY": KEY, "ANTHROPIC_BASE_URL": "http://127.0.0.1:1",
            "DISABLE_AUTOUPDATER": "1", "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC": "1",
            "GIT_CONFIG_GLOBAL": os.devnull, "GIT_CONFIG_NOSYSTEM": "1"}


def claude_search(home, cwd, queries):
    """What Claude Code's engine lists for `@` and each query, from `cwd`: `file_suggestions`, as its hosts ask it."""
    args = [CLAUDE, "-p", "--bare", "--verbose", "--no-session-persistence", "--strict-mcp-config", "--mcp-config",
            '{"mcpServers":{}}', "--input-format", "stream-json", "--output-format", "stream-json"]
    p = subprocess.Popen(args, cwd=str(cwd), env=claude_env(home), stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                         stderr=subprocess.DEVNULL, text=True)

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

    out = {}
    try:
        ask("init", {"subtype": "initialize"})
        for n, q in enumerate(queries):
            for attempt in range(20):
                r = ask(f"q{n}-{attempt}", {"subtype": "file_suggestions", "query": q}) or {}
                out[q] = [s["path"] for s in r.get("response", {}).get("suggestions", [])]
                if chunlins(out[q]):
                    break
                time.sleep(0.3)
    finally:
        p.kill()
    return out


def desktop_list(folder):
    """What Claude's desktop app lists for @ in a local conversation in `folder`: what git tracks there, and in each
    repository one level below it."""
    def tracked(d):
        r = subprocess.run(["git", "-C", str(d), "ls-files", "--recurse-submodules"], capture_output=True, text=True)
        return [str(d / f) for f in r.stdout.splitlines()] if r.returncode == 0 else []
    out = tracked(folder)
    for sub in folder.iterdir():
        if sub.is_dir() and (sub / ".git").exists():
            out += tracked(sub)
    return out


def tui_rows(home, cwd, query):
    """The rows Claude Code's TUI shows for `@` and `query`, typed in a tmux pane."""
    tmux = ["tmux", "-f", os.devnull, "-L", f"rn-at-rows-{os.getpid()}"]
    env = " ".join(f"{k}={json.dumps(v)}" for k, v in claude_env(home).items())
    subprocess.run([*tmux, "new-session", "-d", "-s", "tui", "-x", "200", "-y", "50", "-c", str(cwd),
                    f"env -i {env} {CLAUDE}"], check=True)
    try:
        screen = lambda: subprocess.run([*tmux, "capture-pane", "-p", "-t", "tui"],
                                        capture_output=True, text=True).stdout
        deadline = time.time() + 60
        while time.time() < deadline and "❯" not in screen():
            time.sleep(1)
        time.sleep(3)
        subprocess.run([*tmux, "send-keys", "-t", "tui", "-l", "@" + query], check=True)
        rows = []
        deadline = time.time() + 20
        while time.time() < deadline:
            time.sleep(1)
            rows = [l.strip() for l in screen().splitlines() if l.strip().startswith(("+ ", "* ", "@", "◇", "◆"))]
            if chunlins(["/" + r.lstrip("+*@◇◆ ") for r in rows]):
                time.sleep(2)
                rows = [l.strip() for l in screen().splitlines() if l.strip().startswith(("+ ", "* ", "@", "◇", "◆"))]
                break
        return rows, screen()
    finally:
        subprocess.run([*tmux, "kill-server"], capture_output=True)


def main():
    if not (CLAUDE and CODEX and shutil.which("tmux")):
        print("SKIP: needs `claude`, `codex` and tmux on PATH")
        return 0
    if not A.BIN.is_file():
        print("run cargo build first")
        return 1
    # Its real path: Claude Code goes by it (macOS's /tmp is a link), and asks to trust a folder it doesn't know.
    root = Path(os.path.realpath(tempfile.mkdtemp(prefix="rn-rows-", dir="/tmp")))
    suite = A.Suite(root)
    try:
        me, friend = suite.pair()
        # 春林（chunlin）: three projects on the network, Lead on (as it is unless stopped).
        gb = A.Gui(friend)
        for name in ("reason", "island", "docs"):
            A.save(gb, friend.folder(name), name)
        check("春林 sets a nickname", friend.cli("name", "春林").returncode == 0)
        # This machine: a project in git, a worktree beside it and one inside it (as Claude Code puts its own).
        alpha = me.folder("alpha")
        git(alpha, "init", "-q", "-b", "main")
        (alpha / "README.md").write_text("# alpha\n")
        (alpha / ".gitignore").write_text(".claude/worktrees/\n")
        git(alpha, "add", ".")
        git(alpha, "-c", "user.name=e2e", "-c", "user.email=e2e@example.invalid", "commit", "-qm", "init")
        beside = me.projects / "alpha-wt"
        git(alpha, "worktree", "add", "-q", str(beside), "-b", "wt")
        inside = alpha / ".claude" / "worktrees" / "nest"
        git(alpha, "worktree", "add", "-q", str(inside), "-b", "nest")
        # Inside the checkout, and not ignored there.
        unignored = alpha / "wt2"
        git(alpha, "worktree", "add", "-q", str(unignored), "-b", "wt2")
        A.save(A.Gui(me), alpha, "alpha")
        # A project inside another's folder that git ignores there, and a `.ignore` lets back in, which Codex goes by
        # over git's rules: its search from the outer one goes into it.
        outer = me.folder("outer")
        git(outer, "init", "-q", "-b", "main")
        (outer / ".gitignore").write_text("inner/\n")
        (outer / ".ignore").write_text("!inner/\n!inner/**\n")
        inner = outer / "inner"
        inner.mkdir()
        (inner / "README.md").write_text("# inner\n")
        for project in (outer, inner):
            A.save(A.Gui(me), project, project.name)
        # Links Codex's search follows: one to a project inside, which git ignores there, and one to a project outside.
        linked = me.folder("linked")
        git(linked, "init", "-q", "-b", "main")
        (linked / ".gitignore").write_text("hid/\n")
        hid, outside = linked / "hid", me.folder("outside")
        hid.mkdir()
        (linked / "link").symlink_to(hid)
        (linked / "away").symlink_to(outside)
        for project in (linked, hid, outside):
            A.save(A.Gui(me), project, project.name)
        # Three linking round: Codex's search goes on through each link, so from any of them it comes to all three.
        ring = [me.folder(f"ring{n}") for n in (1, 2, 3)]
        for here, there in zip(ring, ring[1:] + ring[:1]):
            (here / f"to-{there.name}").symlink_to(there)
        for project in ring:
            A.save(A.Gui(me), project, project.name)
        # A link to a folder that isn't a project, with a link in it to one that is: Codex's search goes through both.
        start, bridge, end = me.folder("start"), me.projects / "bridge", me.folder("end")
        bridge.mkdir()
        (start / "next").symlink_to(bridge)
        (bridge / "next").symlink_to(end)
        for project in (start, end):
            A.save(A.Gui(me), project, project.name)
        # Both hosts run Reason Network's hook (Codex) and plugin (Claude Code): the daemon keeps their address files.
        codex_home = me.home / ".codex"
        codex_home.mkdir(parents=True, exist_ok=True)
        (codex_home / "hooks.json").write_text(json.dumps({"hooks": {"UserPromptSubmit": [{"hooks": [
            {"type": "command", "command": f"{me.binary} hook codex user-prompt-submit"}]}]}}))
        claude_dir = me.home / ".claude"
        (claude_dir / "settings.json").write_text(json.dumps({"enabledPlugins": {"reason-network@reason-network": True}}))
        (claude_dir / ".claude.json").write_text(json.dumps({
            "hasCompletedOnboarding": True, "lastOnboardingVersion": "9.9.9", "theme": "dark", "numStartups": 5,
            "customApiKeyResponses": {"approved": [KEY[-20:]], "rejected": []},
            "projects": {str(p): {"hasTrustDialogAccepted": True, "allowedTools": []}
                         for p in (alpha, beside, inside, unignored)}}))
        skills = claude_dir / "skills" / "reason-network"
        want = [alpha / ".rn" / "春林（chunlin）", skills / "春林（chunlin）.md"]
        A.until(lambda: [p.exists() for p in want], all, "the daemon's address files for 春林", 90)
        app = Path("/Applications/Claude.app").is_dir()
        if app:
            A.until(lambda: (alpha / ".rnc" / "春林（chunlin）").exists(), bool, "the desktop app's folder", 60)
        # What is on disk: one file for chunlin in each folder of ours, none for their projects, nothing left of names
        # engines before used.
        A.until(lambda: (beside / ".rn" / "春林（chunlin）").exists(), bool, "the worktree's address files", 60)
        A.until(lambda: (outer / ".rn" / "春林（chunlin）").exists(), bool, "the outer project's address files", 60)
        A.until(lambda: (linked / ".rn" / "春林（chunlin）").exists(), bool, "the linking project's address files", 60)
        for project in (hid, outside):
            check(f"{project.name} (a link in linked comes to it): no files of Codex's", not (project / ".rn").exists(),
                  sorted(p.name for p in project.iterdir()))
        A.until(lambda: [p for p in ring if (p / ".rn" / "春林（chunlin）").exists()], bool, "the ring's files", 60)
        kept = [p.name for p in ring if (p / ".rn").exists()]
        check("three linking round: one of them keeps Codex's files, never none", len(kept) == 1, kept)
        A.until(lambda: (start / ".rn" / "春林（chunlin）").exists(), bool, "the bridging project's files", 60)
        check("end (start/next/next comes to it, through a folder that isn't a project): no files of Codex's",
              not (end / ".rn").exists(), sorted(p.name for p in end.iterdir()))
        check("inner (git ignores it, .ignore lets it back in): no files of Codex's", not (inner / ".rn").exists(),
              sorted(p.name for p in inner.iterdir()))
        check("wt2 (inside the checkout, not ignored there): no files of Codex's",
              not (unignored / ".rn").exists(), sorted(p.name for p in unignored.iterdir()))
        for folder in [alpha, beside, inside, skills] + [f / ".rnc" for f in (alpha, beside, inside, unignored) if app]:
            base = folder if folder.name in (".rnc", "reason-network") else folder / ".rn"
            names = sorted(p.name for p in base.iterdir()) if base.is_dir() else []
            his = [n for n in names if "chunlin" in n]
            check(f"{base}: one file for chunlin, none for his projects", len(his) == 1 and "+" not in his[0], names)
        for folder in (alpha, beside, inside):
            check(f"{folder.name}: no legacy .reason-addresses", not (folder / ".reason-addresses").exists())
        # The hosts.
        hosts = [("Codex CLI", CODEX)] + ([("ChatGPT/Codex desktop app's codex", APP_CODEX)] if APP_CODEX else [])
        for label, binary in hosts:
            for where in (alpha, beside, inside):
                for q, paths in codex_search(binary, me.home, where, QUERIES).items():
                    found = chunlins(paths)
                    check(f"{label} from {where.name}: @{q} lists one row of ours for chunlin", len(found) == 1,
                          found or paths[:8])
            for q, paths in codex_search(binary, me.home, outer, QUERIES).items():
                found = chunlins(paths)
                check(f"{label} from outer (inner: git ignores it, .ignore lets it in): @{q} lists one row of ours",
                      len(found) == 1, found or paths[:8])
            for q, paths in codex_search(binary, me.home, linked, QUERIES).items():
                found = chunlins(paths)
                check(f"{label} from linked (links to hid, git-ignored, and to outside): @{q} lists one row of ours",
                      len(found) == 1, found or paths[:8])
            for q, paths in codex_search(binary, me.home, start, QUERIES).items():
                found = chunlins(paths)
                check(f"{label} from start (start/next -> bridge, not a project; bridge/next -> end): @{q} lists one "
                      "row of ours", len(found) == 1, found or paths[:8])
            for where in ring:
                for q, paths in codex_search(binary, me.home, where, QUERIES).items():
                    found = chunlins(paths)
                    check(f"{label} from {where.name} (three linking round): @{q} lists one row of ours",
                          len(found) == 1, found or paths[:8])
            for q, paths in codex_search(binary, me.home, unignored, QUERIES).items():
                check(f"{label} from wt2: @{q} lists no row of ours (never two from alpha)", not chunlins(paths),
                      chunlins(paths))
        for where in (alpha, beside, inside, unignored):
            for q, paths in claude_search(me.home, where, QUERIES).items():
                found = chunlins(paths)
                check(f"Claude Code engine from {where.name}: @{q} lists one row of ours for chunlin", len(found) == 1,
                      found or paths[:8])
        for q in QUERIES:
            rows, screen = tui_rows(me.home, alpha, q)
            found = [r for r in rows if "chunlin" in r]
            check(f"Claude Code TUI in alpha: @{q} shows one row of ours for chunlin", len(found) == 1,
                  rows or screen[-1500:])
            print(f"INFO: Claude Code TUI rows for @{q}: {rows}", flush=True)
        # Not a project: the folder holding them (no git), where a session is off the network and sends nothing. What
        # Codex lists there is said, not checked: its search goes into each project's folder, and finds each one's file.
        for label, binary in hosts:
            for q, paths in codex_search(binary, me.home, me.projects, QUERIES[:1]).items():
                print(f"INFO: {label} from the folder holding the projects: @{q}: {chunlins(paths)}", flush=True)
        # Claude Code there lists what ripgrep does: Codex's files are out of it (`.rgignore`), its own .md is the row.
        for q, paths in claude_search(me.home, me.projects, QUERIES).items():
            found = chunlins(paths)
            check(f"Claude Code engine from the folder holding the projects: @{q} lists one row of ours for chunlin",
                  len(found) == 1, found)
        if app:
            for where in (alpha, beside, inside, unignored):
                found = chunlins(desktop_list(where))
                check(f"Claude desktop app's list (git ls-files rule) in {where.name}: one row for chunlin",
                      len(found) == 1, found)
        else:
            print("SKIP: Claude's desktop app isn't here")
    finally:
        suite.close()
        shutil.rmtree(root, ignore_errors=True)
    print(f"\n{sum(results)}/{len(results)} passed")
    return 0 if results and all(results) else 1


if __name__ == "__main__":
    sys.exit(main())
