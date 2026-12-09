"""Compare a TCP SOCKS5 fixture and a Unix socket with the same official Firefox."""
import json
import os
from pathlib import Path
import plistlib
import socket
import subprocess
import tempfile
import time

HOST = "harbor-probe.example.com"
PORT = 19387


def receive(connection, length):
    result = bytearray()
    while len(result) < length:
        chunk = connection.recv(length - len(result))
        if not chunk:
            raise EOFError()
        result.extend(chunk)
    return bytes(result)


def serve(connection):
    connection.settimeout(1)
    version, count = receive(connection, 2)
    if version != 5 or 0 not in receive(connection, count):
        return False
    connection.sendall(b"\x05\x00")
    if receive(connection, 4) != b"\x05\x01\x00\x03":
        return False
    host = receive(connection, receive(connection, 1)[0])
    port = int.from_bytes(receive(connection, 2), "big")
    if (host, port) != (HOST.encode(), PORT):
        return False
    connection.sendall(b"\x05\x00\x00\x01\x7f\x00\x00\x01\x00\x50")
    with connection.makefile("rb") as request:
        if request.readline(2048) != b"GET /confirm HTTP/1.1\r\n":
            return False
    connection.sendall(b"HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: 2\r\n\r\nOK")
    return True


def run(executable, unix):
    with tempfile.TemporaryDirectory(dir="/tmp") as directory, socket.socket(
        socket.AF_UNIX if unix else socket.AF_INET
    ) as listener:
        path = Path(directory) / "gate.sock"
        listener.bind(str(path) if unix else ("127.0.0.1", 0))
        if unix:
            path.chmod(0o600)
        listener.listen()
        listener.settimeout(0.3)
        prefs = {
            "network.proxy.type": 1,
            "network.proxy.socks": path.as_uri() if unix else "127.0.0.1",
            "network.proxy.socks_port": 1 if unix else listener.getsockname()[1],
            "network.proxy.socks_version": 5,
            "network.proxy.socks_remote_dns": True,
            "network.proxy.socks5_remote_dns": True,
            "network.proxy.no_proxies_on": "",
            "network.proxy.failover_direct": False,
            "network.proxy.allow_bypass": False,
            "network.trr.mode": 5,
            "browser.startup.page": 0,
            "dom.security.https_first": False,
        }
        (Path(directory) / "user.js").write_text("".join(
            f"user_pref({json.dumps(key)}, {json.dumps(value)});\n" for key, value in prefs.items()
        ))
        browser = subprocess.Popen(
            [executable, "-no-remote", "-profile", directory, "-headless", f"http://{HOST}:{PORT}/confirm"],
            env={**os.environ, "MOZ_DISABLE_NONLOCAL_CONNECTIONS": "1"},
            stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
        )
        try:
            deadline = time.monotonic() + 20
            while time.monotonic() < deadline and browser.poll() is None:
                try:
                    connection, _ = listener.accept()
                except socket.timeout:
                    continue
                with connection:
                    try:
                        if serve(connection):
                            # Darwin sys/un.h: SOL_LOCAL=0, LOCAL_PEERPID=2.
                            if unix and connection.getsockopt(0, 2) != browser.pid:
                                raise RuntimeError("Inspect the Firefox peer process tree for this build")
                            return
                    except (EOFError, OSError):
                        continue
            raise RuntimeError("No complete HTTP request from Firefox")
        finally:
            if browser.poll() is None:
                browser.terminate()
                try:
                    browser.wait(4)
                except subprocess.TimeoutExpired:
                    browser.kill()
                    browser.wait()


if __name__ == "__main__":
    apps = [Path("/Applications/Firefox.app"), Path.home() / "Applications/Firefox.app"]
    app = next(path for path in apps if path.is_dir())
    requirement = '=anchor apple generic and certificate leaf[subject.OU] = "43AQ936H96" and identifier "org.mozilla.firefox"'
    subprocess.run(["/usr/bin/codesign", "--verify", "--strict", "-R", requirement, app], check=True)
    version = plistlib.loads((app / "Contents/Info.plist").read_bytes())["CFBundleShortVersionString"]
    for unix in (False, True):
        run(app / "Contents/MacOS/firefox", unix)
        print(f"Firefox {version}: " + ("Unix SOCKS5 GET + LOCAL_PEERPID OK" if unix else "TCP SOCKS5 GET OK"))
