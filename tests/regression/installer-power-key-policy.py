#!/usr/bin/env python3
"""Execute the actual generated installer policy with detection fixtures."""
from pathlib import Path
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[2]
RECIPE = ROOT / 'image-recipe/_archived/build-auto-installer-iso.sh'
BLOCK = RECIPE.read_text().split('# BEGIN installer power-key policy\n', 1)[1].split('# END installer power-key policy', 1)[0]


class InstallerPowerPolicyTests(unittest.TestCase):
    def exercise(self, result):
        with tempfile.TemporaryDirectory(prefix='archy-power-policy-') as directory:
            root = Path(directory)
            binary = root / 'bin'
            binary.mkdir()
            (binary / 'cat').symlink_to('/usr/bin/cat')
            if result is not None:
                detector = binary / 'systemd-detect-virt'
                detector.write_text('#!/bin/sh\n[ "$*" = "--vm --quiet" ] || exit 99\nexit ' + str(result) + '\n')
                detector.chmod(0o755)
            target = root / 'target'
            (target / 'etc/systemd/logind.conf.d').mkdir(parents=True)
            script = BLOCK.replace('/mnt/target', str(target))
            completed = subprocess.run(['/bin/bash', '-euc', script], env={'PATH': str(binary)}, capture_output=True, text=True)
            self.assertEqual(completed.returncode, 0, completed.stderr)
            return (target / 'etc/systemd/logind.conf.d/power-key.conf').read_text()

    def test_vm_honors_hypervisor_acpi_shutdown(self):
        self.assertEqual(self.exercise(0), '[Login]\nHandlePowerKey=poweroff\nHandlePowerKeyLongPress=poweroff\n')

    def test_physical_keeps_accidental_press_protection(self):
        self.assertEqual(self.exercise(1), '[Login]\nHandlePowerKey=ignore\nHandlePowerKeyLongPress=poweroff\n')

    def test_detection_error_does_not_disable_physical_protection(self):
        self.assertIn('HandlePowerKey=ignore\n', self.exercise(2))

    def test_missing_detector_is_conservative(self):
        self.assertIn('HandlePowerKey=ignore\n', self.exercise(None))


if __name__ == '__main__':
    unittest.main()
