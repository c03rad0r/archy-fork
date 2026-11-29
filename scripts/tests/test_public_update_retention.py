"""Retention filesystem tests: every path is disposable; no host service calls."""
import hashlib
import json
import os
from pathlib import Path
import shutil
import tempfile
import unittest
from contextlib import nullcontext, redirect_stdout
from io import StringIO
from unittest.mock import patch
from types import SimpleNamespace

SCRIPTS = Path(__file__).resolve().parents[1]


class Retention(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)
        self.ns = {'__name__': 'retention_fixture'}
        for name in ('public_update_prepare.py', 'public_update_runtime.py', 'public_update_worker.py'):
            exec(compile((SCRIPTS / name).read_text(), name, 'exec'), self.ns)
        self.ns['trusted_open'] = lambda p, directory=False: os.open(p, os.O_RDONLY | os.O_NOFOLLOW | (os.O_DIRECTORY if directory else 0))
        self.ns['command'] = lambda *a, **kw: self.fail('retention must not operate host services')
        self.transactions = self.root / 'transactions'
        self.transactions.mkdir()
        self.ns['TRANSACTIONS'] = self.transactions
        self.ns['SNAPSHOTS'] = self.root / 'snapshots'
        self.ns['SNAPSHOTS'].mkdir()
        self.ns['BINARY'] = self.root / 'installed-binary'
        self.ns['FRONTEND'] = self.root / 'installed-frontend'
        self.ns['RUNTIME_OBJECTS'] = {}

    def transaction(self, number, phase='committed', previous=None):
        tx = self.transactions / f'{number:032x}'
        tx.mkdir()
        state = dict(schema=1, id=tx.name, phase=phase, old_version='2.1.25', new_version='2.1.26', previous_id=previous)
        for label in ('old', 'new'):
            binary = tx / (label + '-binary')
            binary.write_text(f'{number} {label} binary')
            binary.chmod(0o555)
            frontend = tx / (label + '-frontend')
            frontend.mkdir()
            (frontend / 'index.html').write_text(f'{number} {label} frontend')
            state[label] = self.ns['pair_identity'](binary, frontend)
        archive = tx / 'archipelago-frontend-2.1.26.tar.gz'
        archive.write_bytes(b'archive')
        (tx / 'signed-manifest.json').write_text(json.dumps({'components': [{'name': 'archipelago', 'sha256': state['new']['binary']}, {'name': archive.name, 'sha256': hashlib.sha256(b'archive').hexdigest()}]}))
        (tx / 'state.json').write_text(json.dumps(state))
        return tx, state

    def select(self, tx, state):
        (self.transactions / 'current').write_text(tx.name)
        shutil.copy2(tx / 'new-binary', self.ns['BINARY'])
        shutil.copytree(tx / 'new-frontend', self.ns['FRONTEND'])

    def test_repeated_success_keeps_only_current_rollback_payloads(self):
        old, prior = self.transaction(1)
        current, state = self.transaction(2, previous=old.name)
        self.select(current, state)
        self.ns['automatic_retention']()
        self.assertFalse((old / 'old-binary').exists())
        self.assertFalse((old / 'new-frontend').exists())
        self.assertTrue((old / 'state.json').exists())
        self.assertTrue((old / 'signed-manifest.json').exists())
        self.ns['check_preimages'](current, state)
        self.ns['automatic_retention']()  # idempotent without rehashing retired data

    def test_failed_transaction_and_its_predecessor_are_preserved(self):
        old, _ = self.transaction(1)
        failed, _ = self.transaction(2, 'restored', old.name)
        current, state = self.transaction(3)
        self.select(current, state)
        self.ns['automatic_retention']()
        self.assertTrue((old / 'old-binary').exists())
        self.assertTrue((failed / 'new-frontend').exists())

    def test_pending_current_never_prunes(self):
        old, _ = self.transaction(1)
        current, state = self.transaction(2, 'verifying', old.name)
        self.select(current, state)
        self.ns['automatic_retention']()
        self.assertTrue((old / 'new-binary').exists())

    def test_foreign_live_edit_preserves_every_backup(self):
        old, _ = self.transaction(1)
        current, state = self.transaction(2)
        self.select(current, state)
        (self.ns['FRONTEND'] / 'index.html').write_text('operator edit')
        with self.assertRaisesRegex(ValueError, 'live runtime differs'):
            self.ns['automatic_retention']()
        self.assertTrue((old / 'old-binary').exists())

    def test_interrupted_retirement_resumes_only_pinned_payloads(self):
        tx, state = self.transaction(1)
        remove = self.ns['retention_remove']
        calls = []
        def interrupt(path, identity):
            if calls:
                raise RuntimeError('simulated interruption')
            remove(path, identity)
            calls.append(path)
        self.ns['retention_remove'] = interrupt
        with self.assertRaisesRegex(RuntimeError, 'simulated'):
            self.ns['retire_payloads'](tx, state)
        self.ns['retention_remove'] = remove
        self.ns['retire_payloads'](tx, state)
        self.assertFalse((tx / 'new-binary').exists())
        self.assertTrue((tx / 'state.json').exists())

    def test_obsolete_snapshots_removed_but_current_snapshot_kept(self):
        old, old_state = self.transaction(1)
        current, state = self.transaction(2)
        (self.ns['SNAPSHOTS'] / '.prepare.lock').touch()
        for tx, value in ((old, old_state), (current, state)):
            value['release'] = hashlib.sha256(tx.name.encode()).hexdigest()
            (tx / 'state.json').write_text(json.dumps(value))
            snapshot = self.ns['SNAPSHOTS'] / value['release']
            snapshot.mkdir()
            shutil.copy2(tx / 'new-binary', snapshot / 'archipelago')
            shutil.copy2(tx / 'archipelago-frontend-2.1.26.tar.gz', snapshot / 'archipelago-frontend-2.1.26.tar.gz')
            shutil.copy2(tx / 'signed-manifest.json', snapshot / 'signed-manifest.json')
        self.select(current, state)
        self.ns['automatic_retention']()
        self.assertFalse((self.ns['SNAPSHOTS'] / old_state['release']).exists())
        self.assertTrue((self.ns['SNAPSHOTS'] / state['release']).exists())

    def test_quota_refuses_growth_without_removing_failed_evidence(self):
        failed, _ = self.transaction(1, 'restored')
        self.ns['MAX_RETAINED_UPDATE_BYTES'] = 1
        with self.assertRaisesRegex(ValueError, 'budget reached'):
            self.ns['require_retention_budget'](1)
        self.assertTrue((failed / 'old-binary').exists())

    def test_submit_reports_the_exact_release_when_the_budget_refuses(self):
        identity = 'a' * 64
        self.ns['BUNDLE'] = 'fixture'
        self.ns['MAX_RETAINED_UPDATE_BYTES'] = 0
        self.ns['submit'] = lambda *args: self.ns['require_retention_budget'](1)
        output = StringIO()
        with patch('sys.argv', ['owner', 'submit', identity]), patch('os.geteuid', return_value=0), patch('os.umask'), redirect_stdout(output):
            with self.assertRaises(SystemExit) as stopped:
                self.ns['worker_main']()
        self.assertEqual(stopped.exception.code, 1)
        self.assertEqual(json.loads(output.getvalue()), {
            'schema': 1, 'release': identity, 'refusal': 'recovery-storage-limit',
        })

    def test_unreferenced_partial_history_disables_pruning_but_not_budget(self):
        old, _ = self.transaction(1)
        partial, _ = self.transaction(2)
        (partial / 'state.json').unlink()
        current, state = self.transaction(3, previous=old.name)
        self.select(current, state)
        self.ns['require_legacy_service'] = lambda: None
        self.ns['owner_lock'] = nullcontext
        def inventory():
            return {p.relative_to(self.root): p.read_bytes() for p in self.root.rglob('*') if p.is_file()}
        before = inventory()
        self.ns['check_download_budget'](1024)
        self.assertEqual(inventory(), before)
        self.ns['MAX_RETAINED_UPDATE_BYTES'] = self.ns['retained_update_bytes']()
        with self.assertRaisesRegex(ValueError, 'budget reached'):
            self.ns['check_download_budget'](1024)
        self.assertEqual(inventory(), before)

    def test_two_manifest_only_orphans_retain_rollback_history(self):
        # Historical physical installs can leave several manifest-only attempts.
        for number in (1, 2):
            partial = self.transactions / f'{number:032x}'
            partial.mkdir()
            for name in ('signed-manifest.json', 'previous-signed-manifest.json'):
                (partial / name).write_text('preserved historical manifest')
        prior, _ = self.transaction(3)
        current, state = self.transaction(4, previous=prior.name)
        self.select(current, state)
        self.ns['require_legacy_service'] = lambda: None
        self.ns['owner_lock'] = nullcontext
        self.ns['check_download_budget'](1024)
        self.ns['check_preimages'](current, state)
        self.assertTrue((prior / 'old-binary').is_file())
        self.assertFalse((current / 'retention-complete.json').exists())
        for number in (1, 2):
            partial = self.transactions / f'{number:032x}'
            self.assertEqual(sorted(p.name for p in partial.iterdir()),
                             ['previous-signed-manifest.json', 'signed-manifest.json'])
            for manifest in partial.iterdir():
                self.assertEqual(manifest.read_text(), 'preserved historical manifest')

    def test_missing_previous_or_current_state_refuses_admission(self):
        old, _ = self.transaction(1)
        current, state = self.transaction(2, previous=old.name)
        self.select(current, state)
        (old / 'state.json').unlink()
        with self.assertRaisesRegex(ValueError, 'referenced transaction state missing'):
            self.ns['automatic_retention']()
        (current / 'state.json').unlink()
        with self.assertRaises(FileNotFoundError):
            self.ns['automatic_retention']()

    def test_partial_history_does_not_hide_an_invalid_journal(self):
        partial, _ = self.transaction(1)
        (partial / 'state.json').unlink()
        invalid, _ = self.transaction(2)
        current, state = self.transaction(3)
        self.select(current, state)
        journal = invalid / 'state.json'
        journal.write_text('{}')
        with self.assertRaisesRegex(ValueError, 'invalid transaction state'):
            self.ns['automatic_retention']()
        journal.unlink()
        journal.symlink_to('missing')
        with self.assertRaises(OSError):
            self.ns['automatic_retention']()
        self.assertTrue((invalid / 'old-binary').exists())

    def test_download_budget_prunes_verified_history_before_admission(self):
        old, _ = self.transaction(1)
        current, state = self.transaction(2)
        self.select(current, state)
        self.ns['require_legacy_service'] = lambda: None
        self.ns['owner_lock'] = nullcontext
        self.ns['check_download_budget'](1024)
        self.assertFalse((old / 'new-binary').exists())
        self.ns['check_preimages'](current, state)

    def test_download_budget_refuses_low_space_and_keeps_rollback(self):
        current, state = self.transaction(1)
        self.select(current, state)
        self.ns['require_legacy_service'] = lambda: None
        self.ns['owner_lock'] = nullcontext
        with patch('os.statvfs', return_value=SimpleNamespace(f_bavail=0, f_frsize=4096)):
            with self.assertRaisesRegex(ValueError, 'insufficient update space'):
                self.ns['check_download_budget'](1024)
        self.ns['check_preimages'](current, state)

    def test_download_budget_rejects_oversized_input_before_cleanup(self):
        old, _ = self.transaction(1)
        self.ns['require_legacy_service'] = lambda: None
        with self.assertRaisesRegex(ValueError, 'exceeds'):
            self.ns['check_download_budget'](self.ns['MAX_RETAINED_UPDATE_BYTES'] + 1)
        self.assertTrue((old / 'new-binary').exists())

    def test_recorded_retired_copy_removed_only_after_success(self):
        current, state = self.transaction(1)
        self.select(current, state)
        retained = self.root / ('.public-retired-' + 'a' * 32)
        self.ns['record_retired_object'](current, self.ns['FRONTEND'], retained)
        self.ns['FRONTEND'].rename(retained)
        shutil.copytree(current / 'new-frontend', self.ns['FRONTEND'])
        self.ns['automatic_retention']()
        self.assertFalse(retained.exists())
        self.ns['check_preimages'](current, state)

    def test_changed_retired_copy_is_never_removed(self):
        current, state = self.transaction(1)
        self.select(current, state)
        retained = self.root / ('.public-retired-' + 'a' * 32)
        self.ns['record_retired_object'](current, self.ns['FRONTEND'], retained)
        self.ns['FRONTEND'].rename(retained)
        shutil.copytree(current / 'new-frontend', self.ns['FRONTEND'])
        (retained / 'index.html').write_text('new operator work')
        with self.assertRaisesRegex(ValueError, 'retired object changed'):
            self.ns['automatic_retention']()
        self.assertEqual((retained / 'index.html').read_text(), 'new operator work')

    def test_symlink_candidate_is_preserved_without_following_it(self):
        tx, state = self.transaction(1)
        victim = self.root / 'wallet'
        victim.write_text('preserve me')
        (tx / 'old-binary').unlink()
        (tx / 'old-binary').symlink_to(victim)
        with self.assertRaises(ValueError):
            self.ns['retire_payloads'](tx, state)
        self.assertEqual(victim.read_text(), 'preserve me')
        self.assertTrue((tx / 'new-binary').exists())


if __name__ == '__main__':
    unittest.main()
