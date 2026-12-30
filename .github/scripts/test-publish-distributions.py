"""Offline release-promotion contracts. No GitHub, credentials, or real executables."""

import importlib.util
import io
import json
import os
from pathlib import Path
import tarfile
import tempfile
import unittest
from unittest.mock import patch
import zipfile

spec = importlib.util.spec_from_file_location("promote", Path(__file__).with_name("publish-distributions.py"))
promote = importlib.util.module_from_spec(spec)
spec.loader.exec_module(promote)
TAG, COMMIT, RUN, REPO = "v1.2.3", "1a" * 20, "123", "example/distribution"
NOTE = f"Prebuilt distributions from main commit {COMMIT}.\n\nCI: https://github.com/{REPO}/actions/runs/{RUN}"


class PromotionTest(unittest.TestCase):
    def setUp(self):
        self.addCleanup(patch.stopall)
        patch.dict(os.environ, {"GITHUB_REPOSITORY": REPO}).start()
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.remote, self.releases, self.publications = [], [], []
        self.tag_commit = COMMIT
        self.wrong_commit = None
        self.drop = False

    def download(self, package, folder):
        folder.mkdir(exist_ok=True)
        suffix = promote.PACKAGES[package]
        archive = folder / f"{package}{suffix}"
        marker = f"{package}/BUILD-INFO.txt"
        data = f"version={TAG[1:]}\ncommit={self.wrong_commit or COMMIT}\npackage={package}\n".encode()
        if suffix == ".zip":
            with zipfile.ZipFile(archive, "w") as writer:
                writer.writestr(marker, data)
        else:
            with tarfile.open(archive, "w:gz") as writer:
                header = tarfile.TarInfo(marker)
                header.size = len(data)
                writer.addfile(header, io.BytesIO(data))
        (folder / f"{archive.name}.sha256").write_bytes(f"{promote.sha256(archive)}  {archive.name}\n".encode())
        return archive

    def gh(self, *args):
        if args[:2] == ("run", "download"):
            self.download(args[args.index("--name") + 1], Path(args[-1]))
        elif args[:3] == ("api", "--paginate", "--slurp"):
            return json.dumps([self.releases])
        elif args[:2] == ("release", "create"):
            self.assertIn("--draft", args)
            self.assertIn("--verify-tag", args)
            self.releases.append({"id": 7, "tag_name": TAG, "body": NOTE, "draft": True,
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
        with patch.object(promote, "gh", self.gh):
            promote.publish(self.root, TAG, COMMIT, RUN)

    def test_stable_tag_publishes_all_eight_verified_assets(self):
        self.promote()
        self.assertEqual(len(self.remote), 8)
        self.assertEqual(self.publications, ["make_latest=true"])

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
            promote.verify(self.root, TAG, COMMIT)


if __name__ == "__main__":
    unittest.main()
