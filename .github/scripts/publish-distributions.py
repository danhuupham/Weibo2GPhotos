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
LEGACY = "weibo2gphotos-windows-legacy-x86_64"
PACKAGES = {
    MODERN: ".zip",
    LEGACY: ".zip",
    "weibo2gphotos-studio-linux-x86_64": ".tar.gz",
    "weibo2gphotos-linux-x86_64": ".tar.gz",
}
# Carrier upload outputs come directly from the packaging jobs. GitHub's
# immutable artifact IDs, not mutable run/name queries, identify the bytes.
CARRIER_OUTPUTS = {
    MODERN: ("release", "modern"),
    LEGACY: ("release", "legacy"),
    "weibo2gphotos-studio-linux-x86_64": ("linux-release", "studio"),
    "weibo2gphotos-linux-x86_64": ("linux-cli", "cli"),
}
MAIN_SOURCES = {
    "manual": ("snapshot.yml", "workflow_dispatch", "Accept main distribution snapshot"),
    "automatic": ("main-snapshot.yml", "push", "snapshot / Accept main distribution snapshot"),
}
ARTIFACT_LIMIT = 2 * 1024**3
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
        if package == LEGACY:
            # Its public ZIP has only two EXEs. Check equivalent build identity
            # in its authenticated ZIP comment, and bind its host below.
            legacy_archive = archive
            legacy_identity = expected + f"changelog-sha256={hashlib.sha256(changelog).hexdigest()}\n".encode("ascii")
        else:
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
    verify_legacy_zip(legacy_archive, legacy_identity, files[directory / "weibo2gphotos.exe"])
    return files


def exe_member(bundle, name):
    matches = [m for m in bundle.infolist() if m.filename == name]
    if (len(matches) != 1 or matches[0].orig_filename != name or matches[0].is_dir()
            or stat.S_IFMT(matches[0].external_attr >> 16) not in {0, stat.S_IFREG}
            or not 0 < matches[0].file_size <= 512 * 1024 * 1024):
        raise ValueError(f"Invalid or missing exact {name} in {bundle.filename}")
    return matches[0]


def verify_legacy_zip(archive, identity, modern_digest):
    host, launcher = (f"{LEGACY}/{name}" for name in ("weibo2gphotos.exe", "weibo2gphotos-studio.exe"))
    with zipfile.ZipFile(archive) as bundle:
        if bundle.comment != identity:
            raise ValueError("Wrong legacy build identity or tagged changelog")
        if sorted(bundle.namelist()) != sorted([host, launcher]):
            raise ValueError("Expected exactly the shared host and launcher in the compatibility ZIP")
        for name in (host, launcher):
            # Read both regular members through EOF to enforce CRC; never
            # materialize archive-controlled names or execute package code.
            with bundle.open(exe_member(bundle, name)) as stream:
                digest = hashlib.file_digest(stream, "sha256").hexdigest()
            if name == host and digest != modern_digest:
                raise ValueError("Legacy host differs from verified modern executable")


def portable_windows_host(archive, directory):
    """Release the exact modern host from the verified, Windows-smoked CI archive."""
    host = directory / "weibo2gphotos.exe"
    with zipfile.ZipFile(archive) as bundle:
        member = exe_member(bundle, f"{MODERN}/{host.name}")
        # Never use archive-controlled names as filesystem paths. Reading the
        # bounded member through EOF also checks its ZIP CRC.
        with bundle.open(member) as source, host.open("wb") as target:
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


def api(route, *args):
    repo = os.environ["GITHUB_REPOSITORY"]
    return json.loads(gh("api", "--method", "GET", f"repos/{repo}/{route}", *args))


def positive_int(value):
    return type(value) is int and value > 0


def valid_digest(value):
    return isinstance(value, str) and re.fullmatch(r"sha256:[0-9a-f]{64}", value) is not None


def validate_evidence(evidence, commit):
    if (set(evidence) != {"kind", "run", "attempt", "commit", "artifacts"}
            or evidence["kind"] not in {*MAIN_SOURCES, "tag"}
            or not positive_int(evidence["run"]) or not positive_int(evidence["attempt"])
            or evidence["commit"] != commit or not re.fullmatch(r"[0-9a-f]{40}", commit)
            or set(evidence["artifacts"]) != set(PACKAGES)):
        raise ValueError("Invalid pinned snapshot evidence")
    ids = []
    for pin in evidence["artifacts"].values():
        if set(pin) != {"id", "digest"} or not positive_int(pin["id"]) or not valid_digest(pin["digest"]):
            raise ValueError("Invalid pinned artifact identity")
        ids.append(pin["id"])
    if len(set(ids)) != len(ids):
        raise ValueError("Duplicate pinned artifact identity")
    return evidence


def trusted_run(run, workflow, event, branch, commit, *, run_id=None):
    return (run["path"] == f".github/workflows/{workflow}" and run["event"] == event
            and run["head_repository"]["full_name"] == os.environ["GITHUB_REPOSITORY"]
            and run["head_branch"] == branch and run["head_sha"] == commit
            and positive_int(run["id"]) and (run_id is None or run["id"] == run_id)
            and positive_int(run["run_attempt"]))


def latest_main_run(commit, workflow, event):
    """Look up only a trusted workflow on the exact first-party main commit."""
    if not re.fullmatch(r"[0-9a-f]{40}", commit):
        raise ValueError("Invalid snapshot commit")
    runs = api(f"actions/workflows/{workflow}/runs", "-f", "branch=main", "-f", f"event={event}",
               "-f", f"head_sha={commit}", "-F", "per_page=1")["workflow_runs"]
    if not isinstance(runs, list) or len(runs) > 1:
        raise ValueError("Invalid snapshot response")
    if not runs:
        return None
    [run] = runs
    if not trusted_run(run, workflow, event, "main", commit):
        raise ValueError("Refusing snapshot with unverified provenance")
    return run


def successful(run):
    return run is not None and run["status"] == "completed" and run["conclusion"] == "success"


def timestamp(value):
    parsed = datetime.fromisoformat(value)
    if parsed.tzinfo is None:
        raise ValueError("Expected an explicit timezone")
    return parsed


def accepted_job(run, name, attempt):
    jobs = api(f"actions/runs/{run['id']}/attempts/{attempt}/jobs", "-F", "per_page=100")["jobs"]
    matches = [job for job in jobs if job["name"] == name]
    if len(matches) != 1:
        return None
    [job] = matches
    if (not successful(job) or job["run_id"] != run["id"] or not positive_int(job["run_attempt"])
            or job["run_attempt"] != attempt
            or job["head_sha"] != run["head_sha"] or not positive_int(job["id"])):
        return None
    timestamp(job["completed_at"])
    return job


def main_covered(commit):
    """A docs-only push may inherit completed validation, never cancel it away."""
    run = latest_main_run(commit, "main-snapshot.yml", "push")
    return successful(run) and accepted_job(run, "Accept main validation", run["run_attempt"]) is not None


def artifact_pin(item, run, name, accepted_at):
    try:
        source = item["workflow_run"]
        if (item["name"] != name or not positive_int(item["id"]) or not valid_digest(item["digest"])
                or item["expired"] is not False or not positive_int(item["size_in_bytes"])
                or item["size_in_bytes"] > ARTIFACT_LIMIT
                or timestamp(item["expires_at"]) <= datetime.now(timezone.utc)
                # The carrier must have been uploaded BEFORE the accepting job
                # finished. Later uploads cannot belong to that accepted attempt.
                or timestamp(item["created_at"]) >= timestamp(accepted_at)
                or source["id"] != run["id"] or source["head_sha"] != run["head_sha"]
                or source["head_branch"] != run["head_branch"]):
            return None
        return {"id": item["id"], "digest": item["digest"]}
    except (KeyError, TypeError, ValueError):
        return None


def pin_artifacts(run, accepted_at):
    artifacts = api(f"actions/runs/{run['id']}/artifacts", "-F", "per_page=100")["artifacts"]
    pins = {}
    for name in PACKAGES:
        matches = [item for item in artifacts if item["name"] == name]
        if len(matches) != 1:
            return None
        pinned = artifact_pin(matches[0], run, name, accepted_at)
        if pinned is None:
            return None
        pins[name] = pinned
    return pins if len({pin["id"] for pin in pins.values()}) == len(pins) else None


def find_snapshot(commit):
    """Pin one accepted first attempt, or return no evidence so the tag builds."""
    for kind, (workflow, event, acceptance) in MAIN_SOURCES.items():
        run = latest_main_run(commit, workflow, event)
        if not successful(run) or run["run_attempt"] != 1:
            continue
        if kind == "automatic" and accepted_job(run, "Accept main validation", 1) is None:
            continue
        # A green docs-only wrapper does not produce a distribution snapshot.
        job = accepted_job(run, acceptance, 1)
        if job is None:
            continue
        pins = pin_artifacts(run, job["completed_at"])
        if pins is None:
            continue
        # Listing by run ID alone is not attempt-specific. A rerun can start
        # after the acceptance query and replace names with new artifact IDs.
        current = api(f"actions/runs/{run['id']}")
        if (not trusted_run(current, workflow, event, "main", commit, run_id=run["id"])
                or current["run_attempt"] != 1 or not successful(current)):
            continue
        return validate_evidence({"kind": kind, "run": run["id"], "attempt": 1,
                                  "commit": commit, "artifacts": pins}, commit)
    return None


def pin_candidate(commit, needs, run, attempt, kind):
    """Bind the accepted candidate to the output identities of its upload jobs."""
    pins = {}
    for name, (job, prefix) in CARRIER_OUTPUTS.items():
        if needs[job]["result"] != "success":
            raise ValueError("Cannot pin an unsuccessful package job")
        outputs = needs[job]["outputs"]
        artifact_id = outputs[f"{prefix}_id"]
        digest = outputs[f"{prefix}_digest"]
        if not isinstance(artifact_id, str) or not re.fullmatch(r"[1-9][0-9]*", artifact_id):
            raise ValueError("Missing upload artifact ID")
        if not isinstance(digest, str):
            raise ValueError("Missing upload artifact digest")
        pins[name] = {"id": int(artifact_id), "digest": digest if digest.startswith("sha256:") else f"sha256:{digest}"}
    return validate_evidence({"kind": kind, "run": run, "attempt": attempt, "commit": commit, "artifacts": pins}, commit)


def revalidate_evidence(evidence, tag, commit):
    validate_evidence(evidence, commit)
    kind, attempt = evidence["kind"], evidence["attempt"]
    run = api(f"actions/runs/{evidence['run']}")
    if kind in MAIN_SOURCES:
        workflow, event, acceptance = MAIN_SOURCES[kind]
        if (attempt != 1 or run["run_attempt"] != attempt or not successful(run)
                or not trusted_run(run, workflow, event, "main", commit, run_id=evidence["run"])):
            raise ValueError("Accepted main snapshot attempt changed")
        if kind == "automatic" and accepted_job(run, "Accept main validation", attempt) is None:
            raise ValueError("Automatic main wrapper no longer has acceptance evidence")
    else:
        # The publisher is part of this active tag run; the top-level run
        # cannot yet be successful. A rerun of only the publisher may retain
        # the original accepted candidate's immutable upload outputs.
        active_attempt = int(os.environ["GITHUB_RUN_ATTEMPT"])
        if (evidence["run"] != int(os.environ["GITHUB_RUN_ID"]) or attempt > active_attempt
                or run["run_attempt"] != active_attempt or run["status"] != "in_progress"
                or not trusted_run(run, "release.yml", "push", tag, commit, run_id=evidence["run"])):
            raise ValueError("Accepted tag candidate is not part of this active run")
        acceptance = "candidate / Accept main distribution snapshot"
    job = accepted_job(run, acceptance, attempt)
    if job is None:
        raise ValueError("Missing exact candidate acceptance job")
    for name, pin in evidence["artifacts"].items():
        item = api(f"actions/artifacts/{pin['id']}")
        if artifact_pin(item, run, name, job["completed_at"]) != pin:
            raise ValueError(f"Pinned artifact changed or expired: {name}")
    return (run["run_attempt"], job["id"], job["completed_at"])


def download_artifact(artifact_id, path):
    # The REST download endpoint redirects to the signed ZIP for this exact
    # immutable ID. gh follows redirects; keep response bytes binary.
    repo = os.environ["GITHUB_REPOSITORY"]
    with path.open("xb") as target:
        subprocess.run(["gh", "api", "--method", "GET", f"repos/{repo}/actions/artifacts/{artifact_id}/zip"],
                       stdout=target, check=True)


def extract_carrier(path, folder, package, digest):
    if not 0 < path.stat().st_size <= ARTIFACT_LIMIT or f"sha256:{sha256(path)}" != digest:
        raise ValueError(f"Incorrect pinned artifact digest: {package}")
    archive = package + PACKAGES[package]
    expected = {archive: ARTIFACT_LIMIT, archive + ".sha256": 256}
    with zipfile.ZipFile(path) as carrier:
        members = carrier.infolist()
        if len(members) != len(expected) or {info.filename for info in members} != set(expected):
            raise ValueError(f"Unexpected members in artifact: {package}")
        for info in members:
            mode = stat.S_IFMT(info.external_attr >> 16)
            if (info.is_dir() or mode not in {0, stat.S_IFREG}
                    or not 0 < info.file_size <= expected[info.filename]):
                raise ValueError(f"Invalid artifact member: {package}")
        folder.mkdir()
        for info in members:
            # No extractall or archive-controlled paths: only the two exact
            # flat names admitted above are written, and CRC is checked at EOF.
            with carrier.open(info) as incoming, (folder / info.filename).open("xb") as target:
                shutil.copyfileobj(incoming, target)


def materialize(directory, evidence, tag, commit):
    accepted = revalidate_evidence(evidence, tag, commit)
    for package, pin in evidence["artifacts"].items():
        with tempfile.TemporaryDirectory(dir=directory) as download:
            carrier = Path(download) / "carrier.zip"
            download_artifact(pin["id"], carrier)
            extract_carrier(carrier, directory / package, package, pin["digest"])
    if revalidate_evidence(evidence, tag, commit) != accepted:
        raise ValueError("Accepted snapshot changed while downloading")


def publish(directory, tag, commit, evidence, *, source=ROOT):
    changelog, notes = release_metadata(source, tag)
    repo = os.environ["GITHUB_REPOSITORY"]
    materialize(directory, evidence, tag, commit)
    run = evidence["run"]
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
        evidence = find_snapshot(sys.argv[2])
        if evidence is not None:
            print(json.dumps(evidence, separators=(",", ":")))
    elif len(sys.argv) == 3 and sys.argv[1] == "--pin-candidate":
        event, ref = os.environ["GITHUB_EVENT_NAME"], os.environ["GITHUB_REF"]
        if event == "workflow_dispatch" and ref == "refs/heads/main":
            kind = "manual"
        elif event == "push" and ref == "refs/heads/main":
            kind = "automatic"
        elif event == "push" and ref.startswith("refs/tags/v"):
            kind = "tag"
        else:
            raise ValueError("Unexpected candidate source")
        evidence = pin_candidate(sys.argv[2], json.loads(os.environ["RESULTS"]),
                                 int(os.environ["GITHUB_RUN_ID"]), int(os.environ["GITHUB_RUN_ATTEMPT"]), kind)
        print(json.dumps(evidence, separators=(",", ":")))
    elif len(sys.argv) == 3 and sys.argv[1] == "--main-covered":
        print(str(main_covered(sys.argv[2])).lower())
    elif not sys.argv[1:]:
        with tempfile.TemporaryDirectory() as temporary:
            publish(Path(temporary), os.environ["GITHUB_REF_NAME"], os.environ["SOURCE_COMMIT"], json.loads(os.environ["SOURCE_EVIDENCE"]))
    else:
        raise SystemExit("Usage: publish-distributions.py [--validate-notes | --find-snapshot COMMIT | --main-covered COMMIT | --pin-candidate COMMIT]")
