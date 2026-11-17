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

    def test_console_render_restores_original_wordmark_and_installed_owner(self):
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
            text = result.stdout.decode('utf-8')
            self.assertIn('optiplex@192.168.1.198', text)
            self.assertIn('http://opti.local', text)
            self.assertNotIn('password  archipelago', text)
            self.assertIn('\x1b%G', text)
            logo = (ROOT / 'image-recipe/branding/isolinux-ascii.txt').read_text().splitlines()[:3]
            for row in logo:
                self.assertIn(row, text)
            self.assertNotIn('#  ##', text)

    def test_installer_animation_does_not_split_utf8_glyphs_in_c_locale(self):
        command = 'source scripts/lib/install-tui.sh; sleep() { :; }; tui_logo_decrypt_reveal; tui_logo_celebrate'
        result = subprocess.run(['bash', '-c', command], cwd=ROOT,
                                env=dict(os.environ, TERM='linux', LC_ALL='C'),
                                capture_output=True, timeout=10)
        self.assertEqual(result.returncode, 0, result.stderr)
        # Strict decoding catches partial multi-byte glyphs during the animation,
        # even if the final frame happens to render correctly.
        text = result.stdout.decode('utf-8')
        self.assertIn('\x1b%G', text)
        for row in (ROOT / 'image-recipe/branding/isolinux-ascii.txt').read_text().splitlines()[:3]:
            self.assertIn(row, text)

    def test_live_profile_and_fallback_keep_original_wordmark(self):
        builder = (ROOT / 'image-recipe/_archived/build-auto-installer-iso.sh').read_text()
        profile = builder.split('cat > /installer/etc/profile.d/z99-archipelago-installer.sh <<PROFILE\n', 1)[1].split('\nPROFILE', 1)[0]
        fallback = builder.split('    tui_enable_progress_spinner\nelse\n', 1)[1].split('\nfi', 1)[0]
        for row in (ROOT / 'image-recipe/branding/isolinux-ascii.txt').read_text().splitlines()[:3]:
            self.assertIn(row, profile)
            self.assertIn(row, fallback)
        self.assertNotIn('#  ##', builder)

    def test_owner_header_uses_original_wordmark(self):
        result = subprocess.run(['bash', '-c', 'source scripts/lib/installer-owner.sh; installer_owner_header'],
                                cwd=ROOT, env=dict(os.environ, TERM='linux', LC_ALL='C'),
                                capture_output=True, timeout=10)
        self.assertEqual(result.returncode, 0, result.stderr)
        text = result.stdout.decode('utf-8')
        self.assertIn('\x1b%G', text)
        for row in (ROOT / 'image-recipe/branding/isolinux-ascii.txt').read_text().splitlines()[:3]:
            self.assertIn(row, text)


if __name__ == '__main__':
    unittest.main()
