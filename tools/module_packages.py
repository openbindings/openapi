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
# Advisories that were read and do not reach the module: for one version each, and only without the feature named.
EXCEPTIONS = [
    ('serde_json', '1.0.154', 'raw_value', ['RUSTSEC-2026-0649', 'RUSTSEC-2026-0650']),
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


def policy(registry, exceptions):
    """The advisory policy, with the exceptions. One whose version is gone must be deleted here.

    A withdrawn version only warns: no change here can replace it, that takes another module.
    """
    present = {(name, version): features for name, version, features in registry}
    lines = ['[advisories]', 'version = 2', 'yanked = "warn"', 'ignore = [']
    for name, version, feature, advisories in exceptions:
        if (name, version) not in present:
            raise ValueError(f'the module no longer holds {name} {version}: delete its entry from EXCEPTIONS')
        if feature in present[name, version]:
            raise ValueError(f'the module is built with {feature} of {name}: {", ".join(advisories)} may reach it')
        reason = f'It needs the feature {feature}, and the module is built without it.'
        lines += [f'    {{ id = {json.dumps(advisory)}, reason = {json.dumps(reason)} }},' for advisory in advisories]
    return '\n'.join([*lines, ']']) + '\n'


def write(directory, inventory, exceptions):
    registry, others = packages(inventory['guest_cargo_metadata'])
    files = {'Cargo.toml': manifest(registry), 'Cargo.lock': lock(registry, inventory['locked_registry_archives']),
             'deny.toml': policy(registry, exceptions), 'src/lib.rs': ''}
    for name, text in files.items():
        path = directory / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text, encoding='utf-8')
    return registry, others


def main():
    directory = Path(sys.argv[1])
    registry, others = write(directory, json.loads(INVENTORY.read_text(encoding='utf-8')), EXCEPTIONS)
    print(f'{len(registry)} packages of the embedded module are in {directory}. '
          f'No advisory can name these, which are not from crates.io: {", ".join(others)}')


if __name__ == '__main__':
    main()
