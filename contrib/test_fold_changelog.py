"""Exercise the fold and its staging behavior in a disposable Git repository."""

import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path


class FoldChangelog(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.pending = self.root / "changelog.d"
        self.pending.mkdir()
        self.archive = self.pending / "archive"
        self.log = self.root / "CHANGELOG.md"
        self.log.write_text("# News\n\n## Unreleased\n\n## Prior\n", encoding="utf-8")
        self.note = self.pending / "6.650-ship.feature.md"
        self.note.write_text("- Stand on the ship’s deck.\n  - Ride ashore.\n", encoding="utf-8")
        (self.pending / "README.md").write_text("Instructions\n", encoding="utf-8")
        (self.root / "contrib").mkdir()
        self.script = self.root / "contrib" / "fold-changelog.py"
        shutil.copyfile(Path(__file__).with_name(self.script.name), self.script)
        self.git("init", "-q")
        self.git("config", "core.hooksPath", "no-hooks")
        self.git("config", "core.autocrlf", "false")
        self.git("add", ".")
        self.git("-c", "user.name=Test", "-c", "user.email=test@example.invalid",
                 "commit", "-qm", "Fixture", "--no-gpg-sign")

    def git(self, *args):
        return subprocess.check_output(["git", *args], cwd=self.root)

    def fold(self, *args, success=True):
        result = subprocess.run(
            [sys.executable, str(self.script), *args], cwd=self.root, capture_output=True
        )
        self.assertEqual(result.returncode == 0, success, result.stderr)
        return result.stdout

    def test_archives_once_and_preserves_existing_entries(self):
        self.archive.mkdir()
        prior = self.archive / "old.fix.md"
        prior.write_bytes(b"- Old entry.\n")
        original = self.note.read_bytes()
        self.assertIn(self.note.name.encode(), self.fold("--check"))
        self.assertTrue(self.note.exists())
        self.fold()
        self.assertFalse(self.note.exists())
        self.assertEqual((self.archive / self.note.name).read_bytes(), original)
        self.assertTrue((self.pending / "README.md").exists())
        self.assertEqual(self.git("show", ":changelog.d/archive/" + self.note.name), original)
        folded = self.git("show", ":CHANGELOG.md")
        self.assertEqual(
            folded.decode().splitlines(),
            ["# News", "", "## Unreleased", "", *original.decode().splitlines(), "", "## Prior"],
        )
        self.assertEqual(self.fold("--check"), b"")
        self.fold()
        self.assertEqual(self.git("show", ":CHANGELOG.md"), folded)
        self.assertEqual(prior.read_bytes(), b"- Old entry.\n")

    def test_collision_or_uncommitted_changes_stop_before_writing(self):
        original = self.log.read_bytes()
        self.archive.mkdir()
        prior = self.archive / self.note.name
        prior.write_bytes(b"Keep me")
        self.fold(success=False)
        self.assertEqual(prior.read_bytes(), b"Keep me")
        prior.unlink()
        extra = self.pending / "other.md"
        extra.write_bytes(b"- Another entry.\n")
        self.fold(success=False)
        extra.unlink()
        self.note.write_bytes(b"- Uncommitted edit.\n")
        self.fold(success=False)
        self.git("add", ".")
        self.fold(success=False)
        self.assertEqual(self.note.read_bytes(), b"- Uncommitted edit.\n")
        self.assertEqual(self.log.read_bytes(), original)
        self.assertFalse(prior.exists())


if __name__ == "__main__":
    unittest.main()
