#!/usr/bin/python3
import importlib.util
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[2]
spec = importlib.util.spec_from_file_location('shutdown_fixture', ROOT / 'image-recipe/configs/live-shutdown.py')
module = importlib.util.module_from_spec(spec)
spec.loader.exec_module(module)

class LiveShutdownTests(unittest.TestCase):
    def test_exact_engine_dependencies_activate_and_repeat_without_replacement(self):
        with tempfile.TemporaryDirectory() as name:
            base = Path(name); template = base / 'template'; dest = base / 'initramfs'
            module.build(template)
            self.assertEqual((template / 'shutdown').resolve().read_bytes(), module.ENGINE.read_bytes())
            with patch.object(module.os, 'geteuid', return_value=0):
                module.activate(template, dest)
                before = (dest / 'manifest.json').stat().st_ino
                module.activate(template, dest)
            self.assertEqual((dest / 'manifest.json').stat().st_ino, before)
            self.assertTrue((dest / 'etc/initrd-release').is_file())

    def test_changed_dependency_cannot_install_shutdown_entrypoint(self):
        with tempfile.TemporaryDirectory() as name:
            base = Path(name); template = base / 'template'; dest = base / 'initramfs'
            module.build(template)
            (template / 'etc/initrd-release').write_text('changed')
            with patch.object(module.os, 'geteuid', return_value=0), self.assertRaises(ValueError):
                module.activate(template, dest)
            self.assertFalse(dest.exists())

    def test_existing_other_producer_and_symlinks_are_preserved(self):
        with tempfile.TemporaryDirectory() as name:
            base = Path(name); template = base / 'template'; dest = base / 'initramfs'
            module.build(template); dest.mkdir(); (dest / 'other').write_text('retain')
            with patch.object(module.os, 'geteuid', return_value=0), self.assertRaises(ValueError):
                module.activate(template, dest)
            self.assertEqual((dest / 'other').read_text(), 'retain')
            link = base / 'linked'; link.symlink_to(dest)
            with patch.object(module.os, 'geteuid', return_value=0), self.assertRaises(ValueError):
                module.activate(template, link)
            self.assertTrue(link.is_symlink())

    def test_mount_failure_leaves_no_shutdown_entrypoint(self):
        with tempfile.TemporaryDirectory() as name:
            base = Path(name); template = base / 'template'; dest = base / 'initramfs'
            module.build(template)
            with patch.object(module.os, 'geteuid', return_value=0), patch.object(module.subprocess, 'run', side_effect=OSError('mount refused')), self.assertRaises(OSError):
                module.activate(template, dest, executable_ram=True)
            self.assertFalse(dest.exists())
            self.assertEqual(list(base.glob('.archy-exitrd-*')), [])

if __name__ == '__main__': unittest.main()
