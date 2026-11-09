import importlib.util
import os
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import patch

SPEC = importlib.util.spec_from_file_location('migration', Path(__file__).resolve().parents[1] / 'default_login_migration.py')
migration = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(migration)


def hash_password(password, salt):
    return subprocess.run(['openssl', 'passwd', '-6', '-salt', salt, '-stdin'],
                          input=password, capture_output=True, check=True).stdout.strip()


class DefaultLoginMigration(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.old = hash_password(b'archipelago', 'firstsalt')
        cls.other_salt = hash_password(b'archipelago', 'secondsalt')
        cls.chosen = hash_password(b'An owner chosen password', 'thirdsalt')

    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.etc = Path(self.temp.name)
        self.shadow = self.etc / 'shadow'

    def records(self, root, user):
        raw = b'root:' + root + b':20000:0:99999:7:::\narchipelago:' + user + b':20000:0:99999:7:::\nservice:!:20000::::::\n'
        self.shadow.write_bytes(raw)
        self.shadow.chmod(0o640)
        return raw

    def test_locks_both_salts_preserves_records_and_repeated_run(self):
        raw = self.records(self.old, self.other_salt)
        self.assertEqual(migration.migrate(self.etc), ['root', 'archipelago'])
        expected = raw.replace(b'root:$', b'root:!$').replace(b'archipelago:$', b'archipelago:!$')
        self.assertEqual(self.shadow.read_bytes(), expected)
        self.assertEqual(self.shadow.stat().st_mode & 0o777, 0o640)
        self.assertEqual(migration.migrate(self.etc), [])
        self.assertEqual(self.shadow.read_bytes(), expected)

    def test_preserves_owner_password_locked_root_and_other_accounts(self):
        raw = self.records(b'!' + self.old, self.chosen)
        inode = self.shadow.stat().st_ino
        self.assertEqual(migration.migrate(self.etc), [])
        self.assertEqual(self.shadow.read_bytes(), raw)
        self.assertEqual(self.shadow.stat().st_ino, inode)

    def test_busy_password_lock_preserves_concurrent_owner_change(self):
        self.records(self.old, self.old)
        (self.etc / '.pwd.lock').touch(mode=0o600)
        code = 'import fcntl,sys; f=open(sys.argv[1],"w"); fcntl.lockf(f,fcntl.LOCK_EX); print("locked",flush=True); sys.stdin.read()'
        child = subprocess.Popen(['python3', '-c', code, str(self.etc / '.pwd.lock')],
                                 stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)
        try:
            self.assertEqual(child.stdout.readline().strip(), 'locked')
            with self.assertRaises(BlockingIOError):
                migration.migrate(self.etc)
            raw = self.records(self.chosen, self.chosen)
        finally:
            child.communicate('', timeout=5)
        self.assertEqual(migration.migrate(self.etc), [])
        self.assertEqual(self.shadow.read_bytes(), raw)

    def test_refuses_symlinks_and_duplicate_accounts(self):
        raw = self.records(self.old, self.old)
        self.shadow.rename(self.etc / 'real-shadow')
        self.shadow.symlink_to('real-shadow')
        with self.assertRaises(OSError):
            migration.migrate(self.etc)
        self.assertEqual((self.etc / 'real-shadow').read_bytes(), raw)
        self.shadow.unlink()
        self.shadow.write_bytes(raw + raw.splitlines(keepends=True)[0])
        self.shadow.chmod(0o640)
        with self.assertRaises(ValueError):
            migration.migrate(self.etc)

    def test_uncooperative_replacement_is_never_overwritten(self):
        self.records(self.old, self.old)
        replacement = self.etc / 'owner-change'
        replacement.write_bytes(b'root:!:20000:0:99999:7:::\narchipelago:' + self.chosen + b':20000:0:99999:7:::\n')
        replacement.chmod(0o640)
        expected = replacement.read_bytes()
        original = migration.is_image_password
        def compare(value):
            if replacement.exists():
                replacement.replace(self.shadow)
            return original(value)
        with patch.object(migration, 'is_image_password', side_effect=compare):
            with self.assertRaisesRegex(ValueError, 'outside password lock'):
                migration.migrate(self.etc)
        self.assertEqual(self.shadow.read_bytes(), expected)

    def test_failed_commit_preserves_shadow_and_removes_staging(self):
        raw = self.records(self.old, self.old)
        with patch.object(migration.os, 'rename', side_effect=OSError('fixture failure')):
            with self.assertRaises(OSError):
                migration.migrate(self.etc)
        self.assertEqual(self.shadow.read_bytes(), raw)
        self.assertFalse(list(self.etc.glob('.archipelago-shadow-*')))


if __name__ == '__main__':
    unittest.main()
