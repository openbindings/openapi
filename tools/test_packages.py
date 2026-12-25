#!/usr/bin/env python3
"""Package the crates without compiling them, and check the license and notices each carries."""
from pathlib import Path
import json
import posixpath
import re
import subprocess
import tarfile
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]
EVALUATOR = "openbindings-jsonata"
CRATES = [EVALUATOR, "openbindings-openapi", "openbindings-openapi-exposure"]


class Packages(unittest.TestCase):
    def test_each_crate_carries_its_license_and_notices(self):
        with tempfile.TemporaryDirectory() as target:
            result = subprocess.run(
                ["cargo", "package", "--locked", "--offline", "--no-verify", "--allow-dirty", "--exclude-lockfile",
                 "--target-dir", target, *(flag for name in CRATES for flag in ("-p", name))],
                cwd=ROOT, capture_output=True, encoding="utf-8")
            self.assertEqual(result.returncode, 0, result.stderr)
            for name in CRATES:
                with self.subTest(name):
                    with tarfile.open(next(Path(target, "package").glob(f"{name}-*.crate"))) as archive:
                        files = {path.split("/", 1)[1]: archive.extractfile(path).read() for path in archive.getnames()}
                    self.assertEqual(files.get("LICENSE"), (ROOT / "LICENSE").read_bytes())
                    self.assertIn(b"The OpenBindings Authors", files.get("NOTICE", b""))
                    self.links(files)
                    if name == EVALUATOR:
                        self.embedded_module(files)

    def links(self, files):
        """A page in a crate is read without the repository: a link out of the crate has to be absolute."""
        folders = {posixpath.dirname(path) for path in files}
        for page in (path for path in files if path.endswith(".md")):
            for target in re.findall(r"\]\(([^)\s#]+)", files[page].decode()):
                if not re.match(r"[a-z][a-z0-9+.-]*:", target):
                    path = posixpath.normpath(posixpath.join(posixpath.dirname(page), target))
                    self.assertTrue(path in files or path in folders, f"{page} links to {target}")

    def embedded_module(self, files):
        """The notices name every package of the embedded module's inventory that comes from a registry."""
        notices = files.get("THIRD-PARTY-NOTICES.txt", b"").decode()
        self.assertIn("Rust standard library", notices)
        inventory = json.loads(files.get("BILL-OF-MATERIALS.json", b"{}"))["guest_cargo_metadata"]
        packages = [p for p in inventory["packages"] if p["source"]]
        self.assertTrue(packages)
        for package in packages:
            self.assertIn(f"\n{package['name']}-{package['version']}/", notices)


if __name__ == "__main__":
    unittest.main()
