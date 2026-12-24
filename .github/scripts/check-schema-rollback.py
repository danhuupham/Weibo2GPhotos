#!/usr/bin/env python3
"""Verify the offline schema rollback fixture's CLI reports and SQLite state."""

from contextlib import closing
import json
from pathlib import Path
import sqlite3
import sys


def snapshot(root, db, schema, target):
    root = Path(root)
    check = json.loads((root / "check.json").read_text())
    albums = json.loads((root / "albums.json").read_text())
    stats = json.loads((root / "stats.json").read_text())
    with closing(sqlite3.connect(Path(db).as_uri() + "?mode=ro", uri=True)) as conn:
        assert conn.execute("PRAGMA user_version").fetchone() == (int(schema),)
    assert check["ok"] is True and check["integrity_ok"] is True and not check["issues"]
    assert albums["ok"] is True and albums["total"] == albums["count"] == 2
    assert {a["name"]: a["uids"] for a in albums["albums"]} == {
        "Synthetic rollback Alpha": ["10001", "10002"],
        "Synthetic rollback Beta": ["10003"],
    }
    assert stats["albums_count"] == 2 and stats["users_count"] == 3
    # Ignore the app-home-dependent db_path, but compare every album and stats field.
    Path(target).write_text(json.dumps({"albums": albums["albums"], "stats": stats}, sort_keys=True))


def check_seed(paths):
    for count, path in enumerate(paths, 1):
        result = json.loads(Path(path).read_text())
        assert result["ok"] is True and result["count"] == count
        assert result["remote_rename"]["attempted"] is False


def check_refusal():
    report = json.load(sys.stdin)
    assert report["ok"] is False
    assert "uses schema v21;" in report["error"] and "requires v20" in report["error"]


if __name__ == "__main__":
    match sys.argv[1:]:
        case ["snapshot", root, db, schema, target]:
            snapshot(root, db, schema, target)
        case ["seed", alpha, beta]:
            check_seed([alpha, beta])
        case ["refusal"]:
            check_refusal()
        case _:
            raise SystemExit("Expected snapshot, seed, or refusal.")
