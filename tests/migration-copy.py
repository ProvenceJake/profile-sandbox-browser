"""Take a WAL-consistent, read-only snapshot. Copy only Harbor's generated prefs."""
from pathlib import Path
import shutil
import sqlite3
import sys
import uuid

source = Path(sys.argv[1]).resolve()
dest = Path(sys.argv[2])
dest.mkdir(mode=0o700)
with sqlite3.connect((source / "harbor.sqlite3").as_uri() + "?mode=ro", uri=True) as live:
    with sqlite3.connect(dest / "harbor.sqlite3") as snapshot:
        live.backup(snapshot)
        for (key,) in snapshot.execute("SELECT id FROM profiles WHERE deleted IS NULL"):
            if str(uuid.UUID(key)) != key:
                raise ValueError("Invalid profile identifier")
            src = source / "profiles" / key / "firefox/user.js"
            if src.is_file():
                folder = dest / "profiles" / key / "firefox"
                folder.mkdir(parents=True)
                shutil.copyfile(src, folder / "user.js")
