# A stand-in for a daemon holding a state folder (its lock, `daemon.lock`; its socket, `network.sock`), for tests:
#   polite    an older engine's (0.12.3): a request it doesn't know is a bad one; `shutdown`, it exits
#   stubborn  the same, but it takes no `shutdown` nor SIGTERM
#   ours      this engine's, at the version given: it answers `version`; a `shutdown` it records (`got-shutdown`), and
#             stays
# It writes `<pid>.ready` in the folder once it holds the lock and listens.
import fcntl, json, os, signal, socket, sys, threading

state, mode = sys.argv[1], sys.argv[2]
version = sys.argv[3] if len(sys.argv) > 3 else ""
if mode == "stubborn":
    signal.signal(signal.SIGTERM, signal.SIG_IGN)
lock = open(os.path.join(state, "daemon.lock"), "a+")
fcntl.flock(lock, fcntl.LOCK_EX)
lock.seek(0)
lock.truncate()
lock.write(str(os.getpid()))
lock.flush()
sock = os.path.join(state, "network.sock")
if os.path.exists(sock):
    os.unlink(sock)
srv = socket.socket(socket.AF_UNIX)
srv.bind(sock)
srv.listen(16)
open(os.path.join(state, "%d.ready" % os.getpid()), "w").close()


def serve(c):
    """Answers each request on the connection, as a daemon does, until it closes."""
    for line in c.makefile():
        try:
            frame = json.loads(line)
        except ValueError:
            frame = {}
        op, rid = frame.get("op"), frame.get("id", 0)
        if op == "shutdown":
            c.sendall((json.dumps({"id": rid, "ok": True, "result": None}) + "\n").encode())
            if mode == "ours":
                open(os.path.join(state, "got-shutdown"), "w").close()
            elif mode == "polite":
                os.unlink(sock)
                os._exit(0)
        elif mode == "ours" and op == "version":
            info = {"engine": "maxgent-ai/reason", "version": version, "pid": os.getpid()}
            c.sendall((json.dumps({"id": rid, "ok": True, "result": info}) + "\n").encode())
        else:
            error = "bad request: unknown variant `%s`, expected one of `register`, `shutdown`" % op
            c.sendall((json.dumps({"id": 0, "ok": False, "error": error}) + "\n").encode())


def handle(c):
    try:
        serve(c)
    except OSError:
        pass
    c.close()


# Each connection is served on its own, as a daemon does: one a client keeps open holds up no other.
while True:
    conn, _ = srv.accept()
    threading.Thread(target=handle, args=(conn,), daemon=True).start()
