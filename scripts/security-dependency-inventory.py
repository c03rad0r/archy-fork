#!/usr/bin/env python3
"""Inventory exact lockfile components/licenses; emit a source CycloneDX BOM.

No builds, installs or network calls. Supply cargo metadata from the same lockfile
and optional completed Gradle dependency output. Unknown license declarations and
unlocked Python constraints stay explicit; this is not an installed-image SBOM.
"""
import argparse
import hashlib
import json
import re
import tomllib
from pathlib import Path
from urllib.parse import quote

import yaml

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument('--repo', type=Path, default=Path(__file__).resolve().parents[1])
parser.add_argument('--output', type=Path, required=True)
parser.add_argument('--cargo-metadata', type=Path)
parser.add_argument('--android-metadata', type=Path)
parser.add_argument('--gradle-report', type=Path)
parser.add_argument('--npm-metadata', type=Path, help='Saved public registry name@version metadata, never executes code')
parser.add_argument('--maven-metadata', type=Path, help='Saved license declarations from resolved POM files')
args = parser.parse_args()
root = args.repo.resolve()
components = {}
inputs = []
unresolved = []
cargo_licenses = {}
selected_cargo = set()
npm_metadata = json.loads(args.npm_metadata.read_text()) if args.npm_metadata else {}
maven_metadata = json.loads(args.maven_metadata.read_text()) if args.maven_metadata else {}
for file in [args.cargo_metadata, args.android_metadata]:
    if file:
        metadata = json.loads(file.read_text())
        for package in metadata['packages']:
            selected_cargo.add((package['name'], package['version']))
            cargo_licenses[(package['name'], package['version'])] = package.get('license')


def add(ecosystem, name, version, path, license=None, checksum=None):
    if not license and ecosystem == 'npm':
        license = npm_metadata.get(name + '@' + version, {}).get('license')
        if isinstance(license, dict):
            license = license.get('type')
    purl = f'pkg:{ecosystem}/{quote(name, safe="/")}@{quote(version, safe="")}'
    item = components.setdefault(purl, {'type': 'library', 'bom-ref': purl,
        'name': name, 'version': version, 'purl': purl, 'properties': []})
    prop = {'name': 'archipelago:lockfile', 'value': str(path)}
    if prop not in item['properties']:
        item['properties'].append(prop)
    if ecosystem == 'cargo':
        item['properties'].append({'name': 'archipelago:selected-cargo-metadata', 'value': str((name, version) in selected_cargo).lower()})
        if not license:
            for cached in Path.home().glob('.cargo/registry/src/*/' + name + '-' + version + '/Cargo.toml'):
                try:
                    license = tomllib.loads(cached.read_text()).get('package', {}).get('license')
                except (OSError, tomllib.TOMLDecodeError):
                    pass
                if license:
                    break
    if isinstance(license, str) and license:
        item['licenses'] = [{'expression': license}]
    if ecosystem == 'maven':
        declarations = maven_metadata.get(name + '@' + version, {}).get('licenses', [])
        if declarations:
            item['licenses'] = [{'license': declaration} for declaration in declarations]
    if checksum:
        item['hashes'] = [{'alg': 'SHA-256', 'content': checksum}]


def read(path):
    data = (root / path).read_bytes()
    inputs.append({'path': str(path), 'sha256': hashlib.sha256(data).hexdigest()})
    return data


for path in [Path('core/Cargo.lock'), Path('Android/rust/archy-fips-core/Cargo.lock')]:
    lock = tomllib.loads(read(path).decode())
    for package in lock['package']:
        add('cargo', package['name'], package['version'], path,
            cargo_licenses.get((package['name'], package['version'])), package.get('checksum'))

for path in [Path('neode-ui/package-lock.json'), Path('apps/router/package-lock.json'),
             Path('examples/archipelago-app-starter/package-lock.json')]:
    lock = json.loads(read(path))
    for location, package in lock.get('packages', {}).items():
        if not location or package.get('link'):
            continue
        name = package.get('name') or location.rsplit('node_modules/', 1)[-1]
        if not package.get('version'):
            unresolved.append({'input': str(path), 'package': name, 'reason': 'missing version'})
            continue
        add('npm', name, package['version'], path, package.get('license'))

for path in [Path('aiui/pnpm-lock.yaml'), Path('docker/gashboard/pnpm-lock.yaml')]:
    lock = yaml.safe_load(read(path))
    for key in lock.get('packages', {}):
        coordinate = key.split('(', 1)[0].lstrip('/')
        name, separator, version = coordinate.rpartition('@')
        if not separator or not name or not re.match(r'^\d', version):
            unresolved.append({'input': str(path), 'package': key, 'reason': 'non-registry coordinate'})
            continue
        add('npm', name, version, path)

if args.gradle_report:
    text = args.gradle_report.read_text()
    if 'BUILD SUCCESSFUL' not in text:
        unresolved.append({'input': str(args.gradle_report), 'reason': 'Gradle resolution failed; no complete Maven graph'})
    else:
        for match in re.finditer(r'[-+]--- ([\w.-]+):([\w.-]+):([\w.+-]+)(?: -> ([\w.+-]+))?', text):
            group, name, version, selected = match.groups()
            add('maven', group + '/' + name, selected or version, 'Android releaseRuntimeClasspath')
else:
    unresolved.append({'input': 'Android Gradle', 'reason': 'resolved Maven graph not supplied'})

for path in sorted((root / 'reticulum-daemon').glob('requirements*.txt')):
    relative = path.relative_to(root)
    for line in read(relative).decode().splitlines():
        line = line.split('#', 1)[0].strip()
        if line and not line.startswith('-'):
            pinned = re.fullmatch(r'([A-Za-z0-9_.-]+)==([A-Za-z0-9_.+-]+)', line)
            if pinned:
                add('pypi', pinned[1], pinned[2], relative)
            unresolved.append({'input': str(relative), 'constraint': line,
                               'reason': 'requirements constraint is not an exact resolved lock graph'})

for evidence in [args.cargo_metadata, args.android_metadata, args.gradle_report, args.npm_metadata, args.maven_metadata]:
    if evidence:
        inputs.append({'evidence': str(evidence), 'sha256': hashlib.sha256(evidence.read_bytes()).hexdigest()})

args.output.mkdir(parents=True, exist_ok=True)
bom = {'bomFormat': 'CycloneDX', 'specVersion': '1.5', 'version': 1,
       'metadata': {'component': {'type': 'application', 'name': 'Archipelago source dependency inventory'},
                    'properties': [{'name': 'archipelago:scope', 'value': 'source lockfiles; not an installed-artifact SBOM'}]},
       'components': sorted(components.values(), key=lambda item: item['bom-ref'])}
(args.output / 'source-bom.cdx.json').write_text(json.dumps(bom, indent=2) + '\n')
license_rows = [{'purl': item['purl'], 'licenses': item.get('licenses', []),
                 'inputs': [p['value'] for p in item['properties']]} for item in bom['components']]
report = {'inputs': inputs, 'components': len(license_rows),
          'missing_license_declarations': sum(not item['licenses'] for item in license_rows),
          'cargo_lock_only_components': sum(c['purl'].startswith('pkg:cargo/') and any(p['name'] == 'archipelago:selected-cargo-metadata' and p['value'] == 'false' for p in c['properties']) for c in bom['components']),
          'licenses': license_rows, 'unresolved': unresolved}
(args.output / 'source-inventory.json').write_text(json.dumps(report, indent=2) + '\n')
print(json.dumps({'components': len(license_rows), 'inputs': len(inputs),
                  'missing_license_declarations': report['missing_license_declarations'],
                  'unresolved': len(unresolved)}))
