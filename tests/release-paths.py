"""Install real release bundles in temporary homes and verify the copied database."""
import contextlib
import hashlib
import json
import os
from pathlib import Path
import plistlib
import re
import shutil
import sqlite3
import subprocess
import sys
import tempfile
import time

ROOT = Path(__file__).resolve().parents[1]
BUNDLE = "Profile Harbor.app"
IDENTIFIER = "dev.provencejake.profileharbor"


def install(home, archive, version):
    applications = home / "Applications"
    app = applications / BUNDLE
    applications.mkdir(exist_ok=True)
    if app.exists():
        shutil.rmtree(app)
    subprocess.run(["ditto", "-x", "-k", archive, applications], check=True)
    info = plistlib.loads((app / "Contents/Info.plist").read_bytes())
    assert (info["CFBundleShortVersionString"], info["CFBundleIdentifier"]) == (version, IDENTIFIER)
    subprocess.run(["codesign", "--verify", "--deep", "--strict", app], check=True)
    return app


def active_rows(db):
    with sqlite3.connect(db.as_uri() + "?mode=ro", uri=True) as conn:
        assert conn.execute("PRAGMA integrity_check").fetchone() == ("ok",)
        return conn.execute("SELECT id,data FROM profiles WHERE deleted IS NULL ORDER BY id").fetchall()


@contextlib.contextmanager
def running(home, app, db):
    env = {**os.environ, "HOME": str(home), "CFFIXED_USER_HOME": str(home)}
    child = subprocess.Popen([app / "Contents/MacOS/profile-harbor"], env=env,
                             stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    try:
        deadline = time.monotonic() + 15
        while child.poll() is None and time.monotonic() < deadline:
            paths = subprocess.run(["lsof", "-a", "-p", str(child.pid), "-Fn", db, db.parent / "manager.lock"],
                                   capture_output=True, text=True).stdout.splitlines()
            if all("n" + str(p.resolve()) in paths for p in (db, db.parent / "manager.lock")):
                yield
                return
            time.sleep(0.15)
        raise RuntimeError("Packaged manager did not open the isolated database and lock")
    finally:
        if child.poll() is None:
            child.terminate()
            try:
                child.wait(timeout=5)
            except subprocess.TimeoutExpired:
                child.kill()
                child.wait()


def archive_for(directory, version, digest):
    name = f"Profile-Harbor-{version}-mac-arm64.zip"
    candidates = [ROOT / "dist" / name]
    if os.environ.get("HARBOR_RELEASE_CACHE"):
        candidates.append(Path(os.environ["HARBOR_RELEASE_CACHE"]) / name)
    archive = next((p for p in candidates if p.is_file()), directory / name)
    if not archive.exists():
        url = f"https://github.com/ProvenceJake/profile-sandbox-browser/releases/download/v{version}/{name}"
        subprocess.run(["curl", "--proto", "=https", "-fLsS", "--retry", "2", url, "-o", archive], check=True)
    if hashlib.sha256(archive.read_bytes()).hexdigest() != digest:
        raise ValueError("Historical ZIP digest mismatch: " + version)
    return archive


def main():
    stage, replica = map(lambda s: Path(s).resolve(), sys.argv[1:3])
    mode = sys.argv[3]
    history = re.findall(r"^\| (\d+\.\d+\.\d+) \| `([0-9a-f]{64})` \|$", (ROOT / "CHANGELOG.md").read_text(), re.M)
    assert len(history) >= 2
    current = json.loads((ROOT / "src-tauri/tauri.conf.json").read_text())["version"]
    candidate = ROOT / "dist" / f"Profile-Harbor-{current}-mac-arm64.zip"
    for version, digest in (history[-1:] if mode == "downgrade" else history):
        with tempfile.TemporaryDirectory(dir=stage) as work:
            home = Path(work)
            data = home / "Library/Application Support" / IDENTIFIER
            shutil.copytree(replica, data)
            db = data / "harbor.sqlite3"
            # A copy must never consume pending delete operations against the live Keychain.
            with sqlite3.connect(db) as conn:
                conn.execute("DELETE FROM obsolete_keys")
            expected = active_rows(db)
            assert expected
            old = archive_for(stage, version, digest)
            sequence = [(current, candidate), (version, old)] if mode == "downgrade" else [(version, old), (current, candidate)]
            for v, archive in sequence:
                app = install(home, archive, v)
                with running(home, app, db):
                    assert active_rows(db) == expected
                    if mode == "downgrade" and v == version:
                        subprocess.run(["node", str(ROOT / "tests/downgrade.mjs"), str(stage), str(data)], check=True)
            print(f"{sequence[0][0]} → {sequence[1][0]}: isolated bundle and database verified ({len(expected)} profiles)", flush=True)


if __name__ == "__main__":
    main()
