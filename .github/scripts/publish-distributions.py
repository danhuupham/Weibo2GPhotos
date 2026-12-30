"""Promote verified packages from one trusted main run; never execute or extract them."""

import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import tarfile
import tempfile
import zipfile

PACKAGES = {
    "weibo2gphotos-windows-x86_64": ".zip",
    "weibo2gphotos-windows-legacy-x86_64": ".zip",
    "weibo2gphotos-studio-linux-x86_64": ".tar.gz",
    "weibo2gphotos-linux-x86_64": ".tar.gz",
}
STABLE = re.compile(r"v(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)")


def sha256(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def build_info(path, member):
    if path.suffix == ".zip":
        with zipfile.ZipFile(path) as archive:
            matches = [info for info in archive.infolist() if info.filename == member]
            if len(matches) == 1 and matches[0].file_size < 256:
                return archive.read(matches[0])
    else:
        with tarfile.open(path, "r|gz") as archive:
            found = None
            for info in archive:
                if info.name == member:
                    if found is not None or not info.isfile() or info.size >= 256:
                        break
                    found = archive.extractfile(info).read(256)
            else:
                if found is not None:
                    return found
    raise ValueError(f"Missing or ambiguous provenance in {path.name}")


def verify(directory, tag, commit):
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
        if build_info(archive, f"{package}/BUILD-INFO.txt") != expected:
            raise ValueError(f"Wrong version, commit or platform in {archive.name}")
        files[archive] = digest
        files[checksum] = sha256(checksum)
    return files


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


def publish(directory, tag, commit, run):
    repo = os.environ["GITHUB_REPOSITORY"]
    for package in PACKAGES:
        gh("run", "download", run, "--repo", repo, "--name", package, "--dir", str(directory / package))
    files = verify(directory, tag, commit)
    expected = {path.name: digest for path, digest in files.items()}
    note = f"Prebuilt distributions from main commit {commit}.\n\nCI: https://github.com/{repo}/actions/runs/{run}"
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
    with tempfile.TemporaryDirectory() as temporary:
        publish(Path(temporary), os.environ["GITHUB_REF_NAME"], os.environ["SOURCE_COMMIT"], os.environ["SOURCE_RUN"])
