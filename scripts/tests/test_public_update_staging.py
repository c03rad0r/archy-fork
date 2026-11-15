"""Root-only staging recovery against disposable files; no service calls.

Run with sudo python3 scripts/tests/test_public_update_staging.py. Ordinary
test discovery reports the root permission boundary as skipped, not passed.
"""
import contextlib
import hashlib
import json
import os
from pathlib import Path
import tempfile
import unittest

SCRIPTS = Path(__file__).resolve().parents[1]


@unittest.skipUnless(os.geteuid() == 0, 'requires root-owned disposable staging')
class CompletedStagingTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)
        self.stage = self.root / 'update-staging'
        self.stage.mkdir(mode=0o700)
        self.tx = self.root / 'transaction'
        self.tx.mkdir(mode=0o700)
        self.ns = {'__name__': 'staging_fixture'}
        for name in ('prepare', 'runtime', 'adopt', 'worker'):
            exec(compile((SCRIPTS / f'public_update_{name}.py').read_text(), name, 'exec'), self.ns)
        rows = []
        for name, data in [('archipelago', b'backend fixture'),
                           ('archipelago-frontend-2.1.23.tar.gz', b'frontend fixture')]:
            path = self.stage / name
            path.write_bytes(data)
            path.chmod(0o600)
            rows.append({'name': name, 'size_bytes': len(data),
                         'sha256': hashlib.sha256(data).hexdigest()})
        self.state = {'phase': 'committed', 'new_version': '2.1.23',
                      'new': {'binary': rows[0]['sha256']}}
        (self.tx / 'signed-manifest.json').write_text(json.dumps({'version': '2.1.23', 'components': rows}))
        self.ns.update(STAGING=self.stage, owner_lock=contextlib.nullcontext,
                       require_legacy_service=lambda: None,
                       current=lambda: (self.tx, self.state),
                       secure_read=lambda path: path.read_bytes())

    def retire(self):
        return self.ns['retire_completed_download_staging']()

    def assert_retained_in_place(self):
        self.assertTrue(self.stage.is_dir())
        self.assertEqual(list(self.root.glob('update-staging-retained-*')), [])

    def test_exact_completed_root_pair_retained_without_permission_changes(self):
        before = {p.name: (p.read_bytes(), p.stat().st_mode, p.stat().st_ino)
                  for p in self.stage.iterdir()}
        inode = self.stage.stat().st_ino
        self.assertEqual(self.retire(), {'retained': True})
        self.assertFalse(self.stage.exists())
        retained, = self.root.glob('update-staging-retained-*')
        self.assertEqual(retained.stat().st_ino, inode)
        self.assertEqual(retained.stat().st_mode & 0o777, 0o700)
        self.assertEqual(before, {p.name: (p.read_bytes(), p.stat().st_mode, p.stat().st_ino)
                                  for p in retained.iterdir()})

    def test_active_or_recovery_transaction_refused_without_stage_change(self):
        for phase in ['queued', 'installing', 'restored', 'aborted']:
            self.state['phase'] = phase
            with self.assertRaises(ValueError):
                self.retire()
            self.assert_retained_in_place()
        self.state.update(phase='committed', recovery_requested=True)
        with self.assertRaises(ValueError):
            self.retire()
        self.assert_retained_in_place()

    def test_corrupt_component_is_not_retired(self):
        (self.stage / 'archipelago').write_bytes(b'wrong fixture!!')
        with self.assertRaises(ValueError):
            self.retire()
        self.assert_retained_in_place()

    def test_extra_or_partial_download_evidence_is_not_retired(self):
        (self.stage / '.download-attempt').write_text('another download')
        with self.assertRaises(ValueError):
            self.retire()
        self.assert_retained_in_place()

    def test_component_symlink_is_not_followed(self):
        component = self.stage / 'archipelago'
        component.rename(self.root / 'other')
        component.symlink_to(self.root / 'other')
        with self.assertRaises(OSError):
            self.retire()
        self.assert_retained_in_place()

    def test_manager_owned_or_nonprivate_staging_is_not_retired(self):
        self.stage.chmod(0o755)
        with self.assertRaises(ValueError):
            self.retire()
        self.assert_retained_in_place()
        self.stage.chmod(0o700)
        os.chown(self.stage, 65534, 65534)
        with self.assertRaises(ValueError):
            self.retire()
        self.assert_retained_in_place()

    def test_protected_runtime_refused_before_stage_change(self):
        def protected():
            raise ValueError('protected runtime')
        self.ns['require_legacy_service'] = protected
        with self.assertRaises(ValueError):
            self.retire()
        self.assert_retained_in_place()

    def test_runtime_backend_mismatch_refused(self):
        self.state['new']['binary'] = '0' * 64
        with self.assertRaises(ValueError):
            self.retire()
        self.assert_retained_in_place()


if __name__ == '__main__':
    unittest.main()
