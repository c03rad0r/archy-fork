"""Release gate fixtures for the images a visible App Store entry can pull."""

import importlib.util
from pathlib import Path
import tempfile
import unittest


SPEC = importlib.util.spec_from_file_location(
    "public_app_store_trust",
    Path(__file__).resolve().parents[1] / "check-public-app-store-trust.py",
)
gate = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(gate)


class PublicAppStoreTrustTests(unittest.TestCase):
    def test_catalog_overrides_versions_and_dependencies_must_be_pinned(self):
        image = "registry.example/demo@sha256:" + "a" * 64
        dependency = "registry.example/dependency@sha256:" + "b" * 64
        public = {"apps": [{"id": "demo"}]}
        signed = {
            "signature": "fixture", "signed_by": "fixture",
            "apps": {
                "demo": {
                    "image": image,
                    "images": {"worker": image},
                    "versions": [{"version": "1", "image": image}],
                    "manifest": {"app": {"id": "demo", "container": {"image": image},
                                         "dependencies": [{"app_id": "dependency"}]}},
                },
                "dependency": {
                    "manifest": {"app": {"id": "dependency", "container": {"image": dependency}}},
                },
            },
        }
        with tempfile.TemporaryDirectory() as path:
            apps = Path(path)
            self.assertEqual(gate.check(public, signed, apps), [])
            signed["apps"]["demo"]["images"]["worker"] = "registry.example/worker:latest"
            signed["apps"]["demo"]["versions"][0]["image"] = "registry.example/demo:1"
            errors = gate.check(public, signed, apps)
            self.assertTrue(any("catalog stack worker" in error for error in errors))
            self.assertTrue(any("catalog version 1" in error for error in errors))
            signed["apps"].pop("dependency")
            self.assertTrue(any("dependency: no signed catalog or disk manifest" in error
                                for error in gate.check(public, signed, apps)))

    def test_local_build_is_allowed_but_image_without_catalog_entry_is_not(self):
        public = {"apps": [{"id": "built"}, {"id": "missing"}]}
        signed = {"signature": "fixture", "signed_by": "fixture", "apps": {}}
        with tempfile.TemporaryDirectory() as path:
            apps = Path(path)
            for app, source in (("built", "build: {context: .}"),
                                ("missing", "image: registry.example/missing:1")):
                folder = apps / app
                folder.mkdir()
                (folder / "manifest.yml").write_text(
                    f"app:\n  id: {app}\n  container:\n    {source}\n"
                )
            errors = gate.check(public, signed, apps)
            self.assertFalse(any(error.startswith("built:") for error in errors))
            self.assertTrue(any("missing: image has no signed catalog entry" in error
                                for error in errors))


if __name__ == "__main__":
    unittest.main()
