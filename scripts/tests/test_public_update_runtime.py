"""Filesystem transaction regressions; host commands/custody are explicit doubles."""
import hashlib
import json
import os
from pathlib import Path
import tempfile
import unittest

SCRIPTS = Path(__file__).resolve().parents[1]


class RuntimeTransaction(unittest.TestCase):
    def setUp(self):
        self.directory = tempfile.TemporaryDirectory()
        self.addCleanup(self.directory.cleanup)
        self.root = Path(self.directory.name)
        self.ns = {'__name__': 'runtime_fixture'}
        for filename in ('public_update_prepare.py', 'public_update_runtime.py', 'public_update_worker.py'):
            exec(compile((SCRIPTS / filename).read_text(), filename, 'exec'), self.ns)
        self.commands = []
        self.ns['command'] = lambda *args, **kwargs: self.commands.append(args) or ''
        self.ns['trusted_open'] = lambda path, directory=False: os.open(path, os.O_RDONLY | os.O_NOFOLLOW | (os.O_DIRECTORY if directory else 0))
        self.dest = self.root / 'installed'
        self.dest.mkdir()
        self.record = self.dest / 'managed.json'
        self.ns['RUNTIME_RECORD'] = self.record
        self.ns['RUNTIME_OBJECTS'] = {
            'scripts': (str(self.dest / 'scripts'), 'scripts', 'directory', True),
            'helper': (str(self.dest / 'helper'), 'helper', 'executable', True),
            'optional': (str(self.dest / 'optional'), 'optional', 'file', False),
            'routing': (str(self.dest / 'routing'), '', 'file', False),
            'managed': (str(self.record), '', 'file', True),
        }
        (self.dest / 'scripts').mkdir()
        (self.dest / 'scripts/local.py').write_text('old operator script\n')
        (self.dest / 'helper').write_text('old helper\n')
        (self.dest / 'helper').chmod(0o755)
        (self.dest / 'routing').write_text('retained operator routing\n')
        self.tx = self.root / 'transaction'
        self.tx.mkdir()
        self.payload = self.tx / 'new-frontend/archipelago-runtime'
        (self.payload / 'scripts').mkdir(parents=True)
        (self.payload / 'scripts/new.sh').write_text('#!/bin/sh\nexit 0\n')
        (self.payload / 'helper').write_text('new helper\n')
        (self.payload / 'optional').write_text('optional must stay absent\n')
        (self.payload / 'image-recipe/configs').mkdir(parents=True)
        (self.payload / 'image-recipe/configs/nginx-archipelago.conf').write_text('generic template\n')
        (self.tx / 'new-binary').write_text('new executable\n')
        from elf_fixture import elf_fixture
        binary=self.payload/'scripts/cosign-native.sh'; binary.parent.mkdir(exist_ok=True); binary.write_bytes(elf_fixture(os.uname().machine))
        key=self.payload/'scripts/cosign.pub'
        key.write_bytes((SCRIPTS.parent/'scripts/cosign.pub').read_bytes())
        self.ns['RUNTIME_VERIFIER_SHA256'][os.uname().machine]=hashlib.sha256(binary.read_bytes()).hexdigest()
        self.state = {'id': '1' * 32, 'new_version': '2.0.4-alpha',
                      'new': self.ns['pair_identity'](self.tx / 'new-binary', self.tx / 'new-frontend')}

    def prepare(self):
        return self.ns['runtime_prepare'](self.tx, self.state)

    def test_signed_signer_routes_preserve_custom_site_and_restore_private_mode(self):
        template = (SCRIPTS.parent / 'image-recipe/configs/nginx-archipelago.conf').read_bytes()
        managed = self.payload / 'image-recipe/configs/nginx-archipelago.conf'
        managed.write_bytes(template)
        import re
        legacy = re.sub(rb'(?ms)^    location = /(?:__archipelago_signer_owner|nostr-provider\.js) \{\n.*?^    \}\n\n', b'', template)
        legacy = legacy.replace(b'        auth_request /__archipelago_signer_owner;\n', b'')
        customization = b'    location = /operator-local { return 204; }\n'
        legacy = legacy.replace(b'    server_name _;\n', b'    server_name _;\n'+customization)
        site = self.dest / 'routing'
        site.write_bytes(legacy)
        site.chmod(0o600)
        state = self.prepare()
        self.assertEqual(site.read_bytes(), legacy)
        updated = managed.read_bytes()
        self.assertEqual(updated.count(customization), legacy.count(customization))
        self.assertEqual(updated.count(b'auth_request /__archipelago_signer_owner;'), 4)
        self.assertEqual(self.ns['runtime_signer_routing'](updated, template), updated)
        self.ns['runtime_replace'](self.tx, state, 'new')
        self.assertEqual(site.read_bytes(), updated)
        self.assertEqual(site.stat().st_mode & 0o777, 0o600)
        self.ns['runtime_replace'](self.tx, state, 'old')
        self.assertEqual(site.read_bytes(), legacy)
        self.assertEqual(site.stat().st_mode & 0o777, 0o600)
        self.assertEqual(self.commands.count(('/usr/bin/systemctl', 'reload', 'nginx')), 2)
        custom = legacy.replace(b'location = /nostr-signer {', b'location = /nostr-signer {\n        allow 127.0.0.1;')
        with self.assertRaisesRegex(ValueError, 'requires review'):
            self.ns['runtime_signer_routing'](custom, template)

    def test_existing_trust_files_restore_exact_preimage(self):
        (self.dest/'scripts/cosign-native.sh').write_bytes(b'old executable'); (self.dest/'scripts/cosign-native.sh').chmod(0o755)
        (self.dest/'scripts/cosign.pub').write_bytes(b'old public key')
        state=self.prepare(); self.ns['runtime_replace'](self.tx,state,'new')
        self.ns['runtime_replace'](self.tx,state,'old')
        self.assertEqual((self.dest/'scripts/cosign-native.sh').read_bytes(),b'old executable')
        self.assertEqual((self.dest/'scripts/cosign.pub').read_bytes(),b'old public key')
    def test_cross_arch_verifier_rejected_before_snapshot(self):
        from elf_fixture import elf_fixture
        other='aarch64' if os.uname().machine=='x86_64' else 'x86_64'
        (self.payload/'scripts/cosign-native.sh').write_bytes(elf_fixture(other))
        with self.assertRaisesRegex(ValueError,'compatible ELF'):
            self.prepare()
        self.assertFalse((self.tx/'old-runtime').exists())
    def test_bad_verifier_rejected_before_snapshot_or_install(self):
        binary=self.payload/'scripts/cosign-native.sh'; binary.write_bytes(binary.read_bytes()+b'tampered')
        with self.assertRaisesRegex(ValueError,'unapproved native'):
            self.prepare()
        self.assertFalse((self.tx/'old-runtime').exists())
        self.assertFalse((self.dest/'scripts/cosign-native.sh').exists())
    def test_bad_key_rejected_before_snapshot_or_install(self):
        (self.payload/'scripts/cosign.pub').write_text('PRIVATE KEY')
        with self.assertRaisesRegex(ValueError,'unapproved fleet'):
            self.prepare()
        self.assertFalse((self.tx/'old-runtime').exists())
    def test_new_trust_files_install_and_rollback_to_absence(self):
        state=self.prepare()
        self.ns['runtime_replace'](self.tx,state,'new')
        self.assertEqual((self.dest/'scripts/cosign-native.sh').read_bytes(),(self.payload/'scripts/cosign-native.sh').read_bytes())
        self.assertEqual((self.dest/'scripts/cosign.pub').read_bytes(),(self.payload/'scripts/cosign.pub').read_bytes())
        self.ns['runtime_replace'](self.tx,state,'old')
        self.assertFalse((self.dest/'scripts/cosign-native.sh').exists())
        self.assertFalse((self.dest/'scripts/cosign.pub').exists())
    def test_forward_and_restore_exact_code_routing_and_absence(self):
        state = self.prepare()
        self.assertEqual((self.payload / 'image-recipe/configs/nginx-archipelago.conf').read_bytes(),
                         (self.dest / 'routing').read_bytes())
        self.ns['runtime_replace'](self.tx, state, 'new')
        self.assertFalse((self.dest / 'scripts/local.py').exists())
        self.assertTrue((self.dest / 'scripts/new.sh').stat().st_mode & 0o111)
        self.assertEqual((self.dest / 'helper').read_text(), 'new helper\n')
        self.assertFalse((self.dest / 'optional').exists())
        self.assertEqual(json.loads(self.record.read_text())['version'], '2.0.4-alpha')
        self.ns['runtime_replace'](self.tx, state, 'old')
        self.assertEqual((self.dest / 'scripts/local.py').read_text(), 'old operator script\n')
        self.assertEqual((self.dest / 'helper').read_text(), 'old helper\n')
        self.assertFalse(self.record.exists())
        self.assertEqual((self.dest / 'routing').read_text(), 'retained operator routing\n')
        self.assertTrue(list(self.dest.glob('.public-runtime-retired-*')))

    def test_adoption_replaces_identical_legacy_route_before_next_ordinary_update(self):
        import shutil
        routing = self.dest / 'routing'
        legacy_inode = routing.stat().st_ino
        original = routing.read_bytes()
        self.state['adoption'] = True
        self.ns['legacy_routing_bytes'] = lambda path: path.read_bytes()
        state = self.prepare()
        self.ns['runtime_replace'](self.tx, state, 'new')
        self.assertNotEqual(routing.stat().st_ino, legacy_inode,
                            'content equality must not retain legacy routing custody')
        self.assertEqual(routing.read_bytes(), original)
        self.assertEqual(routing.stat().st_mode & 0o777, 0o644)
        self.assertTrue(any(p.read_bytes() == original
                            for p in self.dest.glob('.public-runtime-retired-*') if p.is_file()))
        ordinary_open = self.ns['trusted_open']
        def enforce_new_routing_custody(path, directory=False):
            if Path(path) == routing and routing.stat().st_ino == legacy_inode:
                raise ValueError('mutable root custody path')
            return ordinary_open(path, directory=directory)
        self.ns['trusted_open'] = enforce_new_routing_custody
        next_tx = self.root / 'next-transaction'
        next_tx.mkdir()
        shutil.copytree(self.tx / 'new-frontend', next_tx / 'new-frontend')
        (next_tx / 'new-binary').write_bytes(b'next backend')
        next_state = {'id': 'next', 'new_version': '2.0.5-alpha',
                      'new': self.ns['pair_identity'](next_tx / 'new-binary', next_tx / 'new-frontend')}
        self.ns['runtime_prepare'](next_tx, next_state)

    @unittest.skipUnless(os.geteuid() == 0, 'requires disposable root metadata fixture')
    def test_adoption_moves_real_nonroot_route_into_root_custody(self):
        routing = self.dest / 'routing'
        original = routing.read_bytes()
        os.chown(routing, 65534, 65534)
        self.state['adoption'] = True
        self.ns['legacy_routing_bytes'] = lambda path: path.read_bytes()
        state = self.prepare()
        self.ns['runtime_replace'](self.tx, state, 'new')
        self.assertEqual((routing.stat().st_uid, routing.stat().st_gid), (0, 0))
        self.assertEqual(routing.stat().st_mode & 0o777, 0o644)
        self.assertEqual(routing.read_bytes(), original)

    def test_missing_legacy_recovery_helpers_install_and_restore_exact_prior_scripts(self):
        names = ('container-doctor.sh', 'ota-crash-guard.sh')
        for name in names:
            self.assertFalse((self.dest / 'scripts' / name).exists())
            (self.payload / 'scripts' / name).write_bytes((SCRIPTS / name).read_bytes())
        state = self.prepare()
        self.ns['runtime_replace'](self.tx, state, 'new')
        for name in names:
            installed = self.dest / 'scripts' / name
            self.assertEqual(installed.read_bytes(), (SCRIPTS / name).read_bytes())
            self.assertEqual(installed.stat().st_mode & 0o777, 0o755)
        self.ns['runtime_replace'](self.tx, state, 'old')
        self.assertEqual((self.dest / 'scripts/local.py').read_text(), 'old operator script\n')
        for name in names:
            self.assertFalse((self.dest / 'scripts' / name).exists())

    def test_private_app_source_omitted_from_public_payload_is_retained_locally(self):
        self.ns['RUNTIME_OBJECTS']['apps'] = (str(self.dest / 'apps'), 'apps', 'directory', True)
        private = self.dest / 'apps/private-app'
        private.mkdir(parents=True)
        (private / 'manifest.yaml').write_text('private installed source')
        public = self.payload / 'apps/public-app'
        public.mkdir(parents=True)
        (public / 'manifest.yaml').write_text('new public app')
        # This unit runs without root. Keep the copied directory writable while
        # the production root owner composes its protected staged postimage.
        copy = self.ns['runtime_copy']
        def compose(source, target):
            result = copy(source, target)
            if target.is_dir(): target.chmod(0o755)
            return result
        self.ns['runtime_copy'] = compose
        state = self.prepare()
        self.ns['runtime_replace'](self.tx, state, 'new')
        self.assertEqual((private / 'manifest.yaml').read_text(), 'private installed source')
        self.assertEqual((self.dest / 'apps/public-app/manifest.yaml').read_text(), 'new public app')
        self.ns['runtime_replace'](self.tx, state, 'old')
        self.assertTrue(private.exists())
        self.assertFalse((self.dest / 'apps/public-app').exists())

    def test_guarded_routes_and_old_template_survive_forward_and_recovery(self):
        import importlib.util
        spec = importlib.util.spec_from_file_location('dashboard_guard', SCRIPTS / 'dashboard-public-guard.py')
        guard = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(guard)
        source = ('server { listen 80 default_server; server_name _; location / { return 200 "dashboard"; } }\n'
                  'server { listen 443 ssl default_server; server_name _; location / { return 200 "dashboard"; } }\n'
                  'server { listen 80; server_name operator.example; location / { return 200 "private"; } }\n')
        protected = guard.guarded(source).encode()
        (self.dest / 'routing').write_bytes(protected)
        relative = 'archipelago-runtime/image-recipe/configs/nginx-archipelago.conf'
        old_template = self.tx / 'old-frontend' / relative
        old_template.parent.mkdir(parents=True)
        old_template.write_bytes(protected)
        (self.tx / 'new-frontend' / relative).write_bytes(source.encode())
        state = self.prepare()
        self.assertEqual((self.tx / 'new-frontend' / relative).read_bytes(), protected)
        for generation in ('new', 'old'):
            self.ns['runtime_replace'](self.tx, state, generation)
            self.assertEqual((self.dest / 'routing').read_bytes(), protected)
            # Even an older bootstrap which copies its restored template keeps
            # the same management guard and operator routes.
            self.assertEqual(old_template.read_bytes(), protected)
            self.assertEqual(guard.guarded(old_template.read_text()), protected.decode())

    def test_foreign_configuration_change_refuses_before_other_replacements(self):
        state = self.prepare()
        (self.dest / 'routing').write_text('new operator edit\n')
        with self.assertRaisesRegex(ValueError, 'foreign runtime/configuration'):
            self.ns['runtime_replace'](self.tx, state, 'new')
        self.assertEqual((self.dest / 'helper').read_text(), 'old helper\n')
        self.assertEqual((self.dest / 'routing').read_text(), 'new operator edit\n')

    def test_corrupt_preimage_refuses_recovery_without_mutating_installed(self):
        state = self.prepare()
        self.ns['runtime_replace'](self.tx, state, 'new')
        (self.tx / 'old-runtime/helper').chmod(0o755)  # explicit privileged-corruption fixture
        (self.tx / 'old-runtime/helper').write_text('corrupt saved preimage\n')
        with self.assertRaisesRegex(ValueError, 'protected runtime snapshot changed'):
            self.ns['runtime_replace'](self.tx, state, 'old')
        self.assertEqual((self.dest / 'helper').read_text(), 'new helper\n')

    def test_directory_rename_interruption_can_resume_or_restore(self):
        state = self.prepare()
        (self.dest / 'scripts').rename(self.dest / '.retained-before-interruption')
        self.ns['runtime_replace'](self.tx, state, 'new')
        self.ns['runtime_replace'](self.tx, state, 'old')
        self.assertEqual((self.dest / 'scripts/local.py').read_text(), 'old operator script\n')
        self.assertTrue((self.dest / '.retained-before-interruption/local.py').exists())

    def test_symlink_refused_without_following_or_mutating_target(self):
        outside = self.root / 'operator-file'
        outside.write_text('private fixture\n')
        (self.dest / 'scripts/foreign-link').symlink_to(outside)
        with self.assertRaises((ValueError, OSError)):
            self.prepare()
        self.assertEqual(outside.read_text(), 'private fixture\n')

    def test_inactive_and_disabled_maintenance_are_not_started(self):
        self.ns['command'] = lambda *args, **kwargs: (
            'disabled\n' if '--value' in args else self.commands.append(args) or '')
        state = {'maintenance_units': {
            'archipelago-doctor.timer': {'ActiveState': 'inactive', 'UnitFileState': 'disabled', 'LoadState': 'loaded'},
            'archipelago-npm-bridge.timer': {'ActiveState': 'active', 'UnitFileState': 'disabled', 'LoadState': 'loaded'},
        }}
        self.ns['runtime_resume_units'](state)
        self.assertEqual(self.commands, [('/usr/bin/systemctl', 'start', 'archipelago-npm-bridge.timer')])

    def test_runtime_startup_guards_mask_only_manager_and_hold_maintenance(self):
        state = {'dropin': '[Unit]\nRequires=recovery.service\n', 'runtime_startup_guard': True}
        manager = self.ns['owner_dropin'](state, self.ns['DROPIN']).decode()
        self.assertIn('InaccessiblePaths=-/opt/archipelago/web-ui/archipelago-runtime\n', manager)
        self.assertNotIn('ConditionPathExists', manager)
        for path in self.ns['OWNER_DROPINS'][1:]:
            value = self.ns['owner_dropin'](state, path).decode()
            self.assertIn('ConditionPathExists=!/var/lib/archipelago-public-transactions/maintenance-paused\n', value)
            self.assertNotIn('InaccessiblePaths', value)

    def test_maintenance_pause_cannot_release_another_transaction(self):
        self.ns['TRANSACTIONS'] = self.root
        state = {'id': '1' * 32, 'runtime_startup_guard': True}
        self.ns['runtime_hold_maintenance'](state)
        marker = self.root / 'maintenance-paused'
        self.assertEqual(marker.read_text(), state['id'])
        other = dict(state, id='2' * 32)
        with self.assertRaisesRegex(ValueError, 'different public transaction'):
            self.ns['runtime_hold_maintenance'](other)
        with self.assertRaisesRegex(ValueError, 'different public transaction'):
            self.ns['runtime_resume_units'](other)
        self.assertEqual(marker.read_text(), state['id'])
        self.ns['runtime_resume_units'](state)
        self.assertFalse(marker.exists())


if __name__ == '__main__':
    unittest.main()
