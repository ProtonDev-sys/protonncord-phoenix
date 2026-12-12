"""Exercise the publisher without a network, release key or real uploads."""
import hashlib
import io
import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

import publish


class PublisherTests(unittest.TestCase):
    def test_version(self):
        self.assertEqual(publish.version_after("v0.4.11", "0.4.10"), "0.4.12")
        self.assertEqual(publish.version_after("v0.4.11", "0.5.0"), "0.5.0")

    def simulate(self, *, merged=True, moved=False, corrupt=False):
        self.commands = []
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            cargo = root / "Cargo.toml"
            cargo.write_text('[workspace.package]\nversion = "0.4.10"\n')

            def run(args, **kwargs):
                self.commands.append(args)
                if args == ("cargo", "xtask", "release"):
                    self.assertIn('version = "0.4.12"', cargo.read_text())
                    dist = root / "target" / "dist"
                    dist.mkdir(parents=True)
                    (dist / publish.ASSETS[0]).write_bytes(b"bad" if corrupt else b"ok")
                    (dist / "update.json").write_text(json.dumps(dict(
                        version="0.4.12", size=2, sha256=hashlib.sha256(b"ok").hexdigest())))

            prs = [{"merged_at": "today" if merged else None, "base": {"ref": "main"}}]
            with (patch.object(publish, "api", return_value=prs),
                  patch.object(publish, "latest", return_value="v0.4.11"),
                  patch.object(publish, "main_head", return_value="next" if moved else "head"),
                  patch.object(publish, "output", side_effect=["head", "head", ""]),
                  patch.object(publish.subprocess, "run", side_effect=run)):
                publish.publish(root, "v0.4.11", "head", io.StringIO())

    def test_only_merged_changes_ship(self):
        self.simulate(merged=False)
        self.assertFalse(any(cmd[0] in ("cargo", "gh") for cmd in self.commands))
        self.simulate()
        self.assertEqual(self.commands[-1][:4], ("gh", "release", "create", "v0.4.12"))
        self.assertEqual(self.commands[-1][self.commands[-1].index("--target") + 1], "head")

    def test_no_upload_after_race_or_bad_build(self):
        for case in ({"moved": True}, {"corrupt": True}):
            with self.assertRaises(RuntimeError):
                self.simulate(**case)
            self.assertFalse(any(cmd[0] == "gh" for cmd in self.commands))


if __name__ == "__main__":
    unittest.main()
