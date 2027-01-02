"""Offline release-promotion contracts. No GitHub, credentials, or real executables."""

import hashlib
import importlib.util
import io
import json
import os
from pathlib import Path
import shutil
import stat
import tarfile
import tempfile
import tomllib
import unittest
from unittest.mock import patch
import zipfile
import warnings

spec = importlib.util.spec_from_file_location("promote", Path(__file__).with_name("publish-distributions.py"))
promote = importlib.util.module_from_spec(spec)
spec.loader.exec_module(promote)
TAG, COMMIT, RUN, REPO = "v1.2.3", "1a" * 20, "123", "example/distribution"
NOTES = "### Added\n\n- Exact release notes."
CHANGELOG = ("# Changelog\n\n## [Unreleased]\n\n- Future changes.\n\n"
             f"## [1.2.3] - 2026-01-01\n\n{NOTES}\n\n## [1.2.2]\n\n- Old changes.\n").encode()
MANIFEST = '[workspace.package]\nversion = "1.2.3"\n'
LOCK = '[[package]]\nname = "weibo2gphotos"\nversion = "1.2.3"\n[[package]]\nname = "w2g-desktop"\nversion = "1.2.3"\n'
NOTE = f"{NOTES}\n\n---\n\nPrebuilt distributions from main commit {COMMIT}.\n\nCI: https://github.com/{REPO}/actions/runs/{RUN}"


class PromotionTest(unittest.TestCase):
    def setUp(self):
        self.addCleanup(patch.stopall)
        patch.dict(os.environ, {"GITHUB_REPOSITORY": REPO}).start()
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.source = self.root / "source"
        self.source.mkdir()
        (self.source / "Cargo.toml").write_text(MANIFEST, encoding="utf-8")
        (self.source / "Cargo.lock").write_text(LOCK, encoding="utf-8")
        (self.source / "CHANGELOG.md").write_bytes(CHANGELOG)
        self.remote, self.releases, self.publications = [], [], []
        self.archive_changelog = CHANGELOG
        self.host_bytes = b"MZ offline fixture, not executable"
        self.tag_commit = COMMIT
        self.wrong_commit = None
        self.drop = False

    def download(self, package, folder):
        folder.mkdir(exist_ok=True)
        suffix = promote.PACKAGES[package]
        archive = folder / f"{package}{suffix}"
        marker = f"{package}/BUILD-INFO.txt"
        data = f"version={TAG[1:]}\ncommit={self.wrong_commit or COMMIT}\npackage={package}\n".encode()
        entries = [(marker, data)]
        if package == promote.MODERN and self.host_bytes is not None:
            entries.append((f"{package}/weibo2gphotos.exe", self.host_bytes))
        if self.archive_changelog is not None:
            entries.append((f"{package}/CHANGELOG.md", self.archive_changelog))
        if suffix == ".zip":
            with zipfile.ZipFile(archive, "w") as writer:
                if package == promote.LEGACY:
                    entries = [(f"{package}/weibo2gphotos-studio.exe", b"fixture launcher"),
                               (f"{package}/weibo2gphotos.exe", self.host_bytes or b"")]
                    writer.comment = data + f"changelog-sha256={hashlib.sha256(self.archive_changelog or b'').hexdigest()}\n".encode()
                for name, content in entries:
                    writer.writestr(name, content)
        else:
            with tarfile.open(archive, "w:gz") as writer:
                for name, content in entries:
                    header = tarfile.TarInfo(name)
                    header.size = len(content)
                    writer.addfile(header, io.BytesIO(content))
        (folder / f"{archive.name}.sha256").write_bytes(f"{promote.sha256(archive)}  {archive.name}\n".encode())
        return archive

    def gh(self, *args):
        if args[:3] == ("api", "--paginate", "--slurp"):
            return json.dumps([self.releases])
        elif args[:2] == ("release", "create"):
            self.assertIn("--draft", args)
            self.assertIn("--verify-tag", args)
            self.assertEqual(args[args.index("--notes") + 1], NOTE)
            self.releases.append({"id": 7, "tag_name": TAG, "body": args[args.index("--notes") + 1], "draft": True,
                                  "target_commitish": COMMIT, "prerelease": False})
        elif args[:2] == ("release", "view"):
            return '{"databaseId":7}'
        elif args[:2] == ("release", "upload"):
            for path in map(Path, args[5:]):
                self.remote.append({"name": path.name, "state": "uploaded", "digest": f"sha256:{promote.sha256(path)}"})
            if self.drop:
                self.remote.pop()
        elif args[0] == "api" and "/assets?" in args[1]:
            return json.dumps(self.remote)
        elif args[0] == "api" and "/commits/" in args[1]:
            return self.tag_commit
        elif args[:3] == ("api", "--method", "PATCH"):
            self.publications.append(args[-1])
        else:
            self.fail(f"Unexpected GitHub call: {args}")

    def promote(self):
        # The existing inner-package and draft tests isolate transport; the
        # pinned carrier transport has separate real ZIP and race tests below.
        def materialize(directory, *_):
            for package in promote.PACKAGES:
                self.download(package, directory / package)

        with patch.object(promote, "gh", self.gh), patch.object(promote, "materialize", materialize):
            promote.publish(self.root, TAG, COMMIT, {"run": int(RUN)}, source=self.source)

    def test_only_stable_first_attempt_main_snapshots_with_live_pins_are_reusable(self):
        manual = {"id": 17, "head_repository": {"full_name": REPO}, "path": ".github/workflows/snapshot.yml",
                  "head_sha": COMMIT, "head_branch": "main", "event": "workflow_dispatch", "run_attempt": 1,
                  "status": "completed", "conclusion": "success"}
        automatic = manual | {"id": 18, "path": ".github/workflows/main-snapshot.yml", "event": "push"}
        run_data = {"snapshot.yml": [manual], "main-snapshot.yml": [automatic]}
        current = {17: manual, 18: automatic}

        def job(run, name):
            return {"id": run["id"] * 10, "name": name, "status": "completed", "conclusion": "success",
                    "run_id": run["id"], "run_attempt": 1, "head_sha": COMMIT, "completed_at": "2026-01-02T00:00:00Z"}

        def artifacts(run):
            return [{"id": run["id"] * 10 + i, "digest": f"sha256:{i:064x}", "name": name, "expired": False,
                     "created_at": "2026-01-01T00:00:00Z", "expires_at": "2999-01-01T00:00:00Z", "size_in_bytes": 100,
                     "workflow_run": {"id": run["id"], "head_sha": COMMIT, "head_branch": "main"}}
                    for i, name in enumerate(promote.PACKAGES, 1)]

        manual_acceptance = job(manual, "Accept main distribution snapshot")
        automatic_acceptance = job(automatic, "snapshot / Accept main distribution snapshot")
        wrapper_acceptance = job(automatic, "Accept main validation") | {"id": 189}
        jobs = {17: [manual_acceptance], 18: [wrapper_acceptance, automatic_acceptance]}
        carriers = {17: artifacts(manual), 18: artifacts(automatic)}
        race = False

        def api(*args):
            self.assertEqual(args[:3], ("api", "--method", "GET"))
            route = args[3]
            if route.endswith("/runs"):
                workflow = route.split("/")[-2]
                event = "workflow_dispatch" if workflow == "snapshot.yml" else "push"
                self.assertEqual(args[4:], ("-f", "branch=main", "-f", f"event={event}", "-f", f"head_sha={COMMIT}", "-F", "per_page=1"))
                return json.dumps({"workflow_runs": run_data[workflow]})
            if route.endswith("/jobs"):
                self.assertEqual(route.split("/")[-3:], ["attempts", "1", "jobs"])
                self.assertEqual(args[4:], ("-F", "per_page=100"))
                rid = int(route.split("/")[-4])
                response = json.dumps({"jobs": jobs[rid]})
                if race and rid == 18:
                    # A later attempt can replace same-name carriers after
                    # the first attempt's job response, without changing SHA/run ID.
                    current[18] = automatic | {"run_attempt": 2, "status": "in_progress"}
                    carriers[18] = [item | {"id": item["id"] + 500} for item in artifacts(automatic)]
                return response
            if route.endswith("/artifacts"):
                self.assertEqual(args[4:], ("-F", "per_page=100"))
                return json.dumps({"artifacts": carriers[int(route.split("/")[-2])]})
            return json.dumps(current[int(route.split("/")[-1])])

        def expect_run(run):
            result = promote.find_snapshot(COMMIT)
            if run is None:
                self.assertIsNone(result)
            else:
                self.assertEqual(result["run"], run)
                self.assertEqual(result["attempt"], 1)
                self.assertEqual(result["commit"], COMMIT)
                self.assertEqual(result["artifacts"], {item["name"]: {"id": item["id"], "digest": item["digest"]} for item in carriers[run]})

        with patch.object(promote, "gh", side_effect=api):
            expect_run(17)
            self.assertTrue(promote.main_covered(COMMIT))
            for field, wrong in (("path", ".github/workflows/ci.yml"), ("head_repository", {"full_name": "fork/r"}),
                                 ("head_branch", "feature"), ("event", "pull_request"), ("head_sha", "b" * 40), ("id", False), ("run_attempt", False)):
                run_data["snapshot.yml"] = [manual | {field: wrong}]
                with self.subTest(field=field, wrong=wrong), self.assertRaises(ValueError):
                    promote.find_snapshot(COMMIT)
            for patch_run in ({"status": "in_progress"}, {"conclusion": "failure"}, {"conclusion": "cancelled"}):
                run_data["snapshot.yml"] = [manual | patch_run]
                expect_run(18)
                run_data["main-snapshot.yml"] = [automatic | patch_run]
                self.assertFalse(promote.main_covered(COMMIT))
                expect_run(None)
                run_data["main-snapshot.yml"] = [automatic]
            run_data["snapshot.yml"] = [manual | {"run_attempt": 2}]
            expect_run(18)
            run_data["main-snapshot.yml"] = [automatic | {"run_attempt": 2}]
            expect_run(None)
            run_data["snapshot.yml"] = []
            run_data["main-snapshot.yml"] = [automatic]
            # A successful docs-only wrapper proves coverage carry-forward but
            # cannot supply release packages for its distinct commit.
            jobs[18] = [wrapper_acceptance]
            self.assertTrue(promote.main_covered(COMMIT))
            expect_run(None)
            for invalid in ([], [wrapper_acceptance | {"conclusion": "failure"}],
                            [wrapper_acceptance | {"head_sha": "b" * 40}],
                            [wrapper_acceptance | {"run_attempt": 2}], [wrapper_acceptance, wrapper_acceptance]):
                jobs[18] = invalid + [automatic_acceptance]
                self.assertFalse(promote.main_covered(COMMIT))
                expect_run(None)
            for invalid in ({"conclusion": "skipped"}, {"conclusion": "failure"}, {"head_sha": "b" * 40},
                            {"run_id": 17}, {"run_attempt": 2}):
                jobs[18] = [wrapper_acceptance, automatic_acceptance | invalid]
                self.assertTrue(promote.main_covered(COMMIT))
                expect_run(None)
            jobs[18] = [wrapper_acceptance, automatic_acceptance]
            intact = artifacts(automatic)
            for invalid in ([*intact[1:]], [*intact, intact[0]],
                            *([intact[0] | wrong, *intact[1:]] for wrong in (
                                {"expired": True}, {"expires_at": "2000-01-01T00:00:00Z"}, {"size_in_bytes": 0},
                                {"created_at": "2026-01-03T00:00:00Z"}, {"digest": "sha256:bad"}, {"id": intact[1]["id"]}, {"size_in_bytes": True},
                                {"workflow_run": intact[0]["workflow_run"] | {"head_sha": "b" * 40}},
                                {"workflow_run": intact[0]["workflow_run"] | {"id": 17}},
                                {"workflow_run": intact[0]["workflow_run"] | {"head_branch": "feature"}},
                            ))):
                carriers[18] = invalid
                expect_run(None)
                self.assertTrue(promote.main_covered(COMMIT))
            carriers[18] = intact
            expect_run(18)
            race = True
            expect_run(None)  # exact regression: same run/SHA, substituted IDs after job response
            race = False
            current[18] = automatic
            carriers[18] = intact
            expect_run(18)
            run_data["snapshot.yml"] = [manual]
            carriers[17] = []
            expect_run(18)
            run_data["main-snapshot.yml"] = []
            jobs[17] = []
            self.assertFalse(promote.main_covered(COMMIT))
            expect_run(None)

    def test_fresh_candidate_pins_all_actual_upload_outputs(self):
        needs = {}
        for i, (job, prefix) in enumerate(promote.CARRIER_OUTPUTS.values(), 1):
            entry = needs.setdefault(job, {"result": "success", "outputs": {}})
            entry["outputs"].update({f"{prefix}_id": str(i), f"{prefix}_digest": f"{i:064x}"})
        evidence = promote.pin_candidate(COMMIT, needs, int(RUN), 2, "tag")
        self.assertEqual(evidence["run"], int(RUN))
        self.assertEqual(evidence["attempt"], 2)
        self.assertEqual(evidence["artifacts"][promote.MODERN], {"id": 1, "digest": f"sha256:{1:064x}"})
        for wrong in ("", "0", "bad"):
            needs["release"]["outputs"]["modern_id"] = wrong
            with self.assertRaises(ValueError):
                promote.pin_candidate(COMMIT, needs, int(RUN), 2, "tag")
        needs["release"]["outputs"]["modern_id"] = "2"
        with self.assertRaisesRegex(ValueError, "Duplicate"):
            promote.pin_candidate(COMMIT, needs, int(RUN), 2, "tag")
        needs["release"]["outputs"]["modern_id"] = "1"
        needs["release"]["outputs"]["modern_digest"] = "bad"
        with self.assertRaises(ValueError):
            promote.pin_candidate(COMMIT, needs, int(RUN), 2, "tag")
        needs["release"]["outputs"]["modern_digest"] = f"{1:064x}"
        needs["release"]["result"] = "failure"
        with self.assertRaises(ValueError):
            promote.pin_candidate(COMMIT, needs, int(RUN), 2, "tag")

    def carrier_fixture(self, *, kind="manual"):
        carriers = self.root / "carriers"
        carriers.mkdir()
        branch = TAG if kind == "tag" else "main"
        run = {"id": int(RUN), "head_repository": {"full_name": REPO},
               "path": ".github/workflows/release.yml" if kind == "tag" else ".github/workflows/snapshot.yml",
               "head_sha": COMMIT, "head_branch": branch, "event": "push" if kind == "tag" else "workflow_dispatch",
               "run_attempt": 1, "status": "in_progress" if kind == "tag" else "completed",
               "conclusion": None if kind == "tag" else "success"}
        evidence = {"kind": kind, "run": int(RUN), "attempt": 1, "commit": COMMIT, "artifacts": {}}
        job = {"id": 456, "name": "candidate / Accept main distribution snapshot" if kind == "tag" else "Accept main distribution snapshot",
               "status": "completed", "conclusion": "success", "run_id": int(RUN), "run_attempt": 1,
               "head_sha": COMMIT, "completed_at": "2026-01-02T00:00:00Z"}
        records, paths = {}, {}
        for i, package in enumerate(promote.PACKAGES, 1):
            folder = carriers / package
            self.download(package, folder)
            outer = carriers / f"{i}.zip"
            with zipfile.ZipFile(outer, "w") as writer:
                for member in folder.iterdir():
                    writer.write(member, member.name)
            digest = f"sha256:{promote.sha256(outer)}"
            pin = {"id": i, "digest": digest}
            evidence["artifacts"][package] = pin
            records[i] = pin | {"name": package, "expired": False, "created_at": "2026-01-01T00:00:00Z",
                               "expires_at": "2999-01-01T00:00:00Z", "size_in_bytes": outer.stat().st_size,
                               "workflow_run": {"id": int(RUN), "head_sha": COMMIT, "head_branch": branch}}
            paths[i] = outer

        return run, evidence, job, records, paths

    def test_real_pinned_carrier_download_and_promotion(self):
        run, evidence, job, records, paths = self.carrier_fixture()
        downloaded = []
        reads = []

        def api(route, *_):
            reads.append(route)
            if route == f"actions/runs/{RUN}":
                return run
            if route == f"actions/runs/{RUN}/attempts/1/jobs":
                return {"jobs": [job]}
            return records[int(route.split("/")[-1])]

        def download(artifact_id, target):
            downloaded.append(artifact_id)
            shutil.copyfile(paths[artifact_id], target)

        with patch.object(promote, "api", api), patch.object(promote, "download_artifact", download), patch.object(promote, "gh", self.gh):
            promote.publish(self.root, TAG, COMMIT, evidence, source=self.source)
        self.assertEqual(downloaded, [pin["id"] for pin in evidence["artifacts"].values()])
        self.assertEqual(reads.count(f"actions/runs/{RUN}"), 2)
        self.assertEqual(reads.count(f"actions/runs/{RUN}/attempts/1/jobs"), 2)
        for artifact_id in downloaded:
            self.assertEqual(reads.count(f"actions/artifacts/{artifact_id}"), 2)
        self.assertEqual(len(self.remote), 8)
        self.assertEqual(self.publications, ["make_latest=true"])

    def test_publish_refuses_rerun_or_digest_substitution_before_draft(self):
        run, evidence, job, records, paths = self.carrier_fixture()
        for kind in ("rerun-before", "rerun-during", "metadata-during", "wrong-bytes", "wrong-acceptance"):
            with self.subTest(kind=kind), tempfile.TemporaryDirectory() as tmp:
                state = dict(run)
                current = {i: dict(record) for i, record in records.items()}
                accepted = dict(job)
                calls = []
                if kind == "rerun-before":
                    state.update(run_attempt=2, status="in_progress")
                if kind == "wrong-acceptance":
                    accepted["run_attempt"] = 2

                def api(route, *_):
                    if route == f"actions/runs/{RUN}":
                        return state
                    if route == f"actions/runs/{RUN}/attempts/1/jobs":
                        return {"jobs": [accepted]}
                    return current[int(route.split("/")[-1])]

                def download(artifact_id, target):
                    calls.append(artifact_id)
                    shutil.copyfile(paths[artifact_id], target)
                    if kind == "rerun-during":
                        state.update(run_attempt=2, status="in_progress")
                    elif kind == "metadata-during":
                        current[artifact_id]["digest"] = "sha256:" + "0" * 64
                    elif kind == "wrong-bytes":
                        with target.open("ab") as stream:
                            stream.write(b"substituted")

                with patch.object(promote, "api", api), patch.object(promote, "download_artifact", download), patch.object(promote, "gh", side_effect=AssertionError("publication started")):
                    with self.assertRaises(ValueError):
                        promote.publish(Path(tmp), TAG, COMMIT, evidence, source=self.source)
                self.assertEqual(self.releases, [])
                self.assertEqual(self.publications, [])
                if kind in {"rerun-before", "wrong-acceptance"}:
                    self.assertFalse(calls)
                else:
                    self.assertTrue(calls)

    def test_active_tag_candidate_uses_accepted_attempt_pins_not_run_names(self):
        run, evidence, job, records, _ = self.carrier_fixture(kind="tag")

        def api(route, *_):
            if route == f"actions/runs/{RUN}":
                return run
            if route == f"actions/runs/{RUN}/attempts/1/jobs":
                return {"jobs": [job]}
            return records[int(route.split("/")[-1])]

        with patch.object(promote, "api", api), patch.dict(os.environ, {"GITHUB_RUN_ID": RUN, "GITHUB_RUN_ATTEMPT": "1"}):
            self.assertEqual(promote.revalidate_evidence(evidence, TAG, COMMIT)[0], 1)
            # A failed publisher can be rerun while retaining the previous
            # successful candidate outputs; IDs remain bound to attempt 1.
            run["run_attempt"] = 2
            with self.assertRaises(ValueError):
                promote.revalidate_evidence(evidence, TAG, COMMIT)
            with patch.dict(os.environ, {"GITHUB_RUN_ATTEMPT": "2"}):
                self.assertEqual(promote.revalidate_evidence(evidence, TAG, COMMIT)[0], 2)
                job["run_attempt"] = 2
                with self.assertRaises(ValueError):
                    promote.revalidate_evidence(evidence, TAG, COMMIT)

    def test_download_artifact_requests_exact_binary_id(self):
        target = self.root / "download.zip"
        payload = b"PK\x03\x04\xff\x00"

        def command(args, *, stdout, check):
            self.assertEqual(args, ["gh", "api", "--method", "GET", f"repos/{REPO}/actions/artifacts/42/zip"])
            self.assertTrue(check)
            stdout.write(payload)

        with patch.object(promote.subprocess, "run", command):
            promote.download_artifact(42, target)
        self.assertEqual(target.read_bytes(), payload)

    def test_carrier_rejects_unsafe_members_even_with_matching_digest(self):
        package = promote.MODERN
        archive = package + promote.PACKAGES[package]
        for kind in ("extra", "traversal", "symlink", "duplicate", "empty"):
            with self.subTest(kind=kind), tempfile.TemporaryDirectory() as tmp:
                source = Path(tmp) / "source.zip"
                folder = Path(tmp) / "extracted"
                with zipfile.ZipFile(source, "w") as writer, warnings.catch_warnings():
                    warnings.simplefilter("ignore", UserWarning)
                    if kind == "symlink":
                        link = zipfile.ZipInfo(archive)
                        link.external_attr = (stat.S_IFLNK | 0o777) << 16
                        writer.writestr(link, "../outside")
                    else:
                        writer.writestr(archive, b"" if kind == "empty" else b"fixture")
                    writer.writestr(archive + ".sha256", b"checksum")
                    if kind == "extra":
                        writer.writestr("unexpected", b"data")
                    elif kind == "traversal":
                        writer.writestr("../outside", b"data")
                    elif kind == "duplicate":
                        writer.writestr(archive, b"other")
                with self.assertRaises(ValueError):
                    promote.extract_carrier(source, folder, package, f"sha256:{promote.sha256(source)}")
                self.assertFalse(folder.exists())
                self.assertFalse((Path(tmp) / "outside").exists())

    def test_stable_tag_publishes_all_eight_verified_assets(self):
        self.promote()
        self.assertEqual(len(self.remote), 8)
        self.assertEqual(self.publications, ["make_latest=true"])

    def test_standalone_exe_is_the_exact_smoked_archive_member_with_its_own_digest(self):
        self.promote()
        exe = self.root / "weibo2gphotos.exe"
        self.assertEqual(exe.read_bytes(), self.host_bytes)
        checksum = promote.sha256(exe)
        self.assertEqual(exe.with_suffix(".exe.sha256").read_text(), f"{checksum}  weibo2gphotos.exe\n")
        remote = {a["name"]: a["digest"] for a in self.remote}
        self.assertNotIn("weibo2gphotos-windows-x86_64.zip", remote)
        self.assertNotIn("weibo2gphotos-windows-x86_64.zip.sha256", remote)
        self.assertEqual(remote[exe.name], f"sha256:{checksum}")
        self.assertEqual(remote["weibo2gphotos.exe.sha256"], "sha256:" + promote.sha256(exe.with_suffix(".exe.sha256")))

    def test_legacy_exact_two_file_archive_promoted_unchanged_with_shared_host(self):
        self.promote()
        legacy = self.root / promote.LEGACY / f"{promote.LEGACY}.zip"
        remote = {a["name"]: a["digest"] for a in self.remote}
        self.assertEqual(remote[legacy.name], f"sha256:{promote.sha256(legacy)}")
        with zipfile.ZipFile(legacy) as bundle:
            self.assertEqual(sorted(bundle.namelist()), sorted([f"{promote.LEGACY}/weibo2gphotos.exe",
                                                               f"{promote.LEGACY}/weibo2gphotos-studio.exe"]))
            self.assertEqual(bundle.read(f"{promote.LEGACY}/weibo2gphotos.exe"), (self.root / "weibo2gphotos.exe").read_bytes())

    def test_rejects_bad_legacy_archive_before_draft_even_with_valid_checksum(self):
        host, launcher = (f"{promote.LEGACY}/{name}" for name in ("weibo2gphotos.exe", "weibo2gphotos-studio.exe"))
        original_download = self.download
        for kind in ("wrong-host", "extra", "traversal", "symlink", "duplicate", "missing", "empty", "wrong-commit",
                     "missing-comment", "wrong-notes"):
            def download(package, folder):
                archive = original_download(package, folder)
                if package != promote.LEGACY:
                    return
                with zipfile.ZipFile(archive) as f:
                    comment = f.comment
                with zipfile.ZipFile(archive, "w") as f:
                    f.comment = (b"" if kind == "missing-comment" else
                                 comment.replace(COMMIT.encode(), b"2" * 40) if kind == "wrong-commit" else
                                 comment.replace(hashlib.sha256(CHANGELOG).hexdigest().encode(), b"a" * 64) if kind == "wrong-notes" else comment)
                    f.writestr(host, b"other host" if kind == "wrong-host" else self.host_bytes)
                    if kind == "symlink":
                        link = zipfile.ZipInfo(launcher)
                        link.external_attr = (stat.S_IFLNK | 0o777) << 16
                        f.writestr(link, host)
                    elif kind != "missing":
                        f.writestr(launcher, b"" if kind == "empty" else b"fixture launcher")
                    if kind == "duplicate":
                        with self.assertWarns(UserWarning):
                            f.writestr(host, self.host_bytes)
                    if kind in {"extra", "traversal"}:
                        f.writestr("unexpected.dll" if kind == "extra" else "../outside", b"unwanted")
                archive.with_suffix(".zip.sha256").write_bytes(f"{promote.sha256(archive)}  {archive.name}\n".encode())
            with self.subTest(kind=kind), patch.object(self, "download", download), self.assertRaises(ValueError):
                self.promote()
            self.assertEqual(self.releases, [])

    def test_missing_or_empty_modern_exe_rejected_before_creating_draft(self):
        for host in (None, b""):
            self.host_bytes = host
            with self.subTest(host=host), self.assertRaisesRegex(ValueError, "weibo2gphotos.exe"):
                self.promote()
            self.assertEqual(self.releases, [])

    def test_duplicate_or_symlink_host_in_valid_carrier_is_rejected(self):
        for kind in ("duplicate", "symlink"):
            folder = self.root / promote.MODERN
            folder.mkdir(exist_ok=True)
            archive = folder / f"{promote.MODERN}.zip"
            member = f"{promote.MODERN}/weibo2gphotos.exe"
            with zipfile.ZipFile(archive, "w") as writer:
                if kind == "duplicate":
                    writer.writestr(member, self.host_bytes)
                    with self.assertWarns(UserWarning):
                        writer.writestr(member, b"different")
                else:
                    link = zipfile.ZipInfo(member)
                    link.create_system = 3
                    link.external_attr = 0o120777 << 16
                    writer.writestr(link, b"unrelated.exe")
            with self.subTest(kind=kind), self.assertRaisesRegex(ValueError, "weibo2gphotos.exe"):
                promote.portable_windows_host(archive, self.root)
            self.assertFalse((self.root / "weibo2gphotos.exe").exists())

    def test_older_tag_never_supersedes_newer_version(self):
        self.releases.append({"tag_name": "v1.12.0", "draft": False, "prerelease": False})
        self.promote()
        self.assertEqual(self.publications, ["make_latest=false"])

    def test_other_sha_with_valid_archive_checksum_rejected_before_draft(self):
        self.wrong_commit = "2b" * 20
        with self.assertRaisesRegex(ValueError, "Wrong version, commit or platform"):
            self.promote()
        self.assertEqual(self.releases, [])

    def test_moved_tag_does_not_publish(self):
        self.tag_commit = "2b" * 20
        with self.assertRaisesRegex(ValueError, "Tag moved"):
            self.promote()
        self.assertEqual(self.publications, [])

    def test_missing_upload_does_not_publish_and_retry_accepts_own_matching_draft(self):
        self.drop = True
        with self.assertRaisesRegex(ValueError, "asset set is incomplete"):
            self.promote()
        self.assertEqual(self.publications, [])
        # Reuse immutable CI archive bytes rather than synthesizing different gzip timestamps.
        self.download = lambda *args: None
        self.drop = False
        self.promote()
        self.assertEqual(len(self.remote), 8)
        self.assertEqual(self.publications, ["make_latest=true"])

    def test_remote_digest_mismatch_blocks_promotion(self):
        self.remote = [{"name": "weibo2gphotos-linux-x86_64.tar.gz", "state": "uploaded", "digest": "sha256:bad"}]
        with self.assertRaisesRegex(ValueError, "refusing to replace"):
            self.promote()
        self.assertEqual(self.publications, [])

    def test_bad_archive_checksum_fails(self):
        for package in promote.PACKAGES:
            archive = self.download(package, self.root / package)
        with archive.open("ab") as out:
            out.write(b"modified")
        with self.assertRaisesRegex(ValueError, "Incorrect checksum"):
            promote.verify(self.root, TAG, COMMIT, CHANGELOG)


    def test_missing_duplicate_or_empty_version_stops_before_downloading(self):
        for invalid in (b"## [Unreleased]\n\n- Future.\n", b"## [1.2.3]\n\n### Added\n",
                        CHANGELOG + b"\n## [1.2.3]\n\n- Duplicate.\n", b"## [1.2.3] bad date\n- Change.\n"):
            with self.subTest(changelog=invalid), patch.object(self, "gh", side_effect=AssertionError("network call")):
                (self.source / "CHANGELOG.md").write_bytes(invalid)
                with self.assertRaisesRegex(ValueError, "changelog"):
                    self.promote()

    def test_workspace_and_app_lock_versions_must_match_tag(self):
        for path, bad, reason in (("Cargo.toml", MANIFEST.replace("1.2.3", "1.2.4"), "workspace version"),
                                  ("Cargo.lock", LOCK.replace('name = "w2g-desktop"\nversion = "1.2.3"',
                                                               'name = "w2g-desktop"\nversion = "1.2.4"'), "w2g-desktop lockfile"),
                                  ("Cargo.lock", LOCK.replace('name = "weibo2gphotos"\nversion = "1.2.3"',
                                                               'name = "weibo2gphotos"\nversion = "1.2.4"'), "weibo2gphotos lockfile")):
            with self.subTest(path=path, reason=reason), patch.object(self, "gh", side_effect=AssertionError("network call")):
                target = self.source / path
                original = target.read_bytes()
                target.write_text(bad, encoding="utf-8")
                try:
                    with self.assertRaisesRegex(ValueError, reason):
                        self.promote()
                finally:
                    target.write_bytes(original)

    def test_changed_or_missing_archived_changelog_stops_before_draft(self):
        for changelog in (CHANGELOG + b"changed", None):
            with self.subTest(changelog=changelog), self.assertRaisesRegex(ValueError, "[Cc]hangelog"):
                self.archive_changelog = changelog
                self.promote()
                self.assertEqual(self.releases, [])
        self.assertEqual(self.releases, [])

    def test_draft_with_mismatched_notes_is_never_overwritten(self):
        self.releases.append({"id": 7, "tag_name": TAG, "body": "Different notes", "draft": True,
                              "target_commitish": COMMIT, "prerelease": False})
        with self.assertRaisesRegex(ValueError, "refusing to modify"):
            self.promote()
        self.assertEqual(self.remote, [])
        self.assertEqual(self.publications, [])


    def test_identical_published_release_is_an_idempotent_noop(self):
        self.promote()
        self.releases[0]["draft"] = False
        self.download = lambda *args: None  # Same immutable main CI archive bytes.
        self.promote()
        self.assertEqual(len(self.remote), 8)
        self.assertEqual(self.publications, ["make_latest=true"])

    def test_duplicate_archived_changelog_is_rejected_for_zip_and_tar(self):
        for suffix in (".zip", ".tar.gz"):
            with self.subTest(suffix=suffix):
                path = self.root / ("duplicate" + suffix)
                member = "bundle/CHANGELOG.md"
                if suffix == ".zip":
                    with zipfile.ZipFile(path, "w") as writer, warnings.catch_warnings():
                        warnings.simplefilter("ignore", UserWarning)  # Deliberate duplicate fixture.
                        writer.writestr(member, CHANGELOG)
                        writer.writestr(member, CHANGELOG)
                else:
                    with tarfile.open(path, "w:gz") as writer:
                        for _ in range(2):
                            header = tarfile.TarInfo(member)
                            header.size = len(CHANGELOG)
                            writer.addfile(header, io.BytesIO(CHANGELOG))
                with self.assertRaisesRegex(ValueError, "duplicate"):
                    promote.read_members(path, {member: promote.CHANGELOG_LIMIT})

    def test_current_workspace_version_has_release_notes(self):
        with (promote.ROOT / "Cargo.toml").open("rb") as manifest:
            version = tomllib.load(manifest)["workspace"]["package"]["version"]
        changelog, notes = promote.release_metadata(promote.ROOT, f"v{version}")
        self.assertEqual(changelog, (promote.ROOT / "CHANGELOG.md").read_bytes())
        self.assertTrue(notes)


if __name__ == "__main__":
    unittest.main()
