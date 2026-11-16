"""Render the real login banner in a disposable Linux-style terminal."""
import os
from pathlib import Path
import pty
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[2]


class BannerTests(unittest.TestCase):
    def test_iso_and_ota_banner_are_identical(self):
        builder = (ROOT / 'image-recipe/_archived/build-auto-installer-iso.sh').read_text()
        embedded = builder.split("cat > /mnt/target/etc/profile.d/archipelago.sh <<'PROFILE'\n", 1)[1].split('\nPROFILE', 1)[0]
        self.assertEqual(embedded + '\n', (ROOT / 'scripts/welcome-banner.sh').read_text())

    def test_console_render_uses_ascii_and_installed_owner(self):
        with tempfile.TemporaryDirectory() as directory:
            work = Path(directory)
            commands = {
                'ip': "printf '1.1.1.1 via 192.168.1.1 dev eth0 src 192.168.1.198\\n'",
                'hostname': "printf 'opti\\n'",
                'systemctl': 'exit 0',
                'clear': 'exit 0',
                'cat': "printf 'optiplex\\n'",
            }
            for name, body in commands.items():
                path = work / name
                path.write_text('#!/bin/sh\n' + body + '\n')
                path.chmod(0o755)
            master, slave = pty.openpty()
            try:
                env = dict(os.environ, TERM='linux', LC_ALL='C', PATH=str(work) + ':/usr/bin:/bin')
                env.pop('ARCHIPELAGO_WELCOMED', None)
                result = subprocess.run(['bash', '--noprofile', '--norc', str(ROOT / 'scripts/welcome-banner.sh')], stdin=slave, stdout=subprocess.PIPE, stderr=subprocess.PIPE, env=env, timeout=10)
            finally:
                os.close(master)
                os.close(slave)
            self.assertEqual(result.returncode, 0, result.stderr)
            text = result.stdout.decode('ascii')
            self.assertIn('optiplex@192.168.1.198', text)
            self.assertIn('http://opti.local', text)
            self.assertNotIn('password  archipelago', text)
            self.assertEqual(sum('#' in row for row in text.splitlines()), 5)


if __name__ == '__main__':
    unittest.main()
