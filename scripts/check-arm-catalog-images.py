#!/usr/bin/env python3
"""Read-only ARM catalog signing preflight; installed acceptance stays separate."""
import argparse
import hashlib
import json
import re
import subprocess
from pathlib import Path

INDEX_TYPES = {'application/vnd.oci.image.index.v1+json',
               'application/vnd.docker.distribution.manifest.list.v2+json'}
IMAGE_TYPES = {'application/vnd.oci.image.manifest.v1+json',
               'application/vnd.docker.distribution.manifest.v2+json'}
DIGEST = re.compile(r'sha256:[0-9a-f]{64}\Z')
# Digest-only refs avoid ambiguous tag+digest normalization in manifest inspect.
REFERENCE = re.compile(r'([a-z0-9](?:[a-z0-9.-]*[a-z0-9])?)(?::([0-9]{1,5}))?/'
                       r'[a-z0-9]+(?:[._-]+[a-z0-9]+)*(?:/[a-z0-9]+(?:[._-]+[a-z0-9]+)*)*'
                       r'@sha256:[0-9a-f]{64}\Z')


def native_descriptor(index):
    if not isinstance(index, dict) or index.get('schemaVersion') != 2 or index.get('mediaType') not in INDEX_TYPES:
        raise ValueError('ARM catalog requires an OCI index or Docker manifest list')
    manifests = index.get('manifests')
    if not isinstance(manifests, list):
        raise ValueError('invalid image index descriptors')
    arm = [item for item in manifests if isinstance(item, dict)
           and isinstance(item.get('platform'), dict)
           and item['platform'].get('os') == 'linux'
           and item['platform'].get('architecture') == 'arm64']
    if len(arm) != 1:
        raise ValueError('index must have exactly one Linux ARM64 descriptor')
    item = arm[0]
    if (item['platform'].get('variant', '') not in ('', 'v8')
            or item.get('mediaType') not in IMAGE_TYPES
            or not isinstance(item.get('digest'), str)
            or not DIGEST.fullmatch(item['digest'])
            or type(item.get('size')) is not int
            or not 0 < item['size'] <= 2**64 - 1):
        raise ValueError('invalid or unsupported ARM64 image descriptor')
    return item


def catalog_images(catalog):
    if catalog.get('architecture') != 'aarch64':
        raise ValueError('ARM catalog must explicitly authorize aarch64')
    apps = catalog.get('apps')
    if not isinstance(apps, dict) or not apps:
        raise ValueError('ARM catalog must contain qualified native entries')
    refs = set()
    def add(image):
        match = REFERENCE.fullmatch(image) if isinstance(image, str) else None
        if (not match or ('.' not in match[1] and match[1] != 'localhost' and not match[2])
                or (match[2] and not 0 < int(match[2]) <= 65535)):
            raise ValueError('catalog images require explicit registry/digest-only SHA256 references')
        refs.add(image)
    for app_id, entry in apps.items():
        if not isinstance(entry, dict):
            raise ValueError(f'invalid app entry: {app_id}')
        container = entry.get('manifest', {}).get('app', {}).get('container', {})
        if not container.get('image') or container.get('build') is not None:
            raise ValueError(f'{app_id}: ARM publication requires an immutable native image manifest')
        add(container['image'])
        if entry.get('image') is not None:
            add(entry['image'])
        if entry.get('images') is not None:
            if not isinstance(entry['images'], dict):
                raise ValueError(f'{app_id}: invalid stack image map')
            for image in entry['images'].values():
                add(image)
        for version in entry.get('versions', []):
            if not isinstance(version, dict) or not version.get('image'):
                raise ValueError(f'{app_id}: every selectable version requires an immutable image')
            add(version['image'])
    return sorted(refs)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('catalog', type=Path)
    args = parser.parse_args()
    raw = args.catalog.read_bytes()
    catalog = json.loads(raw)
    from release_payload import check_catalog
    check_catalog(catalog)
    admitted = {}
    for image in catalog_images(catalog):
        result = subprocess.run(['podman', 'manifest', 'inspect', '--tls-verify=true', image],
                                check=True, capture_output=True, timeout=60)
        admitted[image] = native_descriptor(json.loads(result.stdout))
    print(json.dumps({'catalog_sha256': hashlib.sha256(raw).hexdigest(),
                      'architecture': 'aarch64', 'native_descriptors': admitted,
                      'scope': 'Registry platform preflight only; signature and installed acceptance separate'}, indent=2))


if __name__ == '__main__':
    main()
