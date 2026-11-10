#!/usr/bin/env python3
"""Offline provisioning and real isolated nft policy regression checks."""
import importlib.util
import json
import os
from pathlib import Path
import re
import subprocess
import tempfile
import unittest

HERE = Path(__file__).resolve().parent
spec = importlib.util.spec_from_file_location('provision', HERE / 'provision.py')
p = importlib.util.module_from_spec(spec)
spec.loader.exec_module(p)

class ProvisionTests(unittest.TestCase):
    def setUp(self):
        previous_umask = os.umask(0o022)
        self.addCleanup(os.umask, previous_umask)
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)
        for name, data in {'etc/os-release': 'ID=debian\nVERSION_CODENAME=trixie\n',
                           'usr/share/keyrings/debian-archive-keyring.gpg': 'fixture',
                           'etc/apt/sources.list.d/archipelago-build.sources': p.BUILD_MARKER.decode() + 'fixture\n'}.items():
            dest = self.root / name
            dest.parent.mkdir(parents=True, exist_ok=True)
            dest.write_text(data)

    def test_idempotent_and_runtime_authority(self):
        first = p.provision(self.root, HERE)
        self.assertEqual(first, p.provision(self.root, HERE))
        self.assertFalse((self.root / 'etc/apt/sources.list.d/archipelago-build.sources').exists())
        for name in p.MASKED:
            self.assertEqual(os.readlink(self.root / 'etc/systemd/system' / name), '/dev/null')
        self.assertEqual(first['review_cadence'], 'not-appointed')

    def test_live_root_refused(self):
        with self.assertRaises(ValueError): p.provision(Path('/'), HERE)

    def test_foreign_sources_preserved_before_writes(self):
        source = self.root / 'etc/apt/sources.list.d/operator.list'
        source.write_text('deb https://example.invalid stable main\n')
        with self.assertRaises(ValueError): p.provision(self.root, HERE)
        self.assertFalse((self.root / 'etc/archipelago').exists())
        self.assertIn('example.invalid', source.read_text())

    def test_symlink_destination_refused(self):
        (self.root / 'etc/archipelago').symlink_to(self.root / 'etc')
        with self.assertRaises(ValueError): p.provision(self.root, HERE)
        self.assertFalse((self.root / 'etc/host-firewall.nft').exists())

    def test_foreign_mask_preserved(self):
        mask = self.root / 'etc/systemd/system/apt-daily.timer'
        mask.parent.mkdir(parents=True)
        mask.symlink_to('/operator/unit')
        with self.assertRaises(ValueError): p.provision(self.root, HERE)
        self.assertEqual(os.readlink(mask), '/operator/unit')
        self.assertFalse((self.root / 'etc/archipelago').exists())

    def test_catalog_inventory(self):
        source = (HERE.parents[1] / 'core/archipelago/src/fips/app_ports.rs').read_text()
        ports = list(map(int, re.findall(r'^\s+(\d+),$', source, re.M)))
        self.assertEqual(ports, json.loads((HERE / 'app-ports.json').read_text()))

if __name__ == '__main__': unittest.main()
