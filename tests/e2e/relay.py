"""Shared loopback-only iroh relay fixture; startup failure never falls back to public relays."""
import atexit
from contextlib import closing
import os
from pathlib import Path
import re
import socket
import subprocess
import threading
import time

ROOT = Path(__file__).resolve().parents[2]


def free_port():
    with closing(socket.socket()) as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


def until(call, accepts, message, seconds):
    deadline = time.monotonic() + seconds
    while True:
        value = call()
        if accepts(value):
            return value
        if time.monotonic() >= deadline:
            raise AssertionError(message)
        time.sleep(0.1)


def expect(value, message):
    if not value:
        raise AssertionError(message)


class Relay:
    """The team's own relay: `iroh-relay --dev` on a fixed local port, or that port refusing or resetting."""

    def __init__(self, binary, root):
        self.binary, self.port = binary, free_port()
        self.url = f"http://127.0.0.1:{self.port}"
        self.config = root / "relay.toml"
        self.config.write_text(f'enable_relay = true\nhttp_bind_addr = "127.0.0.1:{self.port}"\n'
                               'enable_quic_addr_discovery = false\nenable_metrics = false\n')
        self.log = (root / "relay.log").open("a")
        self.p = self.resetter = None
        atexit.register(self.close)

    def start(self):
        self.stop()
        self.p = subprocess.Popen([str(self.binary), "--dev", "--config-path", str(self.config)], stdout=self.log,
                                  stderr=self.log, stdin=subprocess.DEVNULL, start_new_session=True)
        def up():
            expect(self.p.poll() is None, "test relay exited; see relay.log")
            try:
                with closing(socket.create_connection(("127.0.0.1", self.port), 1)):
                    return True
            except OSError:
                return False
        until(up, bool, "test relay listening", 20)

    def reset(self):
        """Accepts each connection and resets it at once."""
        self.stop()
        listener = socket.socket()
        listener.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        listener.bind(("127.0.0.1", self.port))
        listener.listen()
        listener.settimeout(0.2)
        stop = threading.Event()
        def serve():
            while not stop.is_set():
                try:
                    conn, _ = listener.accept()
                except socket.timeout:
                    continue
                except OSError:
                    break
                conn.setsockopt(socket.SOL_SOCKET, socket.SO_LINGER, b"\x01\x00\x00\x00\x00\x00\x00\x00")
                conn.close()
            listener.close()
        thread = threading.Thread(target=serve, daemon=True)
        thread.start()
        self.resetter = (stop, thread)

    def stop(self):
        if self.p and self.p.poll() is None:
            self.p.terminate()
            self.p.wait(10)
        self.p = None
        if self.resetter:
            self.resetter[0].set()
            self.resetter[1].join(5)
            self.resetter = None

    def close(self):
        self.stop()
        self.log.close()


def relay_binary(given=None):
    if given:
        return Path(given)
    version = re.search(r'name = "iroh-relay"\nversion = "([^"]+)"', (ROOT / "Cargo.lock").read_text())[1]
    home = ROOT / "target" / "e2e-relay" / version
    binary = home / "bin" / "iroh-relay"
    if not binary.exists():
        env = dict(os.environ, CARGO_TARGET_DIR=str(home / "build"))
        subprocess.run(["cargo", "install", "iroh-relay", "--version", "=" + version, "--features", "server",
                        "--locked", "--root", str(home)], env=env, check=True)
    return binary

