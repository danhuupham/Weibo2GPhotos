"""Shared synthetic acceptance contract; input is delivered by a native desktop adapter."""

import json
import os
from collections import deque
from pathlib import Path
from queue import Empty, Queue
import subprocess
import sys
from threading import Thread

TITLE = "Weibo2GPhotos Studio · Synthetic first sync"
FIRST = "First synthetic profile"
SOURCE = "123456"
DESTINATION = "first-fixture-destination"
TEXT_FIELDS = {
    "Album name": FIRST, "Weibo UIDs (comma-separated, primary first)": SOURCE,
    "Google Photos album ID": DESTINATION,
}
BIND = (f"Check access to Google Photos album “{DESTINATION}” and save it as the primary "
        f"destination for “{FIRST}”? This will not upload photos.")
PREVIEW = (f"Preview “{FIRST}” · Weibo UID {SOURCE} · Saved primary destination (unverified) · "
           f"{DESTINATION}. Read the first wall page for each saved source. "
           "No library changes, uploads or Google Photos access checks.")
REVIEW_TITLES = {BIND: "Review destination…", PREVIEW: "Preview sync…"}
BOUND = "Primary destination saved. Preview before uploading."
PREVIEW_RECEIPT = (f"“{FIRST}” · Untracked: 1 · Tracked for this source: 0 · Tracked for another "
                   "source: 0 · Entries without a photo ID: 0. Counts are per source, before screening.")
SCOPE = f"Scope: {FIRST}"
RECEIPT = "Synced: 1 uploaded, 1 matched, 0 failed"
TEST = "desktop::gpui_ui::albums::keyboard_sync_test::native::keyboard_first_sync_on_owned_desktop"
STEPS = ("cancelled", "bound", "preview", "refused", "pending", "receipt")


def run_journey(ui, check, *, after_refusal=None):
    ui.show("Quick launcher")
    ui.shortcut("albums")
    ui.press_button("New")
    ui.fill("Album name")
    ui.fill("Weibo UIDs (comma-separated, primary first)")
    ui.press_button("Save profile")
    ui.fill("Google Photos album ID")
    ui.press_button("Review destination…")
    ui.default_cancel(BIND)
    ui.press_button("Cancel", BIND)
    ui.gone(BIND)
    check("cancelled")
    ui.press_button("Review destination…")
    ui.default_cancel(BIND)
    ui.press_button("Confirm", BIND)
    ui.show(BOUND)
    check("bound")
    ui.press_button("Preview sync…")
    ui.default_cancel(PREVIEW)
    ui.press_button("Confirm", PREVIEW)
    ui.show(PREVIEW_RECEIPT)
    check("preview")  # takes the same OS lock that the real worker needs
    ui.press_button("Sync Album")
    check("refused")  # requires actual dispatch, no traffic/writes, then unlocks
    if after_refusal is not None:
        after_refusal(ui)
    ui.press_button("Sync Album")
    ui.shortcut("activity")
    ui.show(SCOPE, "Activity")
    check("pending")  # releases the held strict provider, never refreshes the UI
    ui.show(RECEIPT, "Activity")
    ui.show(SCOPE, "Activity")
    check("receipt")


def run_fixture(executable, env, attach, *, after_refusal=None):
    """Spawn exactly one libtest. Require every acknowledgement AND one test passed."""
    markers = Queue(maxsize=len(STEPS) + 2)
    tail = deque(maxlen=48)
    with subprocess.Popen(
        [Path(executable).resolve(strict=True), "--ignored", "--exact", TEST, "--nocapture", "--test-threads=1"],
        stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
        creationflags=subprocess.CREATE_NO_WINDOW if os.name == "nt" else 0,
        encoding="utf-8", errors="replace", cwd=env["HOME"], env={**env, "W2G_NATIVE_FIRST_SYNC": "isolated-driver", "RUST_BACKTRACE": "1"},
    ) as app:
        def read_output():
            for line in app.stdout:
                line = line.rstrip()
                tail.append(line[-512:])
                if "W2G_FIRST_SYNC_OK:" in line:
                    markers.put_nowait(line.split("W2G_FIRST_SYNC_OK:", 1)[1])
            markers.put_nowait(None)

        reader = Thread(target=read_output, daemon=True)
        reader.start()

        def checkpoint(step):
            app.stdin.write(step + "\n")
            app.stdin.flush()
            try:
                marker = markers.get(timeout=15)
            except Empty:
                marker = None
            if marker != step:
                raise RuntimeError(f"missing or wrong fixture checkpoint: {step!r} ({marker!r})")

        try:
            run_journey(attach(app), checkpoint, after_refusal=after_refusal)
            app.stdin.close()
            code = app.wait(timeout=15)
            reader.join(timeout=3)
            if code or not any("test result: ok. 1 passed;" in line for line in tail):
                raise RuntimeError("native libtest did not pass exactly once")
        except BaseException:
            if app.poll() is None:
                app.kill()
            app.wait(timeout=10)
            reader.join(timeout=3)
            print("\n".join(tail), file=sys.stderr)
            raise
    print("Native keyboard first sync passed: cancelled binding; exact binding, preview, "
          "locked rejection; pending scoped worker and settled Activity receipt; peer unchanged.")


def binary():
    """Consume Cargo's exact artifact report, not a stale target-directory glob."""
    args = ["cargo", "test", "--locked", "-p", "weibo2gphotos", "--features", "gpui-ui-test",
            "--lib", "--no-run", "--message-format=json-render-diagnostics"]
    candidates = []
    with subprocess.Popen(args, stdout=subprocess.PIPE, encoding="utf-8", cwd=Path(__file__).resolve().parents[2]) as cargo:
        for line in cargo.stdout:
            msg = json.loads(line)
            if (msg.get("reason") == "compiler-artifact" and msg["target"]["name"] == "weibo2gphotos"
                    and "lib" in msg["target"]["kind"] and msg["profile"]["test"] and msg["executable"]):
                candidates.append(Path(msg["executable"]).resolve(strict=True))
        if cargo.wait() or len(candidates) != 1:
            raise RuntimeError("Cargo did not build exactly one Studio libtest executable")
    return os.fspath(candidates[0])


if __name__ == "__main__":
    if sys.argv[1:] != ["--binary"]:
        raise SystemExit("usage: first_sync_journey.py --binary")
    print(binary())
