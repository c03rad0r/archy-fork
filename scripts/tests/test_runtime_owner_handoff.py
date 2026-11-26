"""Exercise the commit/owner handoff using actual advisory lock contention."""
import contextlib
import fcntl
import sys
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import runtime_prerequisites as prerequisites


class RuntimeOwnerHandoff(unittest.TestCase):
    def test_waits_for_commit_and_release_of_the_same_lock(self):
        state = dict(id='transaction', phase='installing')
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / 'lock'
            with path.open('w') as applying:
                fcntl.flock(applying, fcntl.LOCK_EX)
                @contextlib.contextmanager
                def owner_lock():
                    with path.open('r+') as waiter:
                        fcntl.flock(waiter, fcntl.LOCK_EX | fcntl.LOCK_NB)
                        yield
                owner = {'current': lambda: (None, state), 'owner_lock': owner_lock}
                def progress(_):
                    if state['phase'] == 'installing':
                        state['phase'] = 'committed'
                    else:
                        fcntl.flock(applying, fcntl.LOCK_UN)
                with patch.object(prerequisites.time, 'sleep', side_effect=progress) as wait:
                    with prerequisites.committed_owner_lock(owner, 'transaction'):
                        with self.assertRaises(BlockingIOError):
                            fcntl.flock(applying, fcntl.LOCK_EX | fcntl.LOCK_NB)
                    self.assertEqual(wait.call_count, 2)
                    fcntl.flock(applying, fcntl.LOCK_EX | fcntl.LOCK_NB)

    def test_deadline_and_unrelated_transactions_fail_before_package_work(self):
        state = dict(id='transaction', phase='verifying')
        owner = {'current': lambda: (None, state)}
        with self.assertRaisesRegex(ValueError, 'timed out'):
            with prerequisites.committed_owner_lock(owner, 'transaction', timeout=0):
                self.fail('acquired before commit')
        with self.assertRaisesRegex(ValueError, 'replaced'):
            with prerequisites.committed_owner_lock(owner, 'another'):
                self.fail('acquired for another transaction')

    def test_package_errors_after_acquisition_are_never_retried(self):
        owner = {'current': lambda: (None, dict(id='transaction', phase='committed')),
                 'owner_lock': contextlib.nullcontext}
        with patch.object(prerequisites.time, 'sleep') as wait:
            with self.assertRaisesRegex(BlockingIOError, 'package lock'):
                with prerequisites.committed_owner_lock(owner, 'transaction'):
                    raise BlockingIOError('package lock')
            wait.assert_not_called()


if __name__ == '__main__':
    unittest.main()
