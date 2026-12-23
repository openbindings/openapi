#!/usr/bin/env python3
"""Regenerate the adapter's attribution inventories offline; --check never writes.

Following the SDK generator, derive metadata and hashes from locked, cached
sources, never from the generated inventories. Preserve the adapter's original
scope and serialization: all resolved Cargo packages except workspace members,
including development/platform packages, sorted by (name, version), followed by
the pinned npm TypeScript development tool. No platform filter is applied.

A package's notices are its files, at any depth and in any case, that are in a
directory named for licenses, such as .licenses or LICENSES, or whose names start
with LICENSE, UNLICENSE, COPYING, COPYRIGHT, NOTICE or THIRD-PARTY, have NOTICE or
NOTICES as a word, or are AUTHORS. Notices found only in source comments are not
collected.

A package has its own terms when a license file at its root holds the wording of a
license. Its name may add only words of the package's declared license, as in
LICENSE-MIT, and .txt or .md. Another license file, such as LICENSE-vendored or one in
LICENSES, counts only if a root license file so named points to it. A root AUTHORS
file counts if it holds that wording itself, as in r-efi. A NOTICE file, a third-party
notice, a vendored directory's license and a file that only names a license do not
count. A Git package without its own terms also takes its checkout's root license and
notice files, under repository/. A registry package without them also takes its exact
name and version's entries in attribution/retrieved/index.json: upstream texts stored
by SHA-256, each with a URL pinned to the commit the package records in its
.cargo_vcs_info.json. A package still without its own terms is an error. This
inventory makes no claim that the texts satisfy any license.

TypeScript contributes LICENSE.txt and ThirdPartyNoticeText.txt. Hash original
bytes; normalize CRLF/CR to LF and strip trailing whitespace only when rendering
notice bodies. JSON uses two-space indentation, ASCII escapes and a final LF.
Notice headings and sections retain the adapter's original byte format.
The evaluator module the workspace embeds was built elsewhere, so it is one entry: its
hash, and the hashes of the inventory and notices that ship beside it.
Acquire sources with cargo fetch --locked and npm ci --ignore-scripts first.
"""

import argparse
import difflib
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import sys


ROOT = Path(__file__).resolve().parents[1]
SCOPE = (
    "Resolved Cargo graph, including development and platform-specific packages, "
    "plus the pinned npm development tool; not a runtime-only claim."
)
EVALUATOR = Path("crates/openbindings-jsonata")
EMBEDDED = {
    "artifact": EVALUATOR / "src/guest.wasm",
    "inventory": EVALUATOR / "BILL-OF-MATERIALS.json",
    "notices": EVALUATOR / "THIRD-PARTY-NOTICES.txt",
}
RETRIEVED = ROOT / "tools/attribution/retrieved"
PREAMBLE = (
    "OpenBindings OpenAPI implementation dependency attribution\n"
    f"The notices of the evaluator module it embeds are in {EMBEDDED['notices'].as_posix()}.\n"
)

LICENSE = r'(?:un)?licen[cs]e|copying|copyright'
LICENSE_DIRECTORY = re.compile(r'\.?licen[cs]es?', re.I)
NOTICE = re.compile(rf'{LICENSE}|third[-_]?party|(.*[-_. ])?notices?([-_. ]|$)|authors(\.(txt|md))?$', re.I)
AUTHORS = re.compile(r'authors(\.(txt|md))?', re.I)
POINTED = re.compile(rf'(?:{LICENSE})[^/]*|{LICENSE_DIRECTORY.pattern}/[^/]+', re.I)
# Wording from the operative text of a license, which a pointer to one lacks.
TERMS = re.compile(
    r'permission is hereby granted|permission to use, copy, modify|redistribution and use in source and binary'
    r'|terms and conditions for use, reproduction|free and unencumbered software|provided .as.is., without any express'
    r'|mozilla public license version 2\.0 =|overtly, fully, permanently, irrevocably and unconditionally waives'
    r'|a data recipient may use, modify, and share the data', re.I)
PINNED = re.compile(r'https://raw\.githubusercontent\.com/[^/]+/[^/]+/([0-9a-f]{40})/[^\s]+')


def json_bytes(value):
    return (json.dumps(value, indent=2, ensure_ascii=True) + "\n").encode("utf-8")


def metadata():
    command = ["cargo", "metadata", "--offline", "--locked", "--format-version", "1"]
    env = os.environ.copy()
    env["CARGO_NET_OFFLINE"] = "true"
    result = subprocess.run(command, cwd=ROOT, env=env, capture_output=True, text=True)
    if result.returncode:
        raise ValueError("Cargo metadata failed:\n" + result.stderr.rstrip())
    return json.loads(result.stdout)


def supplements(directory):
    """The stored upstream texts by package name and version."""
    result = {}
    for entry in json.loads((directory / 'index.json').read_text(encoding='utf-8'))['notices']:
        data = (directory / f"{entry['sha256']}.txt").read_bytes()
        if hashlib.sha256(data).hexdigest() != entry['sha256']:
            raise ValueError(f"stored text does not match its SHA-256: {entry['sha256']}.txt")
        result.setdefault((entry['name'], entry['version']), []).append((entry['path'], data, entry['retrieved_from']))
    return result


def retrieved(package, source, stored):
    notices = stored.get((package['name'], package['version']), [])
    for path, _, url in notices:
        pinned = PINNED.fullmatch(url)
        commit = json.loads((source / '.cargo_vcs_info.json').read_text(encoding='utf-8'))['git']['sha1']
        if not pinned or pinned[1] != commit:
            raise ValueError(f"{package['name']} {package['version']}: {path} is not from its recorded commit {commit}")
    return notices


def repository_root(source):
    for directory in source.parents:
        if (directory / '.git').exists():
            return directory
    raise ValueError(f'no Git checkout root for {source}')


def is_notice(path):
    *directories, name = path.split('/')
    return bool(NOTICE.match(name) or any(LICENSE_DIRECTORY.fullmatch(d) for d in directories))


def names_own_license(path, declared):
    named = re.fullmatch(rf'(?:{LICENSE})([^/]*)', path.removeprefix('repository/'), re.I)
    words = re.compile(r'[a-z]+|[0-9]+')
    return bool(named) and set(words.findall(named[1].lower())) <= {*words.findall((declared or '').lower()), 'txt', 'md'}


def has_own_terms(notices, declared):
    """Whether a stored text, a root AUTHORS file or a license file that is the package's own holds license wording."""
    texts = {path: ' '.join(data.decode('utf-8', 'replace').split()) for path, data, _ in notices}
    own = {path for path in texts if names_own_license(path, declared)}
    pointed = {path for path in texts if POINTED.fullmatch(path) and any(path in texts[file] for file in own)}
    direct = {path for path, _, url in notices if url or AUTHORS.fullmatch(path)}
    return any(TERMS.search(texts[path]) for path in own | pointed | direct)


def notices_of(package, stored):
    """Each notice as its path, its bytes and the URL it was retrieved from, if any."""
    source = Path(package['manifest_path']).resolve().parent
    origin = package['source'] or 'path'
    if not origin.startswith(('registry+', 'git+')):
        raise ValueError(f"unsupported source for {package['name']}: {origin}")
    paths = {p.relative_to(source).as_posix(): p for p in source.rglob('*') if p.is_file()}
    notices = [(path, paths[path].read_bytes(), None) for path in sorted(paths) if is_notice(path)]
    if not has_own_terms(notices, package['license']):
        if origin.startswith('git+'):
            notices += [(f'repository/{p.name}', p.read_bytes(), None) for p in sorted(repository_root(source).iterdir())
                        if p.is_file() and re.match(rf'{LICENSE}|notice', p.name, re.I)]
        else:
            notices += retrieved(package, source, stored)
    if not has_own_terms(notices, package['license']):
        raise ValueError(f"no license terms for {package['name']} {package['version']}. Add its upstream text, pinned to "
                         'the commit it was published from, to tools/attribution/retrieved')
    return notices


def package_record(package, texts):
    notices, bodies = [], {}
    for relative, data, url in texts:
        notices.append({"path": relative, "sha256": hashlib.sha256(data).hexdigest(), "retrieved_from": url})
        bodies[relative] = data.decode("utf-8").replace("\r\n", "\n").replace("\r", "\n").rstrip()
    return {
        "name": package["name"],
        "version": package["version"],
        "declared_license": package["license"],
        "repository": package["repository"],
        "source": package["source"],
        "notices": notices,
    }, bodies


def embedded_record():
    return {
        role: {"path": path.as_posix(), "sha256": hashlib.sha256((ROOT / path).read_bytes()).hexdigest()}
        for role, path in EMBEDDED.items()
    }


def typescript_record():
    lock = json.loads((ROOT / "package-lock.json").read_text(encoding="utf-8"))
    spec = lock["packages"]["node_modules/typescript"]
    authored = json.loads((ROOT / "package.json").read_text(encoding="utf-8"))
    source = ROOT / "node_modules/typescript"
    installed = json.loads((source / "package.json").read_text(encoding="utf-8"))
    if spec["version"] != authored["devDependencies"]["typescript"] or installed["version"] != spec["version"]:
        raise ValueError("TypeScript sources do not match the exact development pin; run npm ci --offline --ignore-scripts")
    repository = installed["repository"]
    if isinstance(repository, dict):
        repository = repository["url"]
    repository = re.sub(r"^git\+", "", repository).removesuffix(".git")
    return package_record({
        "name": installed["name"], "version": spec["version"],
        "license": installed["license"], "repository": repository,
        "source": "npm development dependency",
    }, [(name, (source / name).read_bytes(), None) for name in ("LICENSE.txt", "ThirdPartyNoticeText.txt")])


def generate():
    graph = metadata()
    members = set(graph["workspace_members"])
    packages = sorted(
        (p for p in graph["packages"] if p["id"] not in members),
        key=lambda p: (p["name"], p["version"]),
    )
    stored = supplements(RETRIEVED)
    items, gaps = [], []
    for package in packages:
        try:
            items.append(package_record(package, notices_of(package, stored)))
        except ValueError as error:
            gaps.append(str(error))
    if gaps:
        raise ValueError("\n".join(gaps))
    items.append(typescript_record())
    notices = PREAMBLE
    for record, bodies in items:
        for notice in record["notices"]:
            relative = notice["path"]
            notices += f"\n===== {record['name']} {record['version']}: {relative} =====\n"
            notices += bodies[relative] + "\n"
    return {
        Path("DEPENDENCIES.json"): json_bytes({
            "scope": SCOPE, "embedded": embedded_record(), "packages": [r for r, _ in items],
        }),
        Path("THIRD-PARTY-NOTICES.txt"): notices.encode("utf-8"),
    }


def report_difference(path, actual, expected):
    if actual is None:
        print(f"STALE {path}: missing file; expected {len(expected)} bytes", file=sys.stderr)
        return
    offset = next((i for i, (a, b) in enumerate(zip(actual, expected)) if a != b), min(len(actual), len(expected)))
    line = actual[:offset].count(b"\n") + 1
    column = offset - actual.rfind(b"\n", 0, offset)
    print(
        f"STALE {path}: first difference at byte {offset} (line {line}, column {column}); "
        f"checked-in {len(actual)} bytes, expected {len(expected)} bytes", file=sys.stderr,
    )
    changes = list(difflib.unified_diff(
        actual.decode("utf-8", errors="replace").splitlines(keepends=True),
        expected.decode("utf-8", errors="replace").splitlines(keepends=True),
        fromfile=str(path) + " (checked-in)", tofile=str(path) + " (generated)", n=3,
    ))
    for change in changes[:80]:
        sys.stderr.write(change if change.endswith("\n") else change + "\n\\ No newline at end of file\n")
    if len(changes) > 80:
        print(f"... {len(changes) - 80} more diff lines omitted", file=sys.stderr)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--check", action="store_true", help="Fail if any inventory differs; do not write files")
    args = parser.parse_args()
    try:
        stale = []
        for path, expected in generate().items():
            destination = ROOT / path
            actual = destination.read_bytes() if destination.exists() else None
            if actual != expected:
                stale.append(path)
                if args.check:
                    report_difference(path, actual, expected)
                else:
                    destination.write_bytes(expected)
                    print(f"Wrote {path}")
        if args.check and stale:
            print(f"{len(stale)} stale attribution file(s); refresh with python3 tools/attribution.py", file=sys.stderr)
            return 1
        print("Both attribution files match the offline locked dependency graph.")
        return 0
    except (OSError, ValueError, KeyError) as error:
        print(f"Attribution error: {error}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main())
