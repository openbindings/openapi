#!/usr/bin/env python3
"""Test which packages of the embedded module reach the advisory check, and when an exception must go."""
import hashlib
import json
from pathlib import Path
import sys
import tempfile
import tomllib
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parent))
import module_packages as module

MODULE = module.INVENTORY.parent / 'src/guest.wasm'

WITHOUT_FEATURE = ('one', '1.2.3', 'raw', ['RUSTSEC-2026-0001'])
READ = ('one', '1.2.3', 'sum of the module', 'RUSTSEC-2026-0002', 'Nothing calls it. Read: all of it.')


def inventory(*packages):
    return {'ordinary_sha256': 'sum of the module', 'locked_registry_archives': {f'{n}-{v}.crate': f'sum of {n} {v}' for n, v, _ in packages},
            'guest_cargo_metadata': {
        'packages': [{'id': f'{n} {v}', 'name': n, 'version': v, 'source': s} for n, v, s in packages],
        'resolve': {'nodes': [{'id': f'{n} {v}', 'features': ['std']} for n, v, _ in packages]},
    }}


class ModulePackages(unittest.TestCase):
    def written(self, graph, without_feature=(), read_there=()):
        with tempfile.TemporaryDirectory() as directory:
            _, others = module.write(Path(directory), graph, without_feature, read_there)
            read = lambda name: tomllib.loads((Path(directory) / name).read_text(encoding='utf-8'))
            return read('Cargo.toml')['dependencies'], read('Cargo.lock')['package'], read('deny.toml')['advisories'], others

    def test_each_package_is_asked_for_at_its_exact_version(self):
        packages, locked, policy, others = self.written(inventory(
            ('one', '1.2.3', module.CRATES_IO), ('one', '2.0.0', module.CRATES_IO), ('engine', '0.1.0', None)))
        self.assertEqual([(p['package'], p['version'], p['default-features'], p['features']) for p in packages.values()],
                         [('one', '=1.2.3', False, ['std']), ('one', '=2.0.0', False, ['std'])])
        self.assertEqual(locked[1], {'name': 'one', 'version': '2.0.0', 'source': module.CRATES_IO,
                                     'checksum': 'sum of one 2.0.0'})
        self.assertEqual(policy, {'version': 2, 'yanked': 'warn', 'ignore': []})
        self.assertEqual(others, ['engine 0.1.0'])

    def test_a_read_advisory_holds_for_one_version_in_one_module(self):
        one = inventory(('one', '1.2.3', module.CRATES_IO))
        _, _, policy, _ = self.written(one, [WITHOUT_FEATURE], [READ])
        self.assertEqual([entry['id'] for entry in policy['ignore']], ['RUSTSEC-2026-0001', 'RUSTSEC-2026-0002'])
        self.assertEqual(policy['ignore'][1]['reason'], READ[4])
        with self.assertRaisesRegex(ValueError, 'no longer holds one 1.2.3'):
            self.written(inventory(('one', '1.2.4', module.CRATES_IO)), [], [READ])
        with self.assertRaisesRegex(ValueError, 'RUSTSEC-2026-0002 was read for another module'):
            self.written({**one, 'ordinary_sha256': 'another sum'}, [], [READ])

    def test_an_exception_holds_for_one_version_without_its_feature(self):
        _, _, policy, _ = self.written(inventory(('one', '1.2.3', module.CRATES_IO)), [WITHOUT_FEATURE])
        self.assertEqual(policy['ignore'], [{'id': 'RUSTSEC-2026-0001', 'reason': 'It needs the feature raw, and the module is built without it.'}])
        with self.assertRaisesRegex(ValueError, 'no longer holds one 1.2.3'):
            self.written(inventory(('one', '1.2.4', module.CRATES_IO)), [WITHOUT_FEATURE])
        with self.assertRaisesRegex(ValueError, 'built with std of one: RUSTSEC-2026-0001'):
            self.written(inventory(('one', '1.2.3', module.CRATES_IO)), [('one', '1.2.3', 'std', WITHOUT_FEATURE[3])])

    def test_nothing_is_left_out_without_a_word(self):
        for graph in [inventory(), inventory(('one', '1.2.3', 'registry+https://example.test/index'))]:
            with self.assertRaises(ValueError):
                self.written(graph)

    def test_the_embedded_module_is_covered(self):
        embedded = json.loads(module.INVENTORY.read_text(encoding='utf-8'))
        self.assertEqual(embedded['ordinary_sha256'], hashlib.sha256(MODULE.read_bytes()).hexdigest())
        packages, locked, _, others = self.written(embedded, module.WITHOUT_FEATURE, module.READ)
        self.assertEqual(len(packages) + len(others), len(embedded['guest_cargo_metadata']['packages']))
        self.assertEqual(len(locked), len(packages))
        self.assertIn('serde_json', [p['package'] for p in packages.values()])


if __name__ == '__main__':
    unittest.main()
