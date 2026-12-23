#!/usr/bin/env python3
"""Test which files attribution.py collects and which gaps it reports, on synthetic packages."""
import hashlib
import json
from pathlib import Path
import sys
import tempfile
import unittest
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parent))
import attribution

COMMIT = "a" * 40
TEXT = b"Permission is hereby granted, free of charge\n"
REGISTRY = "registry+https://example.test/index"


class Attribution(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.dir = Path(temporary.name).resolve()

    def notices(self, name, files, commit=None, source=REGISTRY):
        """The notices the whole tool lists for one package, with a stored upstream text if a commit is given."""
        root = self.dir / name
        root.mkdir(parents=True, exist_ok=True)
        (root / ".cargo_vcs_info.json").write_text(json.dumps({"git": {"sha1": COMMIT}}), encoding="utf-8")
        for file in files:
            (root / file).parent.mkdir(parents=True, exist_ok=True)
            (root / file).write_bytes(files[file] if isinstance(files, dict) else TEXT)
        stored = self.dir / "retrieved"
        stored.mkdir(exist_ok=True)
        digest = hashlib.sha256(TEXT).hexdigest()
        (stored / f"{digest}.txt").write_bytes(TEXT)
        entry = {"name": name, "version": "1.0.0", "path": "upstream/LICENSE", "sha256": digest,
                 "retrieved_from": f"https://raw.githubusercontent.com/o/r/{commit}/LICENSE"}
        (stored / "index.json").write_text(json.dumps({"notices": [entry] if commit else []}), encoding="utf-8")
        graph = {"workspace_members": [], "packages": [{
            "id": name, "name": name, "version": "1.0.0", "license": "MIT", "repository": None,
            "source": source, "manifest_path": str(root / "Cargo.toml"),
        }]}
        typescript = {"name": "typescript", "version": "0", "notices": []}, {}
        with mock.patch.multiple(attribution, create=True, RETRIEVED=stored, metadata=lambda: graph,
                                 typescript_record=lambda: typescript, embedded_record=dict):
            catalogue = json.loads(attribution.generate()[Path("DEPENDENCIES.json")])
        return [notice["path"] for notice in catalogue["packages"][0]["notices"]]

    def test_license_directories_and_other_notice_names_are_found_at_any_depth(self):
        files = [".licenses/Someone-MIT", "AUTHORS", "GZIP-NOTICES.md", "LICENSE", "LICENSES/MIT.txt", "THIRD_PARTY",
                 "UNLICENSE", "vendor/NOTICE", "src/authors.rs"]
        self.assertEqual(self.notices("full", files), files[:-1])

    def test_only_the_packages_own_terms_close_a_gap(self):
        for number, files in enumerate([
            [], {"AUTHORS": b"Ann\n"}, ["vendor/AUTHORS"], ["NOTICE"], ["THIRD-PARTY-NOTICES.txt"],
            ["LICENSE-THIRD-PARTY"], ["vendor/LICENSE"],
            ["LICENSE-vendored"], ["LICENSES/MIT.txt"], ["license.rs"], ["LICENSE-Apache-2.0"],
            {"LICENSE": b"Licensed under MIT. See the repository.\n"},
            {"AUTHORS": b"Ann. See LICENSE-vendored.\n", "LICENSE-vendored": TEXT},
        ]):
            with self.subTest(files=files):
                with self.assertRaisesRegex(ValueError, f"no license terms for gap{number} 1.0.0"):
                    self.notices(f"gap{number}", files)
                self.assertEqual(self.notices(f"gap{number}", files, COMMIT), [*files, "upstream/LICENSE"])
        for number, file in enumerate(["LICENSE-other-bits", ".licenses/Someone-MIT"]):
            with self.subTest(pointed=file):
                files = {"LICENSE": f"See {file}.\n".encode(), file: TEXT}
                self.assertEqual(self.notices(f"pointed{number}", files), sorted(files))
        for number, file in enumerate(["LICENSE", "UNLICENSE", "COPYING.md", "license-mit", "LICENSE.MIT.txt", "AUTHORS"]):
            with self.subTest(file=file):
                self.assertEqual(self.notices(f"own{number}", [file]), [file])

    def test_a_stored_text_must_come_from_the_recorded_commit(self):
        with self.assertRaisesRegex(ValueError, "recorded commit"):
            self.notices("bare", [], "b" * 40)

    def test_a_git_package_without_a_license_takes_its_repository_files(self):
        (self.dir / "repo/.git").mkdir(parents=True)
        (self.dir / "repo/LICENSE").write_bytes(TEXT)
        (self.dir / "repo/NOTICE").write_bytes(b"A notice\n")
        source = "git+https://example.test/repo"
        self.assertEqual(self.notices("repo/crates/a", ["THIRD-PARTY-NOTICES.txt"], source=source),
                         ["THIRD-PARTY-NOTICES.txt", "repository/LICENSE", "repository/NOTICE"])
        self.assertEqual(self.notices("repo/crates/b", ["LICENSE"], source=source), ["LICENSE"])


if __name__ == "__main__":
    unittest.main()
