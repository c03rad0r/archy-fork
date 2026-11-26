#!/usr/bin/env python3
"""Pin the reviewed native verifier and approved public-only fleet trust root."""
import hashlib
from pathlib import Path
import struct

PUBLIC_KEY_SHA256 = 'a5338686c3c831b1b0a13b7bc99c416fb5fc69c735042b04934f2586c7ef02fc'
# Debian authenticated APT cosign 2.5.0-2+b4; these are extracted ELF hashes.
VERIFIER_SHA256 = {
    'amd64': '4fed14e55f861dc2ca99a76f43609da58f3f8f1b8159166f751e9d2f6680287a',
    'arm64': 'bbdb4fb5d3dfc525df8016efb9de0c940a9511f82451d69ce18864ebe8a3e4fb',
}

def validate(binary, public_key, architecture):
    if architecture not in VERIFIER_SHA256:
        raise ValueError('unsupported verifier architecture')
    for path in (binary, public_key):
        if path.is_symlink() or not path.is_file():
            raise ValueError('verifier inputs must be regular files')
    key = public_key.read_bytes()
    if hashlib.sha256(key).hexdigest() != PUBLIC_KEY_SHA256:
        raise ValueError('fleet public key differs from approved trust root')
    if not key.startswith(b'-----BEGIN PUBLIC KEY-----\n') or b'PRIVATE' in key:
        raise ValueError('only the approved public key may be provisioned')
    with binary.open('rb') as stream:
        header = stream.read(64); stream.seek(0)
        digest = hashlib.file_digest(stream, 'sha256').hexdigest()
    machine = {'amd64': 62, 'arm64': 183}[architecture]
    if len(header) != 64 or header[:6] != b'\x7fELF\x02\x01' or struct.unpack_from('<H', header, 18)[0] != machine:
        raise ValueError('verifier is not the selected native ELF')
    if digest != VERIFIER_SHA256[architecture]:
        raise ValueError('verifier differs from qualified Debian input')


def require_root_custody(path):
    for entry in (path, *path.parents):
        info=entry.lstat()
        if entry.is_symlink() or info.st_uid != 0 or info.st_mode & 0o022:
            raise ValueError('image verifier inputs require immutable root custody')

if __name__ == '__main__':
    import argparse
    p=argparse.ArgumentParser(description=__doc__)
    p.add_argument('--installed',action='store_true',required=True)
    p.parse_args()
    import os
    architecture={'x86_64':'amd64','aarch64':'arm64'}.get(os.uname().machine)
    binary=Path('/opt/archipelago/scripts/cosign-native.sh')
    public_key=Path('/opt/archipelago/scripts/cosign.pub')
    require_root_custody(binary); require_root_custody(public_key)
    validate(binary,public_key,architecture)
