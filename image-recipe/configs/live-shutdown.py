#!/usr/bin/python3
"""Prepare the live installer's RAM exitrd using its own systemd shutdown engine."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import tempfile

ENGINE = Path('/usr/lib/systemd/systemd-shutdown')
TEMPLATE = Path('/usr/lib/archipelago/live-shutdown-root')


def digest(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def build(dest):
    dest.parent.mkdir(parents=True, exist_ok=True)
    dest.mkdir(mode=0o755)  # Refuse stale or partially generated input.
    result = subprocess.run(['ldd', str(ENGINE)], check=True, capture_output=True,
                            text=True, env={'PATH': '/usr/bin:/bin', 'LC_ALL': 'C'})
    if 'not found' in result.stdout:
        raise ValueError('shutdown engine has an unresolved shared library')
    paths = {ENGINE, *(Path(p) for p in re.findall(r'(/[^\s()]+)', result.stdout))}
    manifest = {}
    for path in sorted(paths):
        if not path.is_file() or not str(path).startswith(('/lib/', '/lib64/', '/usr/lib/')):
            raise ValueError(f'unexpected shutdown dependency: {path}')
        relative = str(path).lstrip('/')
        target = dest / relative
        target.parent.mkdir(parents=True, exist_ok=True)
        # Retain the loader's lookup name but materialize its actual bytes.
        shutil.copyfile(path, target)
        target.chmod(0o755 if os.access(path, os.X_OK) else 0o644)
        manifest[relative] = digest(target)
    (dest / 'etc').mkdir(exist_ok=True)
    (dest / 'etc/initrd-release').write_text('ID=archipelago-live-shutdown\n')
    manifest['etc/initrd-release'] = digest(dest / 'etc/initrd-release')
    (dest / 'shutdown').symlink_to(str(ENGINE).lstrip('/'))
    (dest / 'manifest.json').write_text(json.dumps(manifest, sort_keys=True) + '\n')


def activate(template=TEMPLATE, destination=Path('/run/initramfs'), executable_ram=False):
    if os.geteuid() != 0:
        raise PermissionError('live shutdown preparation requires root')
    manifest = json.loads((template / 'manifest.json').read_text())
    for relative, expected in manifest.items():
        path = Path(relative)
        if path.is_absolute() or '..' in path.parts or digest(template / path) != expected:
            raise ValueError('shutdown dependency hash/path mismatch')
    if (template / 'shutdown').readlink() != Path(str(ENGINE).lstrip('/')):
        raise ValueError('unexpected shutdown entry point')
    if destination.is_symlink():
        raise ValueError('shutdown destination must not be a symlink')
    if destination.exists():
        if (destination / 'manifest.json').is_file() and (destination / 'manifest.json').read_bytes() == (template / 'manifest.json').read_bytes():
            if all(digest(destination / p) == h for p, h in manifest.items()) and (destination / 'shutdown').readlink() == Path(str(ENGINE).lstrip('/')):
                if executable_ram and not os.access(destination / 'shutdown', os.X_OK):
                    raise ValueError('existing shutdown initrd is not executable')
                return
        # Never replace another initrd's storage teardown environment.
        if any(destination.iterdir()):
            raise ValueError('existing shutdown initrd belongs to another producer')
    staging = Path(tempfile.mkdtemp(prefix='.archy-exitrd-', dir=destination.parent))
    mounted = False
    try:
        if executable_ram:
            subprocess.run(['mount', '-t', 'tmpfs', '-o', 'nodev,nosuid,mode=0755,size=32M',
                            'archy-live-exitrd', str(staging)], check=True)
            mounted = True
        shutil.copytree(template, staging, dirs_exist_ok=True, symlinks=True)
        staging.chmod(0o755)
        if executable_ram:
            destination.mkdir(mode=0o755, exist_ok=True)
            subprocess.run(['mount', '--bind', str(staging), str(destination)], check=True)
            subprocess.run(['umount', str(staging)], check=True)
            mounted = False
        else:
            os.replace(staging, destination)
    finally:
        if mounted:
            subprocess.run(['umount', str(staging)], check=True)
        if staging.exists():
            shutil.rmtree(staging)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('action', choices=['build', 'activate'])
    parser.add_argument('--destination', type=Path)
    args = parser.parse_args()
    if args.action == 'build':
        build(args.destination or TEMPLATE)
    else:
        if 'boot=live' not in Path('/proc/cmdline').read_text().split():
            raise SystemExit('live shutdown preparation is only for the live installer')
        activate(destination=args.destination or Path('/run/initramfs'), executable_ram=True)
