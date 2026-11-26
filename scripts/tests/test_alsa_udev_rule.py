"""Validate the narrowly pinned Debian alsa-utils rule correction."""
import hashlib
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[2]
RULE = ROOT / 'image-recipe/configs/90-alsa-restore.rules'
VENDOR_SHA = '78db137bced7b3e9ea57659d098f49ee8636e665bb856af929164cbf80b67880'


class AlsaRestoreRuleTests(unittest.TestCase):
    def test_only_missing_target_label_changes_from_pinned_vendor(self):
        fixed = RULE.read_bytes()
        self.assertEqual(fixed.count(b'LABEL="alsa_restore_std"'), 1)
        vendor = fixed.replace(b'LABEL="alsa_restore_std"', b'LABEL="alsa_restore_go"')
        self.assertEqual(hashlib.sha256(vendor).hexdigest(), VENDOR_SHA)
        recipe = (ROOT / 'image-recipe/_archived/build-auto-installer-iso.sh').read_text()
        self.assertIn(VENDOR_SHA + '  /usr/lib/udev/rules.d/90-alsa-restore.rules', recipe)
        self.assertIn('/etc/udev/rules.d/90-alsa-restore.rules', recipe)

    @unittest.skipUnless(shutil.which('udevadm'), 'real udev validator unavailable')
    def test_real_udev_rejects_vendor_and_accepts_corrected_rule(self):
        with tempfile.TemporaryDirectory(prefix='archy-alsa-rule-') as directory:
            vendor = Path(directory) / '90-alsa-restore.rules'
            vendor.write_bytes(RULE.read_bytes().replace(b'LABEL="alsa_restore_std"', b'LABEL="alsa_restore_go"'))
            bad = subprocess.run(['udevadm', 'verify', '--no-style', str(vendor)], capture_output=True, text=True)
            self.assertNotEqual(bad.returncode, 0)
            self.assertIn('has no matching label', bad.stderr)
            good = subprocess.run(['udevadm', 'verify', '--no-style', str(RULE)], capture_output=True, text=True)
            self.assertEqual(good.returncode, 0, good.stderr)
