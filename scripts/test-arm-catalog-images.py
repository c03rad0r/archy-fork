import copy
import importlib.util
from pathlib import Path
import unittest

spec = importlib.util.spec_from_file_location('arm_catalog', Path(__file__).with_name('check-arm-catalog-images.py'))
module = importlib.util.module_from_spec(spec)
spec.loader.exec_module(module)
REF = 'registry.example/native@sha256:' + 'a' * 64


def catalog():
    return {'architecture': 'aarch64', 'apps': {'native': {'image': REF,
        'manifest': {'app': {'container': {'image': REF}}}}}}


def index():
    return {'schemaVersion': 2, 'mediaType': 'application/vnd.oci.image.index.v1+json',
        'manifests': [{'mediaType': 'application/vnd.oci.image.manifest.v1+json',
            'digest': 'sha256:'+'b'*64, 'size': 100,
            'platform': {'architecture': 'arm64', 'os': 'linux', 'variant': 'v8'}}]}


class Admission(unittest.TestCase):
    def test_native_immutable_catalog(self):
        self.assertEqual(module.catalog_images(catalog()), [REF])
        self.assertEqual(module.native_descriptor(index())['digest'], 'sha256:'+'b'*64)

    def test_missing_wrong_arch_and_mutable_refs_refused(self):
        for arch in (None, 'x86_64', 'arm64'):
            raw = catalog(); raw['architecture'] = arch
            with self.assertRaises(ValueError): module.catalog_images(raw)
        for ref in ('registry.example/native:1', REF[:-1], REF+'x', '--help@sha256:'+'a'*64,
                    'https://'+REF, '-'+REF, 'library/native@sha256:'+'a'*64,
                    'registry.example:99999/native@sha256:'+'a'*64,
                    'registry.example/native:1@sha256:'+'a'*64):
            raw = catalog(); raw['apps']['native']['image'] = ref
            with self.assertRaises(ValueError): module.catalog_images(raw)

    def test_every_version_and_stack_component_is_checked(self):
        for field, value in [('images', {'dependency': 'registry.example/mutable:1'}),
                             ('versions', [{'version': '1'}])]:
            raw = catalog(); raw['apps']['native'][field] = value
            with self.assertRaises(ValueError): module.catalog_images(raw)

    def test_build_only_and_empty_catalog_refused(self):
        raw = catalog(); raw['apps']['native']['manifest']['app']['container']['build'] = {}
        with self.assertRaises(ValueError): module.catalog_images(raw)
        with self.assertRaises(ValueError): module.catalog_images({'architecture': 'aarch64', 'apps': {}})

    def test_foreign_ambiguous_and_unsupported_variants_refused(self):
        for platform in ({'architecture':'amd64','os':'linux'}, {'architecture':'arm64','os':'windows'},
                         {'architecture':'arm64','os':'linux','variant':'v9'}, {'architecture':'arm64','os':'linux','variant':None}):
            raw=index(); raw['manifests'][0]['platform']=platform
            with self.assertRaises(ValueError): module.native_descriptor(raw)
        raw=index(); raw['manifests'].append(copy.deepcopy(raw['manifests'][0]))
        with self.assertRaises(ValueError): module.native_descriptor(raw)

    def test_malformed_descriptor_and_single_image_refused(self):
        for key, value in [('size',True),('size',0),('digest','sha256:bad'),('mediaType',next(iter(module.INDEX_TYPES)))]:
            raw=index(); raw['manifests'][0][key]=value
            with self.assertRaises(ValueError): module.native_descriptor(raw)
        with self.assertRaises(ValueError): module.native_descriptor(index()['manifests'][0])


if __name__ == '__main__': unittest.main()
