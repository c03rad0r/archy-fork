"""Real root custody and unprivileged traversal; disposable /run files only."""
import os
from pathlib import Path
import stat
import subprocess
import sys
import tempfile
import unittest

SCRIPTS = Path(__file__).resolve().parents[1]


@unittest.skipUnless(os.geteuid() == 0, 'requires root-owned disposable directories')
class PublicUnitModes(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory(prefix='archy-unit-modes-', dir='/run')
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)
        self.root.chmod(0o755)
        self.ns = {'__name__': 'unit_modes_fixture'}
        for name in ('prepare', 'runtime', 'adopt', 'worker'):
            exec(compile((SCRIPTS / f'public_update_{name}.py').read_text(), name, 'exec'), self.ns)
        self.dropin = self.root / 'archipelago.service.d/70-public-application-update.conf'
        self.boot = self.root / 'basic.target.wants'
        self.ns.update(UNIT_DIR=self.root, DROPIN=self.dropin, OWNER_DROPINS=(self.dropin,),
                       BOOT_WANTS=self.boot)
        self.ns['command'] = lambda *a, **kw: self.fail('fixture must not call services')
        self.state = {'dropin': '[Service]\nEnvironment=FIXTURE=1\n'}
        self.journal = self.root / 'private-journal'
        self.journal.mkdir(mode=0o700)
        (self.journal / 'state.json').write_text('{}')
        (self.journal / 'state.json').chmod(0o600)

    def install(self):
        previous = os.umask(0o077)
        try:
            self.ns['install_owner_dropins'](self.state, reload=False)
        finally:
            os.umask(previous)

    def assert_public(self):
        self.assertEqual(stat.S_IMODE(self.dropin.parent.stat().st_mode), 0o755)
        self.assertEqual(stat.S_IMODE(self.dropin.stat().st_mode), 0o644)
        code = ('import os,pathlib,sys; os.setgroups([]); os.setgid(65534); os.setuid(65534); '
                'p=pathlib.Path(sys.argv[1]); assert p.read_text(); '
                'assert not (p.parent / "50-d09-lifecycle.conf").exists()')
        subprocess.run([sys.executable, '-I', '-c', code, str(self.dropin)], check=True)
        self.assertEqual(stat.S_IMODE(self.journal.stat().st_mode), 0o700)
        self.assertEqual(stat.S_IMODE((self.journal / 'state.json').stat().st_mode), 0o600)

    def test_fresh_directory_is_traversable_under_private_umask(self):
        self.install()
        self.assert_public()

    def test_prior_private_directory_repaired_without_changing_other_files(self):
        self.dropin.parent.mkdir(mode=0o700)
        other = self.dropin.parent / 'operator.conf'
        other.write_text('[Service]\n# retained\n')
        other.chmod(0o600)
        before = (other.read_bytes(), other.stat().st_mode, other.stat().st_ino)
        self.install()
        self.assert_public()
        self.assertEqual(before, (other.read_bytes(), other.stat().st_mode, other.stat().st_ino))

    def test_symlink_directory_refused_without_changing_target(self):
        target = self.root / 'elsewhere'
        target.mkdir(mode=0o700)
        self.dropin.parent.symlink_to(target, target_is_directory=True)
        with self.assertRaises((ValueError, OSError)):
            self.install()
        self.assertEqual(stat.S_IMODE(target.stat().st_mode), 0o700)
        self.assertEqual(list(target.iterdir()), [])

    def test_mutable_or_nonroot_directory_refused(self):
        self.dropin.parent.mkdir(mode=0o755)
        for owner, mode in [(0, 0o777), (65534, 0o755)]:
            os.chown(self.dropin.parent, owner, 0)
            self.dropin.parent.chmod(mode)
            with self.assertRaises(ValueError):
                self.install()
            self.assertFalse(self.dropin.exists())
        os.chown(self.dropin.parent, 0, 0)

    def test_foreign_owned_dropin_refused_before_permission_change(self):
        self.dropin.parent.mkdir(mode=0o700)
        self.dropin.write_text('foreign content')
        self.dropin.chmod(0o644)
        with self.assertRaisesRegex(ValueError, 'foreign public-update'):
            self.install()
        self.assertEqual(stat.S_IMODE(self.dropin.parent.stat().st_mode), 0o700)
        self.assertEqual(self.dropin.read_text(), 'foreign content')

    def test_boot_wants_public_but_journal_stays_private(self):
        previous = os.umask(0o077)
        try:
            self.ns['retain_boot_recovery']('fixture-recovery.service')
        finally:
            os.umask(previous)
        self.assertEqual(stat.S_IMODE(self.boot.stat().st_mode), 0o755)
        self.assertEqual(stat.S_IMODE(self.journal.stat().st_mode), 0o700)

    def test_private_directory_cannot_be_passed_to_public_mode_helper(self):
        with self.assertRaisesRegex(ValueError, 'unexpected public unit directory'):
            self.ns['public_unit_directory'](self.journal)
        self.assertEqual(stat.S_IMODE(self.journal.stat().st_mode), 0o700)

    def test_repeated_install_preserves_the_public_mode(self):
        self.install()
        self.install()
        self.assert_public()


if __name__ == '__main__':
    unittest.main()
