"""Architecture admission must precede mutation, even for correctly hashed bytes."""
import hashlib
import importlib.util
import os
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import patch
from elf_fixture import elf_fixture

SCRIPTS = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(SCRIPTS))
import d09_store
import d09_worker
import public_update_prepare as prepare


class ArchitectureAdmission(unittest.TestCase):
    def test_manifest_matrix_and_legacy_x86_only(self):
        for target in ('x86_64', 'aarch64'):
            for offered in ('x86_64', 'aarch64', 'amd64', 'arm64', 'arm', None, True, []):
                if offered == target:
                    prepare.validate_manifest_architecture({'architecture': offered}, target)
                else:
                    with self.assertRaises(ValueError):
                        prepare.validate_manifest_architecture({'architecture': offered}, target)
            if target == 'x86_64':
                prepare.validate_manifest_architecture({}, target)
            else:
                with self.assertRaises(ValueError):
                    prepare.validate_manifest_architecture({}, target)
        with self.assertRaises(ValueError):
            prepare.validate_manifest_architecture({'architecture': 'arm'}, 'arm')

    def test_public_and_protected_owners_agree_on_elf_machine_and_shape(self):
        with tempfile.TemporaryFile() as stream:
            for target in ('x86_64', 'aarch64'):
                original = elf_fixture(target)
                cases = [original[:size] for size in range(64)]
                for offset in (0, 4, 5, 6, 16, 18, 20, 52):
                    corrupt = bytearray(original); corrupt[offset] ^= 0xff; cases.append(bytes(corrupt))
                cases.append(elf_fixture('aarch64' if target == 'x86_64' else 'x86_64'))
                for validator in (prepare.validate_backend_fd, d09_store.validate_backend_fd):
                    stream.seek(0); stream.truncate(); stream.write(original); stream.flush()
                    validator(stream.fileno(), target)
                    for raw in cases:
                        stream.seek(0); stream.truncate(); stream.write(raw); stream.flush()
                        with self.assertRaises(ValueError):
                            validator(stream.fileno(), target)

    def test_correctly_hashed_wrong_arch_backend_never_becomes_snapshot(self):
        other = 'aarch64' if os.uname().machine == 'x86_64' else 'x86_64'
        raw = elf_fixture(other)
        component = dict(name='archipelago', size_bytes=len(raw), sha256=hashlib.sha256(raw).hexdigest())
        with tempfile.TemporaryDirectory() as name:
            root = Path(name); (root / 'archipelago').write_bytes(raw)
            fd = os.open(root, os.O_RDONLY | os.O_DIRECTORY)
            try:
                with self.assertRaisesRegex(ValueError, 'compatible ELF64'):
                    prepare.copy_component(fd, root / 'snapshot', component)
            finally:
                os.close(fd)
            self.assertFalse((root / 'snapshot').exists())
            self.assertEqual((root / 'archipelago').read_bytes(), raw)

    def test_privileged_apply_and_rollback_refuse_before_any_installed_mutation(self):
        ns = {'__name__': 'architecture_fixture'}
        for name in ('prepare', 'runtime', 'adopt', 'worker'):
            exec(compile((SCRIPTS / f'public_update_{name}.py').read_text(), name, 'exec'), ns)
        ns['trusted_open'] = lambda path, directory=False: os.open(path, os.O_RDONLY | os.O_NOFOLLOW)
        calls = []
        ns['check_preimages'] = lambda *args: calls.append('preimages')
        other = 'aarch64' if os.uname().machine == 'x86_64' else 'x86_64'
        with tempfile.TemporaryDirectory() as name:
            tx = Path(name)
            for label in ('old', 'new'):
                (tx / (label + '-binary')).write_bytes(elf_fixture(other))
                with self.assertRaisesRegex(ValueError, 'compatible ELF64'):
                    ns['replace_pair'](tx, {}, label)
            self.assertEqual(calls, [])


    def test_protected_preflight_rejects_hash_valid_foreign_snapshot(self):
        other = 'aarch64' if os.uname().machine == 'x86_64' else 'x86_64'
        with tempfile.TemporaryDirectory() as name:
            root = Path(name)
            installed = root / 'installed'; staged = root / 'staged'
            installed.write_bytes(elf_fixture()); staged.write_bytes(elf_fixture(other))
            identify = lambda path: hashlib.sha256(path.read_bytes()).hexdigest()
            owner = object.__new__(d09_worker.owner.Owner)
            owner.binding = {'objects': {'backend': {'old': identify(installed),
                'new': identify(staged), 'restore': identify(installed)}}}
            with patch.object(d09_worker.owner, 'destinations', return_value={'backend': installed}), \
                 patch.object(d09_worker.owner, 'snapshot', return_value=staged), \
                 patch.object(d09_worker.owner, 'object_digest', side_effect=identify), \
                 patch.object(d09_store, 'secure', side_effect=lambda path: os.open(path, os.O_RDONLY | os.O_NOFOLLOW)):
                with self.assertRaisesRegex(ValueError, 'compatible ELF64'):
                    owner.preflight()
            self.assertEqual(installed.read_bytes(), elf_fixture())
            self.assertEqual(staged.read_bytes(), elf_fixture(other))

    def test_protected_worker_refuses_wrong_arch_before_journal_or_rename(self):
        other = 'aarch64' if os.uname().machine == 'x86_64' else 'x86_64'
        with tempfile.TemporaryDirectory() as name:
            root = Path(name); installed = root / 'installed'; staged = root / 'staged'; retained = root / 'retained'
            installed.write_bytes(elf_fixture()); staged.write_bytes(elf_fixture(other))
            def identify(path):
                return hashlib.sha256(path.read_bytes() if path.exists() else b'ABSENT').hexdigest()
            current, incoming = identify(installed), identify(staged)
            for action in ('APPLY', 'RESTORE'):
                worker = object.__new__(d09_worker.Worker)
                worker.transaction = 'fixture'
                worker.binding = {'objects': {'backend': {'old': current, 'new': incoming if action == 'APPLY' else current, 'restore': incoming}}}
                worker.value = {'intent': None, 'receipt': {'phase': 'STOPPED'}}
                calls = []; worker.transition = lambda *args, **kwargs: calls.append((args, kwargs))
                with patch.object(d09_worker.owner, 'destinations', return_value={'backend': installed}), \
                     patch.object(d09_worker.owner, 'snapshot', side_effect=lambda binding, key, suffix: staged if suffix in ('.new', '.restore') else retained), \
                     patch.object(d09_worker.owner, 'object_digest', side_effect=identify), \
                     patch.object(d09_store, 'secure', side_effect=lambda path: os.open(path, os.O_RDONLY | os.O_NOFOLLOW)):
                    with self.assertRaisesRegex(ValueError, 'compatible ELF64'):
                        worker.disposition('backend', action)
                self.assertEqual(calls, [])
                self.assertEqual(installed.read_bytes(), elf_fixture())
                self.assertEqual(staged.read_bytes(), elf_fixture(other))
                self.assertFalse(retained.exists())


if __name__ == '__main__':
    unittest.main()
