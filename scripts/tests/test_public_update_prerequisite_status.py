"""Trusted owner status projection only: no package, service or timer mutations."""
import contextlib
import io
import json
from pathlib import Path
import types
import subprocess
import tempfile
import unittest
from unittest.mock import patch

SCRIPTS = Path(__file__).resolve().parents[1]

class StatusProjection(unittest.TestCase):
    def setUp(self):
        self.ns = {'__name__': 'status_fixture'}
        for name in ('prepare', 'runtime', 'adopt', 'worker'):
            exec(compile((SCRIPTS / f'public_update_{name}.py').read_text(), name, 'exec'), self.ns)
        self.state = dict(schema=1, id='a'*32, phase='committed')
        self.ns['current'] = lambda: (None, self.state)
        self.ns['command'] = lambda *a, **k: self.fail('status must not start services')

    def query(self, result=None, error=False):
        def status(owner):
            self.assertIs(owner, self.ns)
            if error: raise ValueError('protected detail must not leak')
            return result
        self.ns['_runtime_prerequisites'] = types.SimpleNamespace(status=status)
        output = io.StringIO()
        with patch.object(self.ns['os'], 'geteuid', return_value=0), patch.object(self.ns['os'], 'umask'), patch.object(self.ns['sys'], 'argv', ['owner', 'status']), contextlib.redirect_stdout(output):
            self.ns['worker_main']()
        return json.loads(output.getvalue())

    def test_standalone_bundle_embeds_same_trusted_helper(self):
        with tempfile.TemporaryDirectory() as directory:
            path=Path(directory)/'owner.py'
            subprocess.run(['python3',str(SCRIPTS/'package-public-update-worker.py'),'--output',str(path)],check=True,capture_output=True)
            namespace={'__name__':'fixture'}
            exec(compile(path.read_text(),str(path),'exec'),namespace)
            self.assertTrue(callable(namespace['_runtime_prerequisites'].status))
            self.assertEqual(namespace['_runtime_prerequisites'].ROOTS,['python3-gi','gir1.2-glib-2.0','ffmpeg','python3-apt'])

    def test_disabled_timer_no_receipt_stays_pending(self):
        result = self.query(dict(required=True, phase='pending', transaction=self.state['id']))
        self.assertEqual(result['phase'], 'committed')
        self.assertEqual(result['runtime_prerequisites']['phase'], 'pending')
        self.assertNotIn('runtime_prerequisites', self.state)

    def test_all_terminal_and_inflight_phases(self):
        for phase in ('applying','complete','blocked','reconciliation-required','waiting-for-commit'):
            result = self.query(dict(required=True, phase=phase, transaction=self.state['id']))
            self.assertEqual(result['runtime_prerequisites']['phase'], 'pending' if phase=='waiting-for-commit' else phase)

    def test_unavailable_query_is_blocked_and_sanitized(self):
        result=self.query(error=True)
        self.assertEqual(result['runtime_prerequisites'], dict(required=True,phase='blocked',transaction=self.state['id']))
        self.assertNotIn('protected detail',json.dumps(result))

    def test_absent_transaction_and_historical_no_bundle(self):
        self.state=None
        self.assertIsNone(self.query(dict(required=False,phase='not-required')))
        self.assertEqual(self.query(error=True)['runtime_prerequisites']['phase'],'blocked')

if __name__ == '__main__': unittest.main()
