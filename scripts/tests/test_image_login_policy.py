"""Candidate login-policy fixtures; never read live account databases."""
import importlib.util
from pathlib import Path
import tempfile
import unittest

spec = importlib.util.spec_from_file_location('login_policy', Path(__file__).parents[1] / 'check-image-login-policy.py')
policy = importlib.util.module_from_spec(spec)
spec.loader.exec_module(policy)
SSH = 'passwordauthentication no\nkbdinteractiveauthentication no\npermitrootlogin no\n'


class ImageLoginPolicyTests(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.root = Path(self.tmp.name)
        (self.root / 'etc/sudoers.d').mkdir(parents=True)
        (self.root / 'etc/shadow').write_text('root:!:0:0:99999:7:::\narchipelago:!:0:0:99999:7:::\n')
        (self.root / 'etc/sudoers').write_text('root ALL=(ALL:ALL) ALL\n')

    def test_locked_image_without_password_ssh_or_blanket_sudo(self):
        policy.validate(self.root, SSH)

    def test_unlocked_image_or_missing_account_refuses(self):
        for shadow in ['root:hash:0\narchipelago:!:0\n', 'root:!:0\n', 'root:!:0\narchipelago::0\n']:
            (self.root / 'etc/shadow').write_text(shadow)
            with self.assertRaises(ValueError):
                policy.validate(self.root, SSH)

    def test_effective_ssh_and_sudo_regressions_refuse(self):
        for field in ('passwordauthentication', 'kbdinteractiveauthentication', 'permitrootlogin'):
            with self.assertRaises(ValueError):
                policy.validate(self.root, SSH.replace(field + ' no', field + ' yes'))
        (self.root / 'etc/sudoers.d/archipelago').write_text('archipelago ALL=(ALL) NOPASSWD:ALL\n')
        with self.assertRaises(ValueError):
            policy.validate(self.root, SSH)

    def test_active_builder_and_installer_do_not_reintroduce_known_defaults(self):
        root = Path(__file__).resolve().parents[2]
        builder = (root / 'image-recipe/_archived/build-auto-installer-iso.sh').read_text()
        installer = (root / 'image-recipe/archipelago-scripts/install-to-disk.sh').read_text()
        for source in (builder, installer):
            self.assertNotIn('PasswordAuthentication yes', source)
            self.assertNotIn('NOPASSWD:ALL', source)
            self.assertNotIn('Password: archipelago', source)
            self.assertIn('passwd --lock root', source)
            self.assertIn('PasswordAuthentication no', source)


if __name__ == '__main__':
    unittest.main()
