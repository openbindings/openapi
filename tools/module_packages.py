#!/usr/bin/env python3
"""Write a manifest of what the embedded evaluator module was built from, so that `cargo deny` can check it.

The module has no lock file here: its bill of materials names the packages. The manifest asks for each of
them at exactly that version. The lock file lets Cargo take a version that was withdrawn from crates.io later.
Usage: python tools/module_packages.py DIRECTORY
"""
import json
from pathlib import Path
import sys

ROOT = Path(__file__).resolve().parents[1]
INVENTORY = ROOT / 'crates/openbindings-jsonata/BILL-OF-MATERIALS.json'
CRATES_IO = 'registry+https://github.com/rust-lang/crates.io-index'
# Advisories that were read and do not reach the module, for one version each. The first list holds where the
# module is built without the feature named. The second holds for one module, by its SHA-256: what was read there
# says nothing about another. Each entry goes when the module no longer holds that version.
WITHOUT_FEATURE = [
    ('serde_json', '1.0.154', 'raw_value', ['RUSTSEC-2026-0649', 'RUSTSEC-2026-0650']),
]
READ = [
    ('serde_json', '1.0.154', '4208aa785b0ef9c9144ca055f5d120dffead3178e42bc2d6250f6e29a442a502', 'RUSTSEC-2026-0659',
     'It needs JSON text that is read straight into a map whose keys are bool, and the module has none. Read: the '
     'sources of all 35 packages at the versions and checksums of the bill of materials, for maps with such keys '
     '(also behind aliases, derives and own key readers), and every place where the module reads JSON text. There '
     'the keys are read as strings, or skipped.'),
]


def packages(metadata):
    """The packages from crates.io, as (name, version, features), and the names of the others."""
    features = {node['id']: node['features'] for node in metadata['resolve']['nodes']}
    registry, others = [], []
    for package in metadata['packages']:
        if package['source'] == CRATES_IO:
            registry.append((package['name'], package['version'], features[package['id']]))
        elif package['source'] is None:
            others.append(f"{package['name']} {package['version']}")
        else:
            raise ValueError(f"unknown source of {package['name']}: {package['source']}")
    if not registry:
        raise ValueError('the bill of materials names no package from crates.io')
    return registry, others


def manifest(registry):
    lines = ['[package]', 'name = "module-packages"', 'version = "0.0.0"', 'edition = "2024"', 'publish = false',
             '', '[workspace]', '', '[dependencies]']
    for number, (name, version, features) in enumerate(registry):
        lines.append(f'p{number} = {{ package = {json.dumps(name)}, version = {json.dumps("=" + version)}, '
                     f'default-features = false, features = {json.dumps(features)} }}')
    return '\n'.join(lines) + '\n'


def lock(registry, archives):
    entry = '[[package]]\nname = {}\nversion = {}\nsource = {}\nchecksum = {}\n'
    return '\n'.join(['version = 4\n', *(
        entry.format(*map(json.dumps, (name, version, CRATES_IO, archives[f'{name}-{version}.crate'])))
        for name, version, _ in registry)])


def policy(registry, module, without_feature, read):
    """The advisory policy, with the exceptions. One whose version is gone must be deleted here.

    A withdrawn version only warns: no change here can replace it, that takes another module.
    """
    present = {(name, version): features for name, version, features in registry}
    for name, version, *_ in [*without_feature, *read]:
        if (name, version) not in present:
            raise ValueError(f'the module no longer holds {name} {version}: delete its exceptions')
    ignored = []
    for name, version, feature, advisories in without_feature:
        if feature in present[name, version]:
            raise ValueError(f'the module is built with {feature} of {name}: {", ".join(advisories)} may reach it')
        reason = f'It needs the feature {feature}, and the module is built without it.'
        ignored += [(advisory, reason) for advisory in advisories]
    for name, version, sha256, advisory, reason in read:
        if sha256 != module:
            raise ValueError(f'{advisory} was read for another module: read what this one holds')
        ignored.append((advisory, reason))
    lines = [f'    {{ id = {json.dumps(advisory)}, reason = {json.dumps(reason)} }},' for advisory, reason in ignored]
    return '\n'.join(['[advisories]', 'version = 2', 'yanked = "warn"', 'ignore = [', *lines, ']']) + '\n'


def write(directory, inventory, without_feature, read):
    registry, others = packages(inventory['guest_cargo_metadata'])
    files = {'Cargo.toml': manifest(registry), 'Cargo.lock': lock(registry, inventory['locked_registry_archives']),
             'deny.toml': policy(registry, inventory['ordinary_sha256'], without_feature, read), 'src/lib.rs': ''}
    for name, text in files.items():
        path = directory / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text, encoding='utf-8')
    return registry, others


def main():
    directory = Path(sys.argv[1])
    registry, others = write(directory, json.loads(INVENTORY.read_text(encoding='utf-8')), WITHOUT_FEATURE, READ)
    print(f'{len(registry)} packages of the embedded module are in {directory}. '
          f'No advisory can name these, which are not from crates.io: {", ".join(others)}')


if __name__ == '__main__':
    main()
