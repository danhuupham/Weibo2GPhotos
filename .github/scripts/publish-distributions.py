"""Promote verified packages from one trusted main run; never execute a build or extract an archive tree."""

from datetime import datetime, timezone
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import stat
import subprocess
import sys
import tarfile
import tempfile
import tomllib
import zipfile

MODERN = "weibo2gphotos-windows-x86_64"
PACKAGES = {
    MODERN: ".zip",
    "weibo2gphotos-windows-legacy-x86_64": ".zip",
    "weibo2gphotos-studio-linux-x86_64": ".tar.gz",
    "weibo2gphotos-linux-x86_64": ".tar.gz",
}
STABLE = re.compile(r"v(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)")
SECTION = re.compile(r"^## \[(Unreleased|(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*))\](?: - [0-9]{4}-[0-9]{2}-[0-9]{2})?$")
CHANGELOG_LIMIT = 1024 * 1024
ROOT = Path(__file__).resolve().parents[2]


def version_notes(changelog, version):
    sections = {}
    current = None
    for line in changelog.decode("utf-8").splitlines():
        if line.startswith("## "):
            heading = SECTION.fullmatch(line)
            if heading is None or heading[1] in sections:
                raise ValueError("Invalid or duplicate changelog version heading")
            current = heading[1]
            sections[current] = []
        elif current is not None:
            sections[current].append(line)
    notes = "\n".join(sections.get(version, [])).strip()
    if not re.search(r"^- \S", notes, re.MULTILINE):
        raise ValueError(f"Missing or empty changelog entry for {version}")
    return notes


def release_metadata(root, tag):
    if not STABLE.fullmatch(tag):
        raise ValueError("Invalid stable release tag")
    version = tag[1:]
    with (root / "Cargo.toml").open("rb") as manifest:
        if tomllib.load(manifest)["workspace"]["package"]["version"] != version:
            raise ValueError("Tag does not match workspace version")
    with (root / "Cargo.lock").open("rb") as lock:
        packages = tomllib.load(lock)["package"]
    for name in ("weibo2gphotos", "w2g-desktop"):
        if [p["version"] for p in packages if p["name"] == name and "source" not in p] != [version]:
            raise ValueError(f"Tag does not match {name} lockfile version")
    changelog = (root / "CHANGELOG.md").read_bytes()
    if len(changelog) >= CHANGELOG_LIMIT:
        raise ValueError("Changelog exceeds package verification limit")
    return changelog, version_notes(changelog, version)


def sha256(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def read_members(path, limits):
    found = {}

    def record(name, size, regular, read):
        if name in limits:
            if name in found or not regular or size >= limits[name]:
                raise ValueError(f"Invalid or duplicate {name} in {path.name}")
            found[name] = read(limits[name])

    if path.suffix == ".zip":
        with zipfile.ZipFile(path) as archive:
            for info in archive.infolist():
                if info.filename in limits:
                    regular = not info.is_dir() and not stat.S_ISLNK(info.external_attr >> 16)
                    record(info.filename, info.file_size, regular, lambda _: archive.read(info))
    else:
        with tarfile.open(path, "r|gz") as archive:
            for info in archive:
                if info.name in limits:
                    record(info.name, info.size, info.isfile(), lambda n: archive.extractfile(info).read(n))
    if found.keys() != limits.keys():
        raise ValueError(f"Missing build identity or changelog in {path.name}")
    return found


def verify(directory, tag, commit, changelog):
    if not STABLE.fullmatch(tag) or not re.fullmatch("[0-9a-f]{40}", commit):
        raise ValueError("Invalid release identity")
    files = {}
    for package, suffix in PACKAGES.items():
        folder = directory / package
        archive = folder / f"{package}{suffix}"
        checksum = folder / f"{archive.name}.sha256"
        if set(folder.iterdir()) != {archive, checksum}:
            raise ValueError(f"Expected only archive and checksum for {package}")
        digest = sha256(archive)
        if checksum.read_bytes() != f"{digest}  {archive.name}\n".encode():
            raise ValueError(f"Incorrect checksum for {package}")
        expected = f"version={tag[1:]}\ncommit={commit}\npackage={package}\n".encode()
        marker, notes = f"{package}/BUILD-INFO.txt", f"{package}/CHANGELOG.md"
        members = read_members(archive, {marker: 256, notes: CHANGELOG_LIMIT})
        if members[marker] != expected:
            raise ValueError(f"Wrong version, commit or platform in {archive.name}")
        if members[notes] != changelog:
            raise ValueError(f"Changelog does not match tagged source in {archive.name}")
        if package == MODERN:
            # The modern ZIP is only an authenticated CI-to-promotion carrier.
            files.update(portable_windows_host(archive, directory))
        else:
            files[archive] = digest
            files[checksum] = sha256(checksum)
    return files


def portable_windows_host(archive, directory):
    """Release the exact modern host from the verified, Windows-smoked CI archive."""
    host = directory / "weibo2gphotos.exe"
    with zipfile.ZipFile(archive) as bundle:
        matches = [m for m in bundle.infolist() if m.filename == f"{MODERN}/{host.name}"]
        if (len(matches) != 1 or matches[0].is_dir() or stat.S_ISLNK(matches[0].external_attr >> 16)
                or not 0 < matches[0].file_size <= 512 * 1024 * 1024):
            raise ValueError(f"Invalid or missing exact {host.name} in {archive.name}")
        # Never use archive-controlled names as filesystem paths. Reading the
        # bounded member through EOF also checks its ZIP CRC.
        with bundle.open(matches[0]) as source, host.open("wb") as target:
            shutil.copyfileobj(source, target)
    digest = sha256(host)
    checksum = host.with_suffix(".exe.sha256")
    checksum.write_bytes(f"{digest}  {host.name}\n".encode("ascii"))
    return {host: digest, checksum: sha256(checksum)}


def checked_assets(remote, expected):
    existing = set()
    for asset in remote:
        name = asset["name"]
        if (name not in expected or name in existing or asset["state"] != "uploaded"
                or asset.get("digest") != f"sha256:{expected[name]}"):
            raise ValueError(f"Unexpected or incomplete draft asset: {name}. Inspect the draft; refusing to replace assets.")
        existing.add(name)
    return existing


def gh(*args):
    return subprocess.check_output(["gh", *args], text=True).strip()


def latest_main_run(commit, workflow, event):
    """Look up only a trusted workflow on the exact first-party main commit."""
    if not re.fullmatch(r"[0-9a-f]{40}", commit):
        raise ValueError("Invalid snapshot commit")
    repo = os.environ["GITHUB_REPOSITORY"]
    response = json.loads(gh(
        "api", "--method", "GET", f"repos/{repo}/actions/workflows/{workflow}/runs",
        "-f", "branch=main", "-f", f"event={event}", "-f", f"head_sha={commit}", "-F", "per_page=1",
    ))
    runs = response["workflow_runs"]
    if not isinstance(runs, list) or len(runs) > 1:
        raise ValueError("Invalid snapshot response")
    if not runs:
        return None
    [run] = runs
    rid = run["id"]
    if (run["path"] != f".github/workflows/{workflow}" or run["event"] != event
            or run["head_repository"]["full_name"] != repo or run["head_branch"] != "main"
            or run["head_sha"] != commit or type(rid) is not int or rid <= 0):
        raise ValueError("Refusing snapshot with unverified provenance")
    return run


def successful(run):
    return run is not None and run["status"] == "completed" and run["conclusion"] == "success"


def accepted_job(run, name):
    repo = os.environ["GITHUB_REPOSITORY"]
    jobs = json.loads(gh("api", "--method", "GET", f"repos/{repo}/actions/runs/{run['id']}/jobs",
                         "-f", "filter=latest", "-F", "per_page=100"))["jobs"]
    matches = [job for job in jobs if job["name"] == name]
    return (len(matches) == 1 and successful(matches[0]) and matches[0]["run_id"] == run["id"]
            and matches[0]["head_sha"] == run["head_sha"])


def main_covered(commit):
    """A docs-only push may inherit completed validation, never cancel it away."""
    run = latest_main_run(commit, "main-snapshot.yml", "push")
    return successful(run) and accepted_job(run, "Accept main validation")


def artifacts_available(run):
    repo = os.environ["GITHUB_REPOSITORY"]
    artifacts = json.loads(gh("api", "--method", "GET", f"repos/{repo}/actions/runs/{run['id']}/artifacts",
                              "-F", "per_page=100"))["artifacts"]
    now = datetime.now(timezone.utc)
    for name in PACKAGES:
        matches = [item for item in artifacts if item["name"] == name]
        if len(matches) != 1:
            return False
        [item] = matches
        source = item["workflow_run"]
        if (item["expired"] is not False or item["size_in_bytes"] <= 0
                or datetime.fromisoformat(item["expires_at"]) <= now
                or source["id"] != run["id"] or source["head_sha"] != run["head_sha"]
                or source["head_branch"] != "main"):
            return False
    return True


def find_snapshot(commit):
    """Reuse a complete, accepted main snapshot, otherwise build on the tag."""
    for workflow, event, acceptance in (
        ("snapshot.yml", "workflow_dispatch", "Accept main distribution snapshot"),
        ("main-snapshot.yml", "push", "snapshot / Accept main distribution snapshot"),
    ):
        run = latest_main_run(commit, workflow, event)
        # Pending, failed, cancelled or expired preflights are not release
        # evidence. The tag workflow automatically runs its own full matrix.
        if not successful(run):
            continue
        if event == "push" and not accepted_job(run, "Accept main validation"):
            continue
        # A green docs-only wrapper does not produce a distribution snapshot.
        if accepted_job(run, acceptance) and artifacts_available(run):
            return str(run["id"])
    return ""


def publish(directory, tag, commit, run, *, source=ROOT):
    changelog, notes = release_metadata(source, tag)
    repo = os.environ["GITHUB_REPOSITORY"]
    for package in PACKAGES:
        gh("run", "download", run, "--repo", repo, "--name", package, "--dir", str(directory / package))
    files = verify(directory, tag, commit, changelog)
    expected = {path.name: digest for path, digest in files.items()}
    note = f"{notes}\n\n---\n\nPrebuilt distributions from main commit {commit}.\n\nCI: https://github.com/{repo}/actions/runs/{run}"
    route = f"repos/{repo}/releases"
    releases = [release for page in json.loads(gh("api", "--paginate", "--slurp", f"{route}?per_page=100")) for release in page]
    selected = next((r for r in releases if r["tag_name"] == tag), None)
    # A rerun may add missing assets to our own unpublished draft, never replace anything.
    if selected is None:
        gh("release", "create", tag, "--repo", repo, "--verify-tag", "--target", commit,
           "--draft", "--title", tag, "--notes", note)
        rid = json.loads(gh("release", "view", tag, "--repo", repo, "--json", "databaseId"))["databaseId"]
    else:
        if selected["body"] != note or selected["target_commitish"] != commit or selected["prerelease"]:
            raise ValueError("Existing release is not this CI promotion; refusing to modify it")
        rid = selected["id"]
    assets_route = f"{route}/{rid}/assets?per_page=100"
    existing = checked_assets(json.loads(gh("api", assets_route)), expected)
    missing = [str(path) for path in files if path.name not in existing]
    if selected and not selected["draft"]:
        if missing:
            raise ValueError("Published release is incomplete; refusing to alter it")
        return
    if missing:
        gh("release", "upload", tag, "--repo", repo, *missing)
    if checked_assets(json.loads(gh("api", assets_route)), expected) != expected.keys():
        raise ValueError("Remote asset set is incomplete; leaving release unpublished")

    # Re-check the tag immediately before exposing the draft (also supports annotated tags).
    if gh("api", f"repos/{repo}/commits/refs/tags/{tag}", "--jq", ".sha") != commit:
        raise ValueError("Tag moved after verification; leaving release unpublished")
    current = tuple(map(int, STABLE.fullmatch(tag).groups()))
    newer = any(not r["draft"] and not r["prerelease"] and (m := STABLE.fullmatch(r["tag_name"]))
                and tuple(map(int, m.groups())) > current for r in releases)
    gh("api", "--method", "PATCH", f"{route}/{rid}", "-F", "draft=false",
       "-f", f"make_latest={'false' if newer else 'true'}")


if __name__ == "__main__":
    if sys.argv[1:] == ["--validate-notes"]:
        release_metadata(ROOT, os.environ["GITHUB_REF_NAME"])
    elif len(sys.argv) == 3 and sys.argv[1] == "--find-snapshot":
        print(find_snapshot(sys.argv[2]))
    elif len(sys.argv) == 3 and sys.argv[1] == "--main-covered":
        print(str(main_covered(sys.argv[2])).lower())
    elif not sys.argv[1:]:
        with tempfile.TemporaryDirectory() as temporary:
            publish(Path(temporary), os.environ["GITHUB_REF_NAME"], os.environ["SOURCE_COMMIT"], os.environ["SOURCE_RUN"])
    else:
        raise SystemExit("Usage: publish-distributions.py [--validate-notes | --find-snapshot COMMIT | --main-covered COMMIT]")
