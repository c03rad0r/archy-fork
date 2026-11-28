import copy
import importlib.util
import json
import os
from pathlib import Path
import subprocess
import tempfile
import unittest
from urllib.parse import urlparse

ROOT = Path(__file__).resolve().parents[2]
spec = importlib.util.spec_from_file_location('catalog_drift', ROOT / 'scripts/check-app-catalog-drift.py')
drift = importlib.util.module_from_spec(spec)
spec.loader.exec_module(drift)

class CatalogCapabilities(unittest.TestCase):
    def test_pinned_tailscale_version_and_internal_tor_dependency_are_preserved(self):
        with tempfile.TemporaryDirectory() as directory:
            target = Path(directory) / 'catalog.json'
            subprocess.run(['bash', str(ROOT / 'scripts/generate-app-catalog.sh'), str(target)], check=True, capture_output=True)
            catalog = json.loads(target.read_text())
            tailscale = catalog['apps']['tailscale']
            self.assertEqual(tailscale['version'], 'v1.104.4')
            self.assertIn('@sha256:', tailscale['image'])
            self.assertEqual(tailscale['image'], tailscale['manifest']['app']['container']['image'])
            self.assertIn('lnd-tor', catalog['apps'])
            public_ids = {app['id'] for app in json.loads((ROOT / 'app-catalog/catalog.json').read_text())['apps']}
            self.assertNotIn('lnd-tor', public_ids)
            self.assertIn('lnd-tor', drift.INTERNAL_MANIFEST_IDS)

    def test_new_backup_app_has_only_a_capability_gated_manifest(self):
        with tempfile.TemporaryDirectory() as directory:
            target = Path(directory) / 'catalog.json'
            subprocess.run(['bash', str(ROOT / 'scripts/generate-app-catalog.sh'), str(target)], check=True, capture_output=True)
            catalog = json.loads(target.read_text())
            entry = catalog['apps']['qortal']
            self.assertNotIn('manifest', entry)
            self.assertNotIn('image', entry)
            self.assertNotIn('images', entry)
            self.assertEqual(entry['manifest_variants'][0]['requires'], ['runtime-migration-backup-v1'])
            self.assertTrue(drift.load_catalog(target)['qortal']['backup_before_runtime_change'])
            entry['manifest_variants'][0]['requires'].append('unknown-capability')
            target.write_text(json.dumps(catalog))
            self.assertNotIn('container', drift.load_catalog(target)['qortal'])

    def test_kuma_v2_is_limited_to_the_migration_capable_channel(self):
        legacy = json.loads((ROOT / 'releases/app-catalog.json').read_text())['apps']['uptime-kuma']
        capable = json.loads((ROOT / 'releases/runtime-migration-v1/app-catalog.json').read_text())['apps']['uptime-kuma']
        with tempfile.TemporaryDirectory() as directory:
            target = Path(directory) / 'catalog.json'
            subprocess.run(['bash', ROOT / 'scripts/generate-app-catalog.sh', target], check=True, capture_output=True)
            generated = json.loads(target.read_text())['apps']['uptime-kuma']
        self.assertEqual(legacy['version'], '1')
        self.assertEqual(legacy['image'], legacy['manifest']['app']['container']['image'])
        self.assertEqual(generated['version'], '2.5.12')
        self.assertEqual(generated['image'], capable['image'])
        self.assertEqual(generated['image'], generated['manifest']['app']['container']['image'])
        self.assertTrue(generated['manifest']['app']['backup_before_runtime_change'])

    def test_repeated_generation_preserves_the_gated_only_manifest(self):
        with tempfile.TemporaryDirectory() as directory:
            first = Path(directory) / 'first.json'
            second = Path(directory) / 'second.json'
            generate = ['bash', str(ROOT / 'scripts/generate-app-catalog.sh')]
            subprocess.run([*generate, first], check=True, capture_output=True)
            env = {**os.environ, 'BASE_CATALOG': str(first)}
            subprocess.run([*generate, second], env=env, check=True, capture_output=True)
            original = json.loads(first.read_text())
            self.assertEqual(original['apps']['qortal'], json.loads(second.read_text())['apps']['qortal'])
            original['apps']['qortal']['manifest_variants'][0]['requires'].append('future-capability')
            first.write_text(json.dumps(original))
            refused = subprocess.run([*generate, second], env=env, capture_output=True, text=True)
            self.assertNotEqual(refused.returncode, 0)
            self.assertIn('pre-migration BASE_CATALOG manifest is required', refused.stderr)

    def test_existing_entry_without_legacy_manifest_is_still_refused(self):
        with tempfile.TemporaryDirectory() as directory:
            baseline = json.loads((ROOT / 'releases/runtime-migration-v1/app-catalog.json').read_text())
            baseline['apps']['qortal'] = {'version': '6.1.8'}
            source = Path(directory) / 'baseline.json'
            source.write_text(json.dumps(baseline))
            target = Path(directory) / 'catalog.json'
            result = subprocess.run(['bash', str(ROOT / 'scripts/generate-app-catalog.sh'), str(target)],
                                    env={**os.environ, 'BASE_CATALOG': str(source)}, capture_output=True, text=True)
            self.assertNotEqual(result.returncode, 0)
            self.assertIn('pre-migration BASE_CATALOG manifest is required', result.stderr)

    def test_generated_npm_migration_requires_gateway_support_and_preserves_old_manifest(self):
        with tempfile.TemporaryDirectory() as directory:
            target = Path(directory) / 'catalog.json'
            subprocess.run(['bash', str(ROOT / 'scripts/generate-app-catalog.sh'), str(target)], check=True, capture_output=True)
            catalog = json.loads(target.read_text())
            baseline = json.loads((ROOT / 'releases/runtime-migration-v1/app-catalog.json').read_text())
            entry = catalog['apps']['nginx-proxy-manager']
            generated_manifest = copy.deepcopy(entry['manifest'])
            screenshots = generated_manifest['app']['metadata'].pop('screenshots')
            self.assertEqual(screenshots, next(app['screenshots'] for app in
                                               json.loads((ROOT / 'app-catalog/catalog.json').read_text())['apps']
                                               if app['id'] == 'nginx-proxy-manager'))
            self.assertTrue(screenshots)
            for screenshot in screenshots:
                self.assertTrue(screenshot['alt'].strip())
                url = urlparse(screenshot['src'])
                self.assertEqual((url.scheme, url.netloc), ('https', 'source.archipelago-foundation.org'))
                prefix = '/lfg2025/archy/raw/branch/main/app-catalog/screenshots/nginx-proxy-manager/'
                self.assertTrue(url.path.startswith(prefix))
                self.assertFalse(url.query or url.fragment)
                filename = url.path.removeprefix(prefix)
                self.assertEqual(filename, Path(filename).name)
                self.assertTrue((ROOT / 'app-catalog/screenshots/nginx-proxy-manager' /
                                 filename).is_file())
            legacy = copy.deepcopy(baseline['apps']['nginx-proxy-manager']['manifest'])
            legacy['app']['metadata'].pop('screenshots', None)
            self.assertEqual(generated_manifest, legacy)
            self.assertEqual(set(entry['manifest_variants'][0]['requires']), {'runtime-migration-backup-v1', 'npm-legacy-host-gateway-v1'})
            selected = drift.load_catalog(target)['nginx-proxy-manager']
            self.assertEqual(selected['container']['network'], 'slirp4netns:allow_host_loopback=true,cidr=169.254.1.0/24')
            entry['manifest_variants'][0]['requires'].append('future-unknown-capability')
            target.write_text(json.dumps(catalog))
            self.assertEqual(drift.load_catalog(target)['nginx-proxy-manager']['container'], entry['manifest']['app']['container'])

if __name__ == '__main__': unittest.main()
