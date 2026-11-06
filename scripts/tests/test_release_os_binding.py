"""Producer hash binding, without signing, network or package effects."""
import hashlib
import importlib.util
import json
import pathlib
import sys
import tempfile
import tarfile
import unittest

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parents[1]))
sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
from release_payload import os_component
from test_os_update import candidate
from d09_wire import release_digest


class ReleaseOsBinding(unittest.TestCase):
    def test_actual_owner_archive_retains_os_modules_and_schema_bytes(self):
        scripts = pathlib.Path(__file__).resolve().parents[1]
        spec = importlib.util.spec_from_file_location('os_owner_package_fixture', scripts / 'package-d09-c01.py')
        package = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(package)
        from release_payload import runtime_sources
        runtime = runtime_sources(scripts.parent)
        with tempfile.TemporaryDirectory() as directory:
            path = pathlib.Path(directory) / 'owner.tar'
            package.package(path)
            with tarfile.open(path) as archive:
                inventory = json.load(archive.extractfile('D09-C01-SOURCE-SHA256.json'))
                for name in ('os_update_plan.py', 'os_update_repository.py', 'os_update_executor.py',
                             'd09_wire.py', 'd09-wire-schema.json'):
                    target = 'usr/libexec/' + name
                    self.assertTrue(target in inventory, f'OS owner dependency missing: {name}')
                    raw = archive.extractfile(target).read()
                    self.assertEqual(raw, (scripts / name).read_bytes())
                    self.assertEqual(hashlib.sha256(raw).hexdigest(), inventory[target])
                    self.assertEqual(runtime['archipelago-runtime/scripts/' + name], raw)

    def test_exact_plan_changes_authenticated_selected_release(self):
        with tempfile.TemporaryDirectory() as directory:
            path = pathlib.Path(directory) / 'plan.json'
            raw = json.dumps(candidate(), indent=2).encode()
            path.write_bytes(raw)
            component = os_component(path, '2.0.1-alpha', 'https://release.invalid')
            self.assertEqual(component['sha256'], hashlib.sha256(raw).hexdigest())
            self.assertEqual(component['size_bytes'], len(raw))
            self.assertEqual(component['download_url'], 'https://release.invalid/v2.0.1-alpha/os-update-plan.json')
            identity = ['2.0.1-alpha', [[component[k] for k in ('name', 'new_version', 'sha256', 'size_bytes')]]]
            old = release_digest(identity)
            # Even whitespace changes are different authenticated input bytes.
            path.write_bytes(raw + b'\n')
            changed = os_component(path, '2.0.1-alpha', 'https://release.invalid')
            identity[1][0] = [changed[k] for k in ('name', 'new_version', 'sha256', 'size_bytes')]
            self.assertNotEqual(old, release_digest(identity))

    def test_helper_invalid_plan_and_duplicate_keys_are_not_release_inputs(self):
        with tempfile.TemporaryDirectory() as directory:
            path = pathlib.Path(directory) / 'plan.json'
            for raw in (b'#!/bin/sh\napt upgrade', b'{}', b'{"version":1,"version":2}'):
                path.write_bytes(raw)
                with self.assertRaises(ValueError):
                    os_component(path, '2.0.1-alpha', 'https://release.invalid')
            path.write_text(json.dumps(candidate()))
            with self.assertRaises(ValueError):
                os_component(path, '2.0.1-alpha', 'http://release.invalid')


if __name__ == '__main__':
    unittest.main()
