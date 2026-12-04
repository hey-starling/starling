"""Codex delivery against an isolated daemon, fake queue CLI and disposable rollouts.

Ordinary wake mail for an interactive thread uses the native queue, including while its current turn runs. Hooks
and check_inbox must not consume that mail, even when a queue attempt failed and is waiting for its retry. FYI mail
and single-turn exec/reception runs retain their hook/pull delivery. The fake CLI proves which payload the daemon
queued and how often, not what a real Codex window displays. No user setup, history, team, model or service is used.

    cargo build && python3 tests/e2e/codex_busy.py     # about one minute: one real queue retry back-off
"""
import json
from pathlib import Path
import os
import socket
import sqlite3
import subprocess
import sys
import tempfile
import threading
import time
import traceback

ROOT = Path(__file__).resolve().parents[2]
BIN = ROOT / "target/debug/reason-network"
results = []
lock = threading.Lock()


def check(name, ok, detail=""):
    with lock:
        results.append(ok)
        print(f"{'PASS' if ok else 'FAIL'}: {name}" + ("" if ok else f"\n      {detail}"), flush=True)


def wait_for(predicate, seconds=10):
    deadline = time.monotonic() + seconds
    while not predicate() and time.monotonic() < deadline:
        time.sleep(0.05)
    return predicate()


with tempfile.TemporaryDirectory(prefix="rn-codex-") as temporary:
    root = Path(temporary)
    home, state, projects = [root / n for n in ("home", "state", "projects")]
    for path in (home, state, projects):
        path.mkdir()
    attempted, accepted, fail = [root / n for n in ("queue-attempts.log", "queue-accepted.log", "queue-fail")]
    fake = root / "codex"
    fake.write_text(
        '#!/bin/sh\nprintf "%s\\n" "$*" >> "$CODEX_QUEUE_ATTEMPTS"\n'
        'if [ "$3" = "thread-retry-codex" ] && [ -e "$CODEX_QUEUE_FAIL" ]; then\n'
        '  echo "test app-server unavailable" >&2; exit 1\nfi\n'
        'printf "%s\\n" "$*" >> "$CODEX_QUEUE_ACCEPTED"\n')
    fake.chmod(0o755)
    prefixes = ("CLAUDE", "CODEX", "CURSOR", "REASON", "TINCAN", "GH_", "GITHUB_", "GIT_", "AO_")
    env = {k: v for k, v in os.environ.items() if not k.startswith(prefixes)}
    env.update(HOME=str(home), USERPROFILE=str(home), XDG_CONFIG_HOME=str(home / ".config"),
               XDG_DATA_HOME=str(home / ".local/share"), XDG_CACHE_HOME=str(home / ".cache"),
               CODEX_HOME=str(home / ".codex"), CLAUDE_CONFIG_DIR=str(home / ".claude"),
               CURSOR_CONFIG_DIR=str(home / ".cursor"), GH_CONFIG_DIR=str(home / ".config/gh"),
               REASON_NETWORK_HOME=str(state), REASON_NETWORK_NO_MDNS="1", REASON_NETWORK_NO_SERVICE="1",
               REASON_NETWORK_NO_UPDATE="1", REASON_NETWORK_NO_TRAY="1", REASON_NETWORK_MACHINE="box",
               REASON_NETWORK_CODEX_BIN=str(fake), CODEX_QUEUE_ATTEMPTS=str(attempted),
               CODEX_QUEUE_ACCEPTED=str(accepted), CODEX_QUEUE_FAIL=str(fail),
               GIT_CONFIG_GLOBAL=os.devnull, GIT_CONFIG_NOSYSTEM="1")
    for cli in ("CLAUDE", "CURSOR-AGENT", "GROK", "GEMINI", "COPILOT", "OPENCODE", "PI", "REASON",
                "OSASCRIPT", "OPEN", "XDG-OPEN", "NOTIFY-SEND", "GH"):
        env["REASON_NETWORK_" + cli + "_BIN"] = str(root / "missing-cli")
    (state / "config.toml").write_text(
        'person="alex"\nreason=false\nlan=false\ntray=false\nauto_update=false\n'
        '[[project]]\npath=' + json.dumps(str(projects.resolve())) + '\nname="test"\npick=false\n')

    def run(*args, payload=None, cwd=projects):
        result = subprocess.run([BIN, *args], env=env, cwd=cwd,
                                input=json.dumps(payload) if payload else None,
                                capture_output=True, text=True, timeout=30)
        assert result.returncode == 0, result.stdout + result.stderr
        return (result.stdout + result.stderr).strip()

    def daemon(request, sent=None):
        with socket.socket(socket.AF_UNIX) as client:
            client.settimeout(15)
            client.connect(str(state / "network.sock"))
            client.sendall((json.dumps({"id": 1, **request}) + "\n").encode())
            if sent:
                sent.set()
            response = json.loads(client.makefile().readline())
        assert response.get("ok"), response
        return response.get("result")

    def queue_text(path=accepted):
        return path.read_text() if path.exists() else ""

    def queued(body, path=accepted):
        return queue_text(path).count(body)

    def recorded(body):
        with sqlite3.connect(state / "network.db") as db:
            db.row_factory = sqlite3.Row
            row = db.execute("SELECT id, wake, read_at, delivery_method, expect FROM messages WHERE body = ?",
                             (body,)).fetchone()
            return dict(row) if row else {}

    def handed(body):
        return recorded(body).get("read_at") is not None

    class Thread:
        def __init__(self, name, transcript=True, native=False):
            self.name = f"{name}-codex"
            self.id = f"thread-{self.name}"
            self.key = f"codex:{self.id}"
            self.cwd = projects / name
            self.cwd.mkdir()
            self.rollout = root / f"rollout-{name}.jsonl" if transcript else None
            if native:
                folder = home / ".codex/sessions/2026/10/24"
                folder.mkdir(parents=True, exist_ok=True)
                self.rollout = folder / f"rollout-test-{self.id}.jsonl"
            if self.rollout:
                self.record("session_meta", top=True)

        def record(self, kind, top=False, **extra):
            line = {"timestamp": "2026-10-22T00:00:00.000Z"}
            if top:
                line.update(type=kind, payload={"id": self.id})
            else:
                line.update(type="event_msg", payload={"type": kind, **extra})
            with self.rollout.open("a") as output:
                output.write(json.dumps(line) + "\n")

        def hook(self, event, transcript=True):
            payload = {"session_id": self.id, "cwd": str(self.cwd), "pid": os.getpid()}
            if self.rollout and transcript:
                payload["transcript_path"] = str(self.rollout)
            return run("hook", "codex", event, payload=payload, cwd=self.cwd)

        def start_turn(self):
            self.record("task_started", turn_id="t", turn_attribution={"turn_trigger": "composer"})
            self.hook("user-prompt-submit")

        def send(self, body, *flags):
            return run("send", self.name, *flags, body)

        def inbox(self, **extra):
            return daemon({"op": "inbox", "key": self.key, **extra})

    def native_queue():
        for name, ending in (("busy", None), ("completed", "task_complete"), ("interrupted", "turn_aborted"),
                             ("failed", "failed"), ("stop", "stop")):
            thread = Thread(name)
            thread.start_turn()
            thread.hook("post-tool-use")
            if ending == "stop":
                thread.hook("stop")  # Stop was called, but the rollout still records an active turn.
            elif ending:
                thread.record("task_complete" if ending == "failed" else ending, turn_id="t",
                              **({"error": {"message": "stream disconnected"}} if ending == "failed" else {}))
            body = f"native message for {name}"
            thread.send(body)
            check(f"{name}: native queue accepted once", wait_for(lambda: queued(body) == 1) and
                  wait_for(lambda: handed(body)), (recorded(body), queue_text()))
            check(f"{name}: native payload includes the mail header and body",
                  f"queue --thread {thread.id} --message [reason-network-message " in queue_text() and
                  "📨 **Peerly 来信**" in queue_text() and
                  body in queue_text(), queue_text())
            hidden = [thread.hook(event) for event in ("post-tool-use", "stop", "user-prompt-submit")]
            check(f"{name}: hooks do not deliver its body again", all(body not in text for text in hidden), hidden)
            check(f"{name}: later hooks do not queue it again", queued(body) == 1, queue_text())
            check(f"{name}: stored delivery remains native queue",
                  recorded(body).get("delivery_method") == "codex_queue", recorded(body))

    def waiting_poll():
        thread = Thread("polling")
        thread.start_turn()
        sent, answer = threading.Event(), []

        def poll():
            answer.append(daemon({"op": "inbox", "key": thread.key, "wait_secs": 3}, sent))

        waiter = threading.Thread(target=poll)
        waiter.start()
        assert sent.wait(timeout=5)
        # Let the server install its waiter before another connection sends the message.
        time.sleep(0.2)
        body = "mail while check_inbox waits"
        thread.send(body)
        check("polling: native queue still receives wake mail", wait_for(lambda: queued(body) == 1), queue_text())
        waiter.join(timeout=10)
        check("polling: its pending tool call receives no hidden body",
              not waiter.is_alive() and len(answer) == 1 and not answer[0]["messages"], answer)
        check("polling: hooks do not repeat the body", body not in thread.hook("post-tool-use"))

    def retry_busy():
        thread = Thread("retry")
        thread.start_turn()
        fail.touch()
        body = "native delivery after queue retry"
        try:
            thread.send(body)
            log = root / "daemon.log"
            assert wait_for(lambda: "test app-server unavailable" in log.read_text()), "queue failure not recorded"
            check("queue failure: first attempt failed without acceptance",
                  queued(body, attempted) == 1 and queued(body) == 0 and not handed(body), recorded(body))
            for event in ("post-tool-use", "stop", "user-prompt-submit"):
                check(f"queue back-off: {event} cannot consume wake mail", body not in thread.hook(event))
            for peek in (False, True):
                inbox = thread.inbox(peek=peek)
                check(f"queue back-off: check_inbox peek={peek} cannot consume wake mail",
                      not inbox["messages"], inbox)
            check("queue back-off: message remains unread", not handed(body), recorded(body))
        finally:
            fail.unlink(missing_ok=True)
        # The real back-off is one minute; the thread remains busy throughout it.
        check("queue retry: accepted during the still-running turn",
              wait_for(lambda: queued(body) == 1 and handed(body), seconds=70), queue_text())
        check("queue retry: one failed attempt and one accepted delivery",
              queued(body, attempted) == 2 and queued(body) == 1, queue_text(attempted))
        check("queue retry: hooks and pulls do not deliver a second copy",
              body not in thread.hook("post-tool-use") and not thread.inbox()["messages"])

    def exec_running():
        for name, trigger in (("exec", "exec"), ("reception", "reason_network")):
            thread = Thread(name, native=True)
            thread.record("task_started", turn_id="t", turn_attribution={"turn_trigger": trigger})
            thread.hook("user-prompt-submit", transcript=False)
            body = f"message for the {name} single turn"
            thread.send(body)
            output = thread.hook("post-tool-use", transcript=False)
            check(f"{name}: a single-turn run keeps hook delivery",
                  body in output and queued(body) == 0, (output, queue_text()))
            check(f"{name}: hook delivery occurs once", body not in thread.hook("post-tool-use", transcript=False))

    def fyi_mail():
        thread = Thread("fyi")
        thread.start_turn()
        body = "FYI fetched at the next explicit inbox check"
        thread.send(body, "--fyi")
        check("FYI: not queued and no mid-turn hook delivery",
              queued(body) == 0 and body not in thread.hook("post-tool-use"), recorded(body))
        inbox = thread.inbox()
        check("FYI: explicit check_inbox still receives it", body in inbox["text"], inbox)
        check("FYI: explicit pull confirms only this delivery", handed(body) and not thread.inbox()["messages"])
        body = "FYI shown when the current turn stops"
        thread.send(body, "--fyi")
        check("FYI: a pause still gets its non-waking mail", body in thread.hook("stop"))
        check("FYI: none was queued", queued("FYI") == 0, queue_text())

    def no_rollout():
        thread = Thread("norollout", transcript=False)
        thread.hook("user-prompt-submit")
        body = "native mail without a known rollout"
        thread.send(body)
        check("no rollout: native queue remains usable", wait_for(lambda: queued(body) == 1), queue_text())
        check("no rollout: hooks do not repeat the body", body not in thread.hook("post-tool-use"))

    def missing_cli():
        # Keep the thread's native delivery identity when a previously available CLI temporarily disappears.
        # Only run after the concurrent scenarios: moving their shared fake CLI would invalidate their assertions.
        thread = Thread("missing-cli")
        thread.start_turn()
        backup = fake.with_suffix(".saved")
        fake.rename(backup)
        body = "native mail while its CLI is temporarily missing"
        try:
            thread.send(body)
            assert wait_for(lambda: f"codex delivery to {thread.key} failed" in
                            (root / "daemon.log").read_text()), "missing CLI failure not recorded"
            check("missing CLI: failed delivery remains unhanded", not handed(body), recorded(body))
            for event in ("post-tool-use", "stop", "user-prompt-submit"):
                check(f"missing CLI: {event} cannot hide its body", body not in thread.hook(event))
            check("missing CLI: explicit inbox cannot consume its body", not thread.inbox()["messages"])
            check("missing CLI: delivery remains native queue",
                  recorded(body).get("delivery_method") == "codex_queue" and not handed(body), recorded(body))
        finally:
            backup.rename(fake)

    def scenario(function):
        try:
            function()
        except Exception:
            check(function.__name__ + ": completed without an exception", False, traceback.format_exc())

    with (root / "daemon.log").open("w+") as daemon_log:
        process = subprocess.Popen([BIN, "daemon"], env=env, cwd=projects, stdin=subprocess.DEVNULL,
                                   stdout=daemon_log, stderr=subprocess.STDOUT)
        try:
            assert wait_for(lambda: (state / "network.sock").exists() or process.poll() is not None, 20)
            assert process.poll() is None, "isolated daemon exited before binding its socket"
            scenarios = [retry_busy, native_queue, waiting_poll, exec_running, fyi_mail, no_rollout]
            threads = [threading.Thread(target=scenario, args=(function,)) for function in scenarios]
            for thread in threads:
                thread.start()
            for thread in threads:
                thread.join()
            scenario(missing_cli)
        finally:
            try:
                run("stop")
            finally:
                if process.poll() is None:
                    process.terminate()
                try:
                    process.wait(timeout=5)
                except subprocess.TimeoutExpired:
                    process.kill()
                    process.wait(timeout=5)

    failed = results.count(False)
    print(f"\n{len(results) - failed}/{len(results)} passed")
    sys.exit(1 if failed else 0)
