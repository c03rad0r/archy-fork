"""Exercise source-update prerequisite admission without package or node mutation."""
import os
from pathlib import Path
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[2]
SOURCE = (ROOT / 'scripts/self-update.sh').read_text()
BLOCK = SOURCE.split('# Native Network Settings and Film need these system runtimes', 1)[1].split('NEW_VERSION=', 1)[0]
BLOCK = '# Native Network Settings and Film need these system runtimes' + BLOCK


class NativeRuntimePrerequisites(unittest.TestCase):
    def test_image_admits_all_native_owners_before_iso_assembly(self):
        recipe = (ROOT / 'image-recipe/_archived/build-auto-installer-iso.sh').read_text()
        self.assertIn('    python3-apt ', recipe)
        self.assertIn("import apt_pkg; from gi.repository import Gio, GLib; assert Gio.DBusProxy and GLib.MainLoop; apt_pkg.init_system()", recipe)
        self.assertIn('/usr/bin/ffprobe -version >/dev/null', recipe)

    def run_case(self, missing='none', apt_status='0', gi_status='0', ffprobe_status='0'):
        with tempfile.TemporaryDirectory(prefix='archy-native-prerequisites-') as name:
            root = Path(name)
            commands = root / 'commands'
            scripts = {
                'dpkg-query': '#!/bin/sh\nif [ "$FIXTURE_MISSING" = all ]; then echo "deinstall ok config-files"; else echo "install ok installed"; fi\n',
                'sudo': '#!/bin/sh\necho "$*" >> "$FIXTURE_COMMANDS"\nexit "$FIXTURE_APT_STATUS"\n',
                'python-runtime': '#!/bin/sh\necho gi >> "$FIXTURE_COMMANDS"\nexit "$FIXTURE_GI_STATUS"\n',
                'ffmpeg-runtime': '#!/bin/sh\necho ffmpeg >> "$FIXTURE_COMMANDS"\nexit 0\n',
                'ffprobe-runtime': '#!/bin/sh\necho ffprobe >> "$FIXTURE_COMMANDS"\nexit "$FIXTURE_FFPROBE_STATUS"\n',
            }
            for filename, body in scripts.items():
                p = root / filename
                p.write_text(body)
                p.chmod(0o700)
            block = BLOCK.replace('/usr/bin/python3', str(root / 'python-runtime')).replace('/usr/bin/ffmpeg', str(root / 'ffmpeg-runtime')).replace('/usr/bin/ffprobe', str(root / 'ffprobe-runtime'))
            result = subprocess.run(['bash', '-c', 'set -euo pipefail\nlog() { :; }; err() { :; }\n' + block + '\necho admitted\n'],
                env=os.environ | {'PATH': str(root) + ':' + os.environ['PATH'],
                    'LOG_FILE': str(root / 'log'), 'FIXTURE_COMMANDS': str(commands),
                    'FIXTURE_MISSING': missing, 'FIXTURE_APT_STATUS': apt_status,
                    'FIXTURE_GI_STATUS': gi_status, 'FIXTURE_FFPROBE_STATUS': ffprobe_status}, text=True, capture_output=True)
            return result, commands.read_text().splitlines() if commands.exists() else []

    def test_installed_dependencies_are_checked_without_apt(self):
        result, commands = self.run_case()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(commands, ['gi', 'ffmpeg', 'ffprobe'])
        self.assertIn('admitted', result.stdout)

    def test_config_files_only_is_not_installed(self):
        result, commands = self.run_case(missing='all')
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(commands, ['apt-get update -qq',
            'apt-get install -y --no-install-recommends python3-gi gir1.2-glib-2.0 ffmpeg python3-apt', 'gi', 'ffmpeg', 'ffprobe'])

    def test_failed_package_transaction_stops_before_runtime_or_replacement(self):
        result, commands = self.run_case(missing='all', apt_status='1')
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(commands, ['apt-get update -qq'])
        self.assertNotIn('admitted', result.stdout)

    def test_broken_gi_runtime_stops_before_replacement(self):
        result, commands = self.run_case(gi_status='1')
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(commands, ['gi'])
        self.assertNotIn('admitted', result.stdout)

    def test_broken_ffprobe_stops_before_replacement(self):
        result, commands = self.run_case(ffprobe_status='1')
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(commands, ['gi', 'ffmpeg', 'ffprobe'])
        self.assertNotIn('admitted', result.stdout)


if __name__ == '__main__':
    unittest.main()
