"""Exercise the actual helper overlay fragments without building or booting ISO."""
import os
from pathlib import Path
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[2]
BUILDER = ROOT / 'image-recipe/_archived/build-auto-installer-iso.sh'


class IsoRecoveryHelpers(unittest.TestCase):
    def test_cached_rootfs_gets_both_current_helpers_at_service_paths(self):
        source = BUILDER.read_text()
        stage = source.split('# Always overlay the current doctor,', 1)[1]
        stage = stage[stage.index('\n') + 1:].split('# Build-source apps', 1)[0]
        install = source.split('# BEGIN DOCTOR OVERLAY\n', 1)[1].split('# END DOCTOR OVERLAY', 1)[0]
        with tempfile.TemporaryDirectory() as scratch:
            root = Path(scratch)
            media = root / 'media/archipelago'
            (media / 'scripts').mkdir(parents=True)
            target = root / 'target'
            (target / 'etc/systemd/system').mkdir(parents=True)
            stale = target / 'opt/archipelago/scripts'
            stale.mkdir(parents=True)
            (stale / 'container-doctor.sh').write_text('obsolete cached doctor')
            (stale / 'ota-crash-guard.sh').write_text('obsolete cached guard')
            env = dict(os.environ, SCRIPT_DIR=str(BUILDER.parent), ARCH_DIR=str(media),
                       BOOT_MEDIA=str(media.parent))
            # Capture service-enable calls; never touch host systemd or run helpers.
            script = 'set -eu\numask 077\nsystemctl() { return 0; }\n' + stage + '\n' + install.replace('/mnt/target', str(target))
            subprocess.run(['bash', '-c', script], env=env, check=True)
            for name in ('container-doctor.sh', 'ota-crash-guard.sh'):
                expected = (ROOT / 'scripts' / name).read_bytes()
                self.assertEqual((media / 'scripts' / name).read_bytes(), expected)
                self.assertEqual((stale / name).read_bytes(), expected)
                self.assertEqual((stale / name).stat().st_mode & 0o777, 0o755)


if __name__ == '__main__':
    unittest.main()
