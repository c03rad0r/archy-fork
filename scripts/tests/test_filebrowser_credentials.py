import importlib.util
from pathlib import Path
import json
import os
import tempfile
import unittest
from unittest.mock import patch
import subprocess

spec = importlib.util.spec_from_file_location('filebrowser_credentials', Path(__file__).resolve().parents[1] / 'filebrowser-credentials.py')
module = importlib.util.module_from_spec(spec)
spec.loader.exec_module(module)


class CredentialTests(unittest.TestCase):
    def test_record_validation_rejects_defaults_and_malformed_credentials(self):
        valid = {'schema': 1, 'username': 'archy-' + 'a' * 32, 'password': 'b' * 64}
        self.assertEqual(module.credentials(valid), valid)
        self.assertEqual(module.credentials({**valid, 'username': 'archy'})['username'], 'archy')
        for values in [{**valid, 'username': 'admin'}, {**valid, 'password': 'admin'}, {**valid, 'schema': 2}, {**valid, 'password': 'x' * 64}, None]:
            with self.assertRaises(module.ProvisionError):
                module.credentials(values)

    def test_atomic_secret_is_private_and_refuses_symlinks(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / 'credential.json'
            module.atomic_json(path, {'value': 'test'})
            self.assertEqual(path.stat().st_mode & 0o777, 0o600)
            self.assertEqual(json.loads(path.read_text()), {'value': 'test'})
            target = Path(tmp) / 'target'
            target.write_text('preserved')
            path.unlink()
            path.symlink_to(target)
            with self.assertRaises(module.ProvisionError):
                module.atomic_json(path, {})
            self.assertEqual(target.read_text(), 'preserved')

    def test_database_selection_preserves_legacy_and_configured_locations(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            self.assertEqual(module.database_path(root), '/data/filebrowser.db')
            (root / 'database.db').touch()
            self.assertEqual(module.database_path(root), '/data/database.db')
            (root / 'filebrowser.db').touch()
            with self.assertRaises(module.ProvisionError):
                module.database_path(root)
            (root / '.filebrowser.json').write_text(json.dumps({'database': '/data/database.db'}))
            self.assertEqual(module.database_path(root), '/data/database.db')

    def test_database_paths_fail_closed_on_traversal_or_symlinks(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            for database in ['/data/../outside.db', '/outside.db', None, '/data/a.db\n--flag']:
                (root / '.filebrowser.json').write_text(json.dumps({'database': database}))
                with self.assertRaises(module.ProvisionError):
                    module.database_path(root)
            (root / '.filebrowser.json').write_text(json.dumps({'database': '/data/filebrowser.db'}))
            (root / 'filebrowser.db').symlink_to(root / 'elsewhere')
            with self.assertRaises(module.ProvisionError):
                module.database_path(root)


class ProvisionLifecycleTests(unittest.TestCase):
    command = ['podman', 'run', '--rm', '--name', 'credential_fixture',
               '--network', 'none', '--env', 'FB_CLOUD_PASSWORD', 'pinned-image']

    def test_cold_initialization_does_not_consume_credential_budget(self):
        elapsed = []
        def runtime(argv, **kwargs):
            duration = {'create': 13, 'init': 75, 'start': 6}.get(argv[1], 0)
            elapsed.append(duration)
            self.assertLess(duration, kwargs['timeout'])
            if argv[1] == 'create':
                self.assertEqual(kwargs['env']['FB_CLOUD_PASSWORD'], 'private-test-value')
            else:
                self.assertNotIn('env', kwargs)
            return subprocess.CompletedProcess(argv, 0, b'DEFAULT_ADMIN_ROTATED' if argv[1] == 'start' else b'', b'')
        with patch.object(module.subprocess, 'run', side_effect=runtime) as run:
            result = module.run_provisioner(self.command, {'FB_CLOUD_PASSWORD': 'private-test-value'})
        self.assertGreater(sum(elapsed), 90)
        self.assertEqual(result.stdout, b'DEFAULT_ADMIN_ROTATED')
        self.assertEqual([c.args[0][1] for c in run.call_args_list], ['create', 'init', 'start', 'stop', 'rm'])
        self.assertTrue(all('--force' not in c.args[0] for c in run.call_args_list))

    def test_failed_initialization_never_starts_credential_transaction(self):
        def runtime(argv, **kwargs):
            return subprocess.CompletedProcess(argv, 1 if argv[1] == 'init' else 0, b'private-secret', b'private-secret')
        with patch.object(module.subprocess, 'run', side_effect=runtime) as run:
            with self.assertRaises(module.ProvisionError) as error:
                module.run_provisioner(self.command, {})
        self.assertNotIn('private-secret', str(error.exception))
        self.assertNotIn('start', [c.args[0][1] for c in run.call_args_list])

    def test_each_timeout_is_fail_closed_and_cleanup_is_bounded(self):
        for phase in ['create', 'init', 'start']:
            with self.subTest(phase=phase):
                def runtime(argv, **kwargs):
                    if argv[1] == phase:
                        raise subprocess.TimeoutExpired(['private-secret'], kwargs['timeout'])
                    return subprocess.CompletedProcess(argv, 0, b'', b'')
                with patch.object(module.subprocess, 'run', side_effect=runtime) as run:
                    with self.assertRaises(module.ProvisionError) as error:
                        module.run_provisioner(self.command, {})
                self.assertNotIn('private-secret', str(error.exception))
                self.assertEqual([c.args[0][1] for c in run.call_args_list][-2:], ['stop', 'rm'])
                self.assertTrue(all(c.kwargs.get('timeout', 0) > 0 for c in run.call_args_list))

    def test_cleanup_timeout_preserves_container_without_force_removal(self):
        def runtime(argv, **kwargs):
            if argv[1] == 'stop':
                raise subprocess.TimeoutExpired(argv, kwargs['timeout'])
            return subprocess.CompletedProcess(argv, 0, b'', b'')
        with patch.object(module.subprocess, 'run', side_effect=runtime) as run:
            with self.assertRaisesRegex(module.ProvisionError, 'preserve container'):
                module.run_provisioner(self.command, {})
        self.assertNotIn('rm', [c.args[0][1] for c in run.call_args_list])

    def test_docker_path_does_not_invoke_podman_only_init(self):
        with patch.object(module.subprocess, 'run', return_value=subprocess.CompletedProcess([], 0, b'', b'')) as run:
            module.run_provisioner(['docker', *self.command[1:]], {})
        self.assertEqual([c.args[0][1] for c in run.call_args_list], ['create', 'start', 'stop', 'rm'])


if __name__ == '__main__':
    unittest.main()
