#!/usr/bin/env python3
"""Release byte-domain checks. No installation, activation, or signing authority."""
import argparse
import datetime
import email.utils
import hashlib
import fcntl
import json
import os
from pathlib import Path
import re
import shutil
import struct
import stat
import subprocess
import sys
import tarfile
import tempfile
from urllib.parse import urlsplit
from contextlib import contextmanager


try:
    from . import image_verifier_inputs
except ImportError:
    import image_verifier_inputs

RELEASE_ROOT = 'did:key:z6Mkfu5LT8d4DjETtrkATvHh9Dvcbnr7zBCUwfau8Sw7DLWT'
APPOINTMENT = Path('/etc/archipelago/release-publication/appointment.json')
TARGET = 'x86_64-unknown-linux-gnu'
TARGETS = {'x86_64': TARGET, 'aarch64': 'aarch64-unknown-linux-gnu'}

def release_architecture(document):
    architecture = document.get('architecture', 'x86_64')
    if not isinstance(architecture, str) or architecture not in TARGETS:
        raise ValueError('unsupported signed release architecture')
    return architecture

def release_asset(name, version, architecture='x86_64'):
    if architecture not in TARGETS:
        raise ValueError('unsupported release architecture')
    if architecture == 'aarch64':
        if name == 'archipelago':
            return 'archipelago-aarch64'
        if name == f'archipelago-frontend-{version}.tar.gz':
            return f'archipelago-frontend-{version}-aarch64.tar.gz'
    return name


# Keep publication checks self-contained: the appointed verifier is installed
# as a single pinned file, independently of candidate source/modules.
PRIVATE_TEST_APPS = frozenset({'kithmoot', 'v4v', 'node-demo-v4v'})
# Existing private deployments retain their manifests and recovery images.
# These apps are omitted only from public discovery, never runtime payloads.
UNLISTED_APPS = frozenset({'angor-indexer', 'angor-relay'})


def excluded(app_id):
    return isinstance(app_id, str) and app_id.casefold() in PRIVATE_TEST_APPS


def catalog_excluded(app_id):
    return excluded(app_id) or (isinstance(app_id, str) and app_id.casefold() in UNLISTED_APPS)


def public_catalog(value):
    """Remove private app entries and storefront references from either format."""
    if isinstance(value, dict):
        return {key: public_catalog(item) for key, item in value.items()
                if not catalog_excluded(key) and not catalog_excluded(item)}
    if isinstance(value, list):
        return [public_catalog(item) for item in value
                if not catalog_excluded(item) and not (isinstance(item, dict) and
                    any(catalog_excluded(item.get(key)) for key in ('id', 'appId', 'app_id')))]
    return value


def check_catalog(value):
    if public_catalog(value) != value:
        raise ValueError('private test app in public catalog')


def check_member(name, raw=None):
    parts = Path(name).parts
    for index, part in enumerate(parts[:-1]):
        if part in ('apps', 'docker') and excluded(parts[index + 1]):
            raise ValueError(f'private test app in public payload: {name}')
    if raw is not None and Path(name).name in ('catalog.json', 'app-catalog.json', 'app-catalog-arm64.json', 'node-app-catalog.json'):
        check_catalog(json.loads(raw))


def strict_json(raw):
    def pairs(items):
        result = {}
        for key, value in items:
            if key in result:
                raise ValueError(f'duplicate JSON key: {key}')
            result[key] = value
        return result
    return json.loads(raw, object_pairs_hook=pairs)


def protected_bytes(path):
    """Walk from / using pinned directory FDs; no symlinks or user writers."""
    path = Path(path)
    if not path.is_absolute() or '..' in path.parts:
        raise ValueError('custody requires canonical absolute path')
    fd = os.open('/', os.O_RDONLY | os.O_DIRECTORY)
    try:
        for index, part in enumerate(path.parts[1:]):
            parent = os.fstat(fd)
            if parent.st_uid != 0 or parent.st_mode & 0o022:
                raise ValueError('mutable custody directory')
            flags = os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK
            if index < len(path.parts) - 2:
                flags |= os.O_DIRECTORY
            child = os.open(part, flags, dir_fd=fd)
            os.close(fd)
            fd = child
        info = os.fstat(fd)
        if not stat.S_ISREG(info.st_mode) or info.st_uid != 0 or info.st_mode & 0o222:
            raise ValueError('mutable custody file (requires root-owned read-only regular file)')
        with os.fdopen(os.dup(fd), 'rb') as stream:
            return stream.read()
    finally:
        os.close(fd)


def pinned_record(reference):
    raw = protected_bytes(reference['path'])
    if not re.fullmatch('[0-9a-f]{64}', reference['sha256']) or digest(raw) != reference['sha256']:
        raise ValueError('appointed receipt hash mismatch')
    return strict_json(raw)


def production_receipt(receipt, architecture='x86_64'):
    if (receipt.get('schema') != 'archipelago-production-build-v1'
            or receipt.get('clean') is not True
            or receipt.get('release_root') != RELEASE_ROOT
            or receipt.get('target') != TARGETS[architecture]
            or receipt.get('build_profile') != 'release'
            or receipt.get('test_root_override') is not False):
        raise ValueError('not a clean production-root build receipt')
    for key, length in (('source_commit', 40), ('source_tree', 40),
                        ('cargo_lock_sha256', 64), ('backend_sha256', 64)):
        if not re.fullmatch('[0-9a-f]{' + str(length) + '}', receipt.get(key, '')):
            raise ValueError(f'invalid build receipt {key}')
    if not receipt.get('version') or not receipt.get('build_command'):
        raise ValueError('missing build provenance')
    # A frozen build log/input record is appointed by root, never by the candidate.
    evidence = receipt['evidence']
    if digest(protected_bytes(evidence['path'])) != evidence['sha256']:
        raise ValueError('build evidence hash mismatch')


def appointed_verifier():
    appointment = strict_json(protected_bytes(APPOINTMENT))
    if (appointment.get('schema') != 'archipelago-release-appointment-v1'
            or appointment.get('release_root') != RELEASE_ROOT):
        raise ValueError('wrong production root appointment')
    verifier = appointment['verifier']
    receipt = pinned_record(verifier['build_receipt'])
    production_receipt(receipt, os.uname().machine)
    raw = protected_bytes(verifier['path'])
    if digest(raw) != verifier['sha256'] or digest(raw) != receipt['backend_sha256']:
        raise ValueError('appointed verifier hash mismatch')
    return appointment, raw


def check_build(root, backend, version, appointment, architecture='x86_64'):
    commit = check_source(root, version)
    key = version if architecture == 'x86_64' else version + '/' + architecture
    receipt = pinned_record(appointment['releases'][key])
    production_receipt(receipt, architecture)
    tree = subprocess.check_output(['git', '-C', str(root), 'rev-parse', 'HEAD^{tree}'], text=True).strip()
    expected = dict(source_commit=commit, source_tree=tree, version=version,
                    cargo_lock_sha256=digest(regular(root / 'core/Cargo.lock')),
                    backend_sha256=digest(regular(backend)))
    if any(receipt.get(key) != value for key, value in expected.items()):
        raise ValueError('candidate differs from appointed clean build receipt')
    check_native(backend, architecture)
    return expected


@contextmanager
def sealed_bytes(name, raw):
    """Execute/verify exactly the checked bytes, never reopen a mutable pathname."""
    fd = os.memfd_create(name, os.MFD_ALLOW_SEALING)
    try:
        with os.fdopen(os.dup(fd), 'wb') as stream:
            stream.write(raw)
        os.fchmod(fd, 0o500)
        fcntl.fcntl(fd, fcntl.F_ADD_SEALS, fcntl.F_SEAL_WRITE | fcntl.F_SEAL_GROW |
                    fcntl.F_SEAL_SHRINK | fcntl.F_SEAL_SEAL)
        yield fd
    finally:
        os.close(fd)


def verify_production(root, backend, version, document, *, iso=False):
    raw = regular(document)
    value = strict_json(raw)
    architecture = release_architecture(value)
    snapshot = root / 'release-inputs/runtime-prerequisites' / ({'x86_64': 'amd64', 'aarch64': 'arm64'}[architecture] + '.json')
    if snapshot.exists():
        check_snapshot_qualification(strict_json(regular(snapshot)), fresh=True)
    appointment, verifier = appointed_verifier()
    build = check_build(root, backend, version, appointment, architecture)
    if digest(verifier) == build['backend_sha256']:
        raise ValueError('candidate cannot be its own appointed verifier')
    if value.get('signed_by') != RELEASE_ROOT or not value.get('signature'):
        raise ValueError('unsigned or wrong-root document; UAT cannot publish')
    if not iso:
        validate_release_components(value)
        components = [c for c in value['components'] if c['name'] == 'archipelago']
        candidate = regular(backend)
        if (value.get('version') != version or value.get('source_commit') != build['source_commit']
                or digest(candidate) != build['backend_sha256']
                or len(components) != 1 or components[0]['sha256'] != digest(candidate)
                or components[0]['size_bytes'] != len(candidate)):
            raise ValueError('manifest candidate/build identity mismatch')
    with sealed_bytes('release-verifier', verifier) as executable, sealed_bytes('release-document', raw) as doc:
        subprocess.run([f'/proc/self/fd/{executable}', 'ceremony', 'verify', f'/proc/self/fd/{doc}'],
                       pass_fds=(executable, doc), check=True, cwd='/',
                       env={'PATH': '/usr/bin:/bin', 'HOME': '/nonexistent', 'LANG': 'C'})
    verify_release_catalog(root, verifier, architecture)


def verify_release_catalog(root, verifier, architecture="x86_64"):
    """Do not ship an OTA/ISO alongside an unusable signed App Store feed."""
    if architecture not in TARGETS:
        raise ValueError('unsupported catalog architecture')
    catalog = root / 'releases' / ('app-catalog-arm64.json' if architecture == 'aarch64' else 'runtime-migration-v1/app-catalog.json')
    raw = regular(catalog)
    value = strict_json(raw)
    if value.get('architecture', 'x86_64') != architecture:
        raise ValueError('signed catalog architecture does not match release')
    check_catalog(value)
    if (value.get('signed_by') != RELEASE_ROOT or not value.get('signature')
            or not isinstance(value.get('apps'), dict) or not value['apps']):
        raise ValueError('release app catalog must be signed and nonempty')
    with sealed_bytes('catalog-verifier', verifier) as executable, sealed_bytes('release-catalog', raw) as doc:
        subprocess.run([f'/proc/self/fd/{executable}', 'ceremony', 'verify', f'/proc/self/fd/{doc}'],
                       pass_fds=(executable, doc), check=True, cwd='/',
                       env={'PATH': '/usr/bin:/bin', 'HOME': '/nonexistent', 'LANG': 'C'})
    gate = subprocess.run(
        [sys.executable, str(root / 'scripts/check-public-app-store-trust.py'),
         '--public', str(root / 'neode-ui/public/catalog.json'),
         '--signed', str(catalog), '--architecture', architecture,
         '--apps-dir', str(root / 'apps')],
        capture_output=True, text=True, timeout=30, check=False,
        env={'PATH': '/usr/bin:/bin', 'HOME': '/nonexistent', 'LANG': 'C',
             'PYTHONNOUSERSITE': '1'},
    )
    if gate.returncode:
        raise ValueError('public App Store image trust gate failed:\n' + gate.stdout[:5000] + gate.stderr[:1000])


def digest(data):
    return hashlib.sha256(data).hexdigest()


def regular(path):
    if path.is_symlink() or not path.is_file():
        raise ValueError(f'not a regular source file: {path}')
    return path.read_bytes()


def os_component(path, version, base_url, *, content_addressed=False):
    """Bind the actual reviewed OS transaction, not merely an installer helper."""
    from os_update_plan import validate
    from d09_wire import pairs
    raw = regular(path)
    if not raw or len(raw) > 1024 * 1024:
        raise ValueError('OS release plan size invalid')
    validate(json.loads(raw, object_pairs_hook=pairs))
    if not re.fullmatch(r'[0-9]+\.[0-9]+\.[0-9]+(?:-[a-zA-Z0-9.]+)?', version):
        raise ValueError('OS component release version')
    if not base_url.startswith('https://'):
        raise ValueError('OS release requires HTTPS distribution')
    filename = 'os-update-plan-' + digest(raw) + '.json' if content_addressed else 'os-update-plan.json'
    component = dict(name='os-update-plan.json', current_version='', new_version=version,
                     download_url=base_url.rstrip('/') + '/v' + version + '/' + filename,
                     sha256=digest(raw), size_bytes=len(raw))
    component_asset_name(component, version)
    return component


def component_asset_name(component, version, architecture='x86_64'):
    """Map signed logical components to finite public filenames, never arbitrary paths."""
    if not re.fullmatch(r'[0-9]+\.[0-9]+\.[0-9]+(?:-[a-zA-Z0-9.]+)?', version):
        raise ValueError('invalid release version')
    if not re.fullmatch('[0-9a-f]{64}', component.get('sha256', '')):
        raise ValueError('invalid component hash')
    name = component['name']
    if name not in ('archipelago', f'archipelago-frontend-{version}.tar.gz', 'os-update-plan.json'):
        raise ValueError('unknown release component')
    allowed = {release_asset(name, version, architecture)}
    if name == 'os-update-plan.json':
        allowed.add('os-update-plan-' + component['sha256'] + '.json')
    url = urlsplit(component['download_url'])
    filename = url.path.rsplit('/', 1)[-1]
    if (url.scheme != 'https' or not url.netloc or url.username is not None
            or url.password is not None or url.query or url.fragment
            or filename not in allowed or not url.path.endswith('/v' + version + '/' + filename)):
        raise ValueError('component URL version/name/hash mismatch')
    return filename


def validate_release_components(manifest):
    """Explicit public application releases or exact target-bound OS releases."""
    version = manifest['version']
    architecture = release_architecture(manifest)
    expected = ['archipelago', f'archipelago-frontend-{version}.tar.gz']
    components = manifest['components']
    if not isinstance(components, list) or not components:
        raise ValueError('release components required')
    if 'application_update' in manifest:
        policy = manifest['application_update']
        if (not isinstance(policy, dict) or type(policy.get('version')) is not int
                or policy not in ({'version': 1, 'mode': 'signed-application-only'},
                                  {'version': 2, 'mode': 'signed-application-runtime'})
                or 'os_update' in manifest):
            raise ValueError('invalid or mixed public application release policy')
    else:
        expected.append('os-update-plan.json')
        plans = [c for c in components if c['name'] == 'os-update-plan.json']
        policy = manifest.get('os_update')
        if (len(plans) != 1 or not isinstance(policy, dict)
                or type(policy.get('version')) is not int
                or policy != {'version': 1, 'plan_sha256': plans[0]['sha256']}):
            raise ValueError('authenticated exact OS plan binding required')
    if sorted(c['name'] for c in components) != sorted(expected):
        raise ValueError('release component domain differs from its declared policy')
    for component in components:
        if (component['new_version'] != version or type(component['size_bytes']) is not int
                or component['size_bytes'] <= 0):
            raise ValueError('invalid release component version/size')
        component_asset_name(component, version, architecture)
    return manifest


def runtime_sources(root):
    # Discover the complete helper domain, including new typed helpers added by
    # concurrent lanes. Final release entry points separately require clean Git.
    paths = sorted((root / 'scripts').rglob('*'))
    paths += sorted((root / 'image-recipe/configs').rglob('*'))
    result = {}
    for path in paths:
        rel = path.relative_to(root)
        if any(p in ('__pycache__', 'reports', 'node_modules', '.git') for p in rel.parts):
            continue
        if path.name.endswith(('.pyc', '.log', '.bak')) or '.bak-' in path.name or path.name.startswith('._'):
            continue
        if path.is_symlink():
            raise ValueError(f'symlink in runtime source: {rel}')
        if path.is_file():
            result['archipelago-runtime/' + rel.as_posix()] = regular(path)
    if not result:
        raise ValueError('empty runtime source domain')
    return result


def check_snapshot_qualification(plan, *, now=None, fresh=False):
    if plan.get('version') != 3:
        return None  # Earlier contracts retain their existing expiry semantics.
    policy = plan.get('archive_policy')
    if (not isinstance(policy, dict) or set(policy) != {'version', 'mode', 'qualified_at'}
            or type(policy['version']) is not int or policy['version'] != 1
            or policy['mode'] != 'release-authenticated-debian-snapshot'
            or not isinstance(policy['qualified_at'], str)
            or not re.fullmatch(r'\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}Z', policy['qualified_at'])):
        raise ValueError('invalid immutable Debian snapshot policy')
    qualified = datetime.datetime.strptime(policy['qualified_at'], '%Y-%m-%dT%H:%M:%SZ').replace(tzinfo=datetime.timezone.utc)
    now = now or datetime.datetime.now(datetime.timezone.utc)
    if qualified > now or (fresh and now - qualified > datetime.timedelta(hours=24)):
        raise ValueError('snapshot qualification must be recent and not in the future')
    return qualified


def verify_snapshot_metadata(plan, generated):
    qualified = check_snapshot_qualification(plan, fresh=True)
    if qualified is None:
        return
    with tempfile.TemporaryDirectory(prefix='archy-snapshot-verify-') as directory:
        for repo in plan['repositories']:
            pocket = repo['pocket']
            name = 'archipelago-runtime/scripts/runtime-prerequisites/mirror/' + pocket + '/dists/' + pocket + '/InRelease'
            signed = Path(directory) / (pocket + '.asc')
            verified = Path(directory) / (pocket + '.verified')
            signed.write_bytes(generated[name])
            subprocess.run(['/usr/bin/sqv', '--keyring', '/usr/share/keyrings/debian-archive-keyring.gpg',
                            '--not-after', plan['archive_policy']['qualified_at'], '--output', str(verified),
                            '--cleartext', str(signed)], check=True, capture_output=True,
                           env={'PATH': '/usr/bin:/bin', 'LC_ALL': 'C'})
            fields = {}
            for line in verified.read_text().splitlines():
                if line and line[0] not in ' \t' and ':' in line:
                    key, value = line.split(':', 1)
                    if key in fields:
                        raise ValueError('duplicate authenticated Debian release field')
                    fields[key] = value.strip()
            if fields.get('Origin') != 'Debian' or fields.get('Codename') != pocket:
                raise ValueError('snapshot Debian release identity mismatch')
            for field, lower in [('Date', True), ('Valid-Until', False)]:
                if field == 'Valid-Until' and field not in fields:
                    continue  # Stable Debian metadata deliberately has no expiry.
                date = email.utils.parsedate_to_datetime(fields[field])
                if date.tzinfo is None or (date > qualified if lower else date < qualified):
                    raise ValueError('snapshot metadata was not valid at qualification')


def prerequisite_files(root, architecture='x86_64'):
    """Expected generated bytes are pinned by a small reviewed source plan."""
    target = {'x86_64': 'amd64', 'aarch64': 'arm64'}[architecture]
    source = root / 'release-inputs/runtime-prerequisites' / (target + '.json')
    if not source.exists():
        if architecture == 'x86_64':
            raise ValueError(f'missing required x86 runtime prerequisite plan: {source}')
        return {}
    raw = regular(source)
    plan = strict_json(raw)
    check_snapshot_qualification(plan)
    if plan.get('architecture') != target:
        raise ValueError('prerequisite plan architecture mismatch')
    prefix = 'archipelago-runtime/scripts/runtime-prerequisites/'
    result = {prefix + 'plan.json': (digest(raw), len(raw))}
    def add(name, sha, size):
        if (not isinstance(name, str) or name.startswith('/')
                or any(p in ('', '.', '..') for p in name.split('/'))
                or not re.fullmatch('[0-9a-f]{64}', sha)
                or (size is not None and (type(size) is not int or not 0 < size <= 512 * 1024**2))):
            raise ValueError('invalid prerequisite artifact identity')
        key = prefix + 'mirror/' + name
        if key in result:
            raise ValueError('duplicate prerequisite artifact')
        result[key] = (sha, size)
    for repo in plan['repositories']:
        pocket = repo['pocket']
        if pocket not in ('trixie', 'trixie-updates', 'trixie-security'):
            raise ValueError('invalid prerequisite Debian pocket')
        base = pocket + '/dists/' + pocket + '/'
        add(base + 'InRelease', repo['inrelease_sha256'], None)
        for index in repo['indexes']:
            if not re.fullmatch('main/binary-' + target + r'/Packages(?:\.xz)?', index['path']):
                raise ValueError('invalid prerequisite package index')
            add(base + index['path'], index['sha256'], index['size'])
    for package in plan['packages']:
        if package['architecture'] not in (target, 'all') or not package['filename'].startswith('pool/'):
            raise ValueError('invalid prerequisite package domain')
        add(package['pocket'] + '/' + package['filename'], package['sha256'], package['size'])
    return result


def declaration(root, version, commit, architecture='x86_64'):
    files = {name: digest(raw) for name, raw in runtime_sources(root).items()}
    external = prerequisite_files(root, architecture)
    if files.keys() & external.keys():
        raise ValueError('generated prerequisites overlap source helpers')
    files.update({name: identity[0] for name, identity in external.items()})
    return {'schema_version': 1, 'version': version, 'source_commit': commit,
            'files': files}


def stage(root, dest, version, commit, architecture='x86_64', prerequisite_bundle=None):
    external = prerequisite_files(root, architecture)
    if external and prerequisite_bundle is None:
        raise ValueError('reviewed prerequisite bundle required for this architecture')
    if prerequisite_bundle is not None and not external:
        raise ValueError('prerequisite bundle has no reviewed source plan')
    # Validate all inputs before copying any generated package bytes.
    generated = {}
    prefix = 'archipelago-runtime/scripts/runtime-prerequisites/'
    for name, (expected, size) in external.items():
        raw = regular(prerequisite_bundle / name.removeprefix(prefix))
        if (len(raw) > (size if size is not None else 8 * 1024**2)
                or (size is not None and len(raw) != size) or digest(raw) != expected):
            raise ValueError('prerequisite bundle identity mismatch: ' + name)
        generated[name] = raw
    if generated:
        verify_snapshot_metadata(strict_json(generated[prefix + 'plan.json']), generated)
    for name, raw in runtime_sources(root).items():
        target = dest / name
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_bytes(raw)
    for name, raw in generated.items():
        target = dest / name
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_bytes(raw)
    vpn_ui = root / 'docker/nostr-vpn-ui/index.html'
    if vpn_ui.exists():
        (dest / 'nostr-vpn').mkdir(parents=True, exist_ok=True)
        (dest / 'nostr-vpn/index.html').write_bytes(regular(vpn_ui))
    (dest / 'archipelago-runtime/RELEASE-PAYLOAD.json').write_text(
        json.dumps(declaration(root, version, commit, architecture), sort_keys=True, indent=2) + '\n')
    # This is an unpublished packaging tree, never an installed app tree.
    # The archive checker independently refuses any private app which remains.
    for domain in ('apps', 'docker'):
        parent = dest / 'archipelago-runtime' / domain
        if parent.is_dir():
            for child in parent.iterdir():
                if excluded(child.name):
                    if child.is_symlink() or not child.is_dir():
                        child.unlink()
                    else:
                        shutil.rmtree(child)
    for path in dest.rglob('*.json'):
        if path.name in ('catalog.json', 'app-catalog.json', 'app-catalog-arm64.json', 'node-app-catalog.json'):
            before = json.loads(regular(path))
            after = public_catalog(before)
            if before != after:
                path.write_text(json.dumps(after, indent=2) + '\n')


def check_native_ui_info(info, commit, hashes):
    chunk = info.get('native_chunk', '')
    if (info.get('schema') != 1 or info.get('mode') != 'native'
            or info.get('source_commit') != commit or info.get('source_dirty') is not False
            or info.get('dynamic_entry') is not True
            or not re.fullmatch(r'assets/[A-Za-z0-9_.-]+\.js', chunk)
            or not re.fullmatch(r'[0-9a-f]{64}', info.get('sha256', ''))
            or hashes.get(chunk) != info['sha256']):
        raise ValueError('native AIUI source/chunk binding mismatch')


def check_ui(root, dest, commit):
    if (root / 'aiui/packages/app/src/NativeShell.vue').exists():
        if (dest/'aiui/index.html').exists():
            raise ValueError('standalone AIUI cannot accompany native Chat')
        info = json.loads(regular(dest/'NATIVE-AIUI.json'))
        chunk = info.get('native_chunk', '')
        if not re.fullmatch(r'assets/[A-Za-z0-9_.-]+\.js', chunk):
            raise ValueError('unsafe native AIUI chunk')
        check_native_ui_info(info, commit, {chunk: digest(regular(dest/chunk))})
    else:
        info = dict(line.split('=', 1) for line in regular(dest/'aiui/BUILD-INFO').decode().splitlines() if '=' in line)
        if not (dest/'aiui/index.html').is_file() or info.get('commit') != commit or info.get('base_path') != '/aiui/':
            raise ValueError('AIUI source/base-path mismatch')


def check_archive(root, archive, version, commit, architecture='x86_64'):
    radio = {'archipelago-runtime/radio-tools/' + name for name in
             ('archy-reticulum-daemon', 'archy-rnodeconf', 'archy-esptool')}
    checked_radio = set()
    verifier_name = 'archipelago-runtime/scripts/cosign-native.sh'
    verifier_checked = False
    expected = runtime_sources(root)
    external = prerequisite_files(root, architecture)
    vpn_ui = root / 'docker/nostr-vpn-ui/index.html'
    if vpn_ui.exists():
        expected['nostr-vpn/index.html'] = regular(vpn_ui)
    for name in ('archipelago-companion.apk', 'archipelago-companion.json'):
        expected['packages/' + name] = regular(root / 'neode-ui/public/packages' / name)
    native = (root / 'aiui/packages/app/src/NativeShell.vue').exists()
    required = set(expected) | set(external) | {'index.html', 'archipelago-runtime/RELEASE-PAYLOAD.json'}
    required |= {'NATIVE-AIUI.json'} if native else {'aiui/index.html', 'aiui/BUILD-INFO'}
    native_hashes = {}
    found = {}
    seen = set()
    with tarfile.open(archive, 'r|gz') as package:
        for member in package:
            name = member.name.removeprefix('./').rstrip('/') or '.'
            if name.startswith('/') or (name != '.' and any(p in ('', '.', '..') for p in name.split('/'))):
                raise ValueError('noncanonical archive path')
            if name in seen:
                raise ValueError(f'duplicate archive member: {name}')
            seen.add(name)
            check_member(name)
            if (name.startswith('archipelago-runtime/scripts/runtime-prerequisites/')
                    and member.isreg() and name not in external):
                raise ValueError('undeclared prerequisite archive member: ' + name)
            if not (member.isdir() or member.isreg()):
                raise ValueError(f'archive links/special files forbidden: {name}')
            if member.mode != (0o755 if member.isdir() else 0o644):
                raise ValueError(f'archive mode mismatch: {name}')
            if member.isreg() and Path(name).name in ('catalog.json', 'app-catalog.json', 'app-catalog-arm64.json', 'node-app-catalog.json'):
                if member.size > 16 * 1024 * 1024:
                    raise ValueError('oversize public app catalog')
                check_member(name, package.extractfile(member).read())
            member_raw = None
            if name == 'archipelago-runtime/scripts/cosign.pub':
                if not member.isreg() or member.size > 4096:
                    raise ValueError('invalid fleet public key member')
                member_raw = package.extractfile(member).read()
                if digest(member_raw) != image_verifier_inputs.PUBLIC_KEY_SHA256:
                    raise ValueError('unapproved fleet public key')
            if name == verifier_name:
                if not member.isreg() or member.size > 128 * 1024 * 1024:
                    raise ValueError('invalid native image verifier member')
                verifier_raw = package.extractfile(member).read()
                check_native_header(verifier_raw[:64], architecture)
                target = {'x86_64': 'amd64', 'aarch64': 'arm64'}[architecture]
                if digest(verifier_raw) != image_verifier_inputs.VERIFIER_SHA256[target]:
                    raise ValueError('unapproved native image verifier')
                verifier_checked = True
            if name in radio:
                if not member.isreg():
                    raise ValueError('native runtime tool must be a regular file')
                check_native_header(package.extractfile(member).read(64), architecture)
                checked_radio.add(name)
            if native and name == 'aiui/index.html':
                raise ValueError('standalone AIUI cannot accompany native Chat')
            if native and member.isreg() and name.endswith('.js'):
                if member.size > 64 * 1024 * 1024:
                    raise ValueError('oversize native frontend chunk')
                member_raw = package.extractfile(member).read()
                native_hashes[name] = digest(member_raw)
            if name in required:
                limit = (len(expected[name]) if name in expected else
                         (external[name][1] or 8 * 1024**2) if name in external else 16 * 1024 * 1024)
                if not member.isreg() or member.size > limit:
                    raise ValueError(f'archive type/size mismatch: {name}')
                found[name] = member_raw if member_raw is not None else package.extractfile(member).read()
                if name in expected and found[name] != expected[name]:
                    raise ValueError(f'archive source mismatch: {name}')
                if name in external:
                    sha, size = external[name]
                    if digest(found[name]) != sha or (size is not None and len(found[name]) != size):
                        raise ValueError('prerequisite archive hash/size mismatch: ' + name)
    if not verifier_checked:
        raise ValueError('archive missing native image verifier')
    if architecture == 'aarch64' and checked_radio != radio:
        raise ValueError('ARM archive missing native runtime tools')
    if required - found.keys():
        raise ValueError(f'archive missing payload: {sorted(required - found.keys())}')
    if json.loads(found['archipelago-runtime/RELEASE-PAYLOAD.json']) != declaration(root, version, commit, architecture):
        raise ValueError('runtime hash/version/source declaration mismatch')
    if native:
        check_native_ui_info(json.loads(found['NATIVE-AIUI.json']), commit, native_hashes)
    else:
        info = dict(line.split('=', 1) for line in found['aiui/BUILD-INFO'].decode().splitlines() if '=' in line)
        if info.get('commit') != commit or info.get('base_path') != '/aiui/':
            raise ValueError('AIUI source/base-path mismatch')


def check_native(path, architecture='x86_64'):
    with path.open('rb') as stream:
        header = stream.read(64)
    check_native_header(header, architecture)


def check_native_header(header, architecture='x86_64'):
    machine = {'x86_64': 62, 'aarch64': 183}[architecture]
    if (len(header) != 64 or header[:6] != b'\x7fELF\x02\x01'
            or struct.unpack_from('<H', header, 18)[0] != machine
            or struct.unpack_from('<H', header, 16)[0] not in (2, 3)):
        raise ValueError(f'backend is not a native {architecture} ELF executable')


def check_source(root, version):
    def git(*args):
        return subprocess.check_output(['git', '-C', str(root), *args], text=True).strip()
    if git('status', '--porcelain', '--untracked-files=all'):
        raise ValueError('release requires clean reviewed source, including untracked files')
    tag = f'refs/tags/v{version}'
    if git('cat-file', '-t', tag) != 'tag':
        raise ValueError('release requires an annotated tag')
    commit = git('rev-parse', 'HEAD')
    if git('rev-parse', tag + '^{commit}') != commit:
        raise ValueError('annotated tag does not target the build commit')
    import tomllib
    cargo = tomllib.loads((root / 'core/archipelago/Cargo.toml').read_text())
    npm = json.loads((root / 'neode-ui/package.json').read_text())
    if cargo['package']['version'] != version or npm['version'] != version:
        raise ValueError('source version mismatch')
    return commit


def check_companion(root):
    apk = root / 'neode-ui/public/packages/archipelago-companion.apk'
    metadata = json.loads(regular(apk.with_suffix('.json')))
    aapt = os.environ.get('AAPT', 'aapt')
    signer = os.environ.get('APKSIGNER', 'apksigner')
    badging = subprocess.check_output([aapt, 'dump', 'badging', str(apk)], text=True)
    match = re.search(r"^package: name='([^']+)' versionCode='([^']+)' versionName='([^']+)'", badging, re.M)
    if not match or int(match[2]) != metadata['versionCode'] or match[3] != metadata['versionName']:
        raise ValueError('APK actual version differs from node metadata')
    if match[1] != 'com.archipelago.app.debug':
        raise ValueError('APK package identity differs from the deployed companion')
    output = subprocess.check_output([signer, 'verify', '--verbose', '--min-sdk-version', '21', '--print-certs', str(apk)], text=True)
    for scheme in ('v1', 'v2', 'v3'):
        if not re.search(rf'^Verified using {scheme} scheme .*: true$', output, re.M):
            raise ValueError(f'APK missing verified {scheme} signature')
    certs = re.findall(r'^Signer #\d+ certificate SHA-256 digest: ([0-9a-f]+)$', output, re.M)
    if certs != ['d622e07e7f474246e8e2bcee828ca9bf6c6cdf9434c065c58fe89bb4eec2664d']:
        raise ValueError('APK signer continuity mismatch')
    return {'sha256': digest(regular(apk)), **metadata, 'package_name': match[1], 'certificate_sha256': certs[0]}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('action', choices=('stage', 'archive', 'native', 'companion', 'source', 'production', 'production-iso', 'build', 'ui'))
    parser.add_argument('path', nargs='?', type=Path)
    parser.add_argument('--root', type=Path, default=Path(__file__).resolve().parents[1])
    parser.add_argument('--version')
    parser.add_argument('--commit')
    parser.add_argument('--backend', type=Path)
    parser.add_argument('--prerequisite-bundle', type=Path)
    parser.add_argument('--architecture', choices=tuple(TARGETS), default='x86_64')
    args = parser.parse_args()
    try:
        if args.action in ('production', 'production-iso', 'build'):
            if not args.backend or not args.version:
                parser.error('production/build require --backend and --version')
            if args.action == 'build':
                appointment, _ = appointed_verifier()
                check_build(args.root, args.backend, args.version, appointment, args.architecture)
            else:
                verify_production(args.root, args.backend, args.version, args.path,
                                  iso=args.action == 'production-iso')
        elif args.action in ('stage', 'archive'):
            if not args.path or not args.version or not args.commit:
                parser.error('stage/archive require path, --version and --commit')
            if args.action == 'stage':
                stage(args.root, args.path, args.version, args.commit, args.architecture, args.prerequisite_bundle)
            else:
                check_archive(args.root, args.path, args.version, args.commit, args.architecture)
        elif args.action == 'ui':
            if not args.path or not args.commit:
                parser.error('ui requires path and --commit')
            check_ui(args.root, args.path, args.commit)
        elif args.action == 'source':
            print(check_source(args.root, args.version))
        elif args.action == 'native':
            check_native(args.path, args.architecture)
        else:
            print(json.dumps(check_companion(args.root), sort_keys=True))
    except (OSError, ValueError, KeyError, tarfile.TarError, subprocess.CalledProcessError) as error:
        parser.exit(1, f'FAIL: {error}\n')


if __name__ == '__main__':
    main()
