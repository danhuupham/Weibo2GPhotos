#!/usr/bin/env python3
"""Read synthetic Studio IPC smoke reports; never print private report contents."""

import json
import sys


def diagnose():
    try:
        report = json.load(sys.stdin)
    except (OSError, ValueError):
        report = None
    if not isinstance(report, dict):
        result = "invalid JSON report"
    elif not isinstance(report.get("desktop_app"), dict):
        result = "no authenticated desktop state"
    elif report["desktop_app"].get("album_count") != 1:
        result = "authenticated state, unexpected synthetic album count"
    else:
        result = "authenticated state with expected synthetic album count"
    print("  IPC status: " + result, file=sys.stderr)


if __name__ == "__main__":
    match sys.argv[1:]:
        case ["diagnose"]:
            diagnose()
        case ["ready"]:
            app = json.load(sys.stdin).get("desktop_app")
            sys.exit(not (isinstance(app, dict) and app.get("album_count") == 1))
        case ["quit"]:
            reply = json.load(sys.stdin)
            sys.exit(not (reply.get("ok") is True and reply.get("exited") is True))
        case _:
            raise SystemExit("Expected diagnose, ready, or quit.")
