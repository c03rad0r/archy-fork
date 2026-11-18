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

    def test_arm_checks_signed_offers_not_x86_presentation_copy(self):
        image = "registry.example/native@sha256:" + "a" * 64
        signed = {"architecture": "aarch64", "signature": "fixture", "signed_by": "fixture",
                  "apps": {"native": {"manifest": {"app": {"id": "native", "container": {"image": image}}}}}}
        with tempfile.TemporaryDirectory() as path:
            public = {"apps": [{"id": "x86-only"}]}
            self.assertEqual(gate.check(public, signed, Path(path), "aarch64"), [])
            self.assertTrue(any("architecture" in e for e in gate.check(public, signed, Path(path))))
            signed["apps"]["native"]["manifest"]["app"]["container"]["image"] = "registry.example/native:latest"
            self.assertTrue(any("native: manifest" in e for e in gate.check(public, signed, Path(path), "aarch64")))

    def test_digest_pin_with_disk_only_or_future_manifest_is_not_authority(self):
        image = "registry.example/demo@sha256:" + "a" * 64
        manifest = {"app": {"id": "demo", "container": {"image": image}}}
        signed = {"signature": "fixture", "signed_by": "fixture", "apps": {"demo": {"image": image}}}
        with tempfile.TemporaryDirectory() as path:
            apps = Path(path)
            (apps / "demo").mkdir()
            (apps / "demo/manifest.yml").write_text(f"app:\n  id: demo\n  container:\n    image: {image}\n")
            for variant in (None, {"requires": ["future-runtime"], "manifest": manifest},
                            {"requires": [], "manifest": manifest}):
                signed["apps"]["demo"]["manifest_variants"] = [] if variant is None else [variant]
                self.assertTrue(any("usable embedded" in e for e in gate.check({"apps": []}, signed, apps)))
            signed["apps"]["demo"]["manifest_variants"] = [{"requires": ["npm-legacy-host-gateway-v1"], "manifest": manifest}]
            self.assertEqual(gate.check({"apps": []}, signed, apps), [])
            signed["apps"]["demo"]["manifest_variants"] = []
            signed["apps"]["demo"]["manifest"] = manifest
            self.assertEqual(gate.check({"apps": []}, signed, apps), [])

    def test_ui_hidden_aliases_and_build_only_images_match_runtime(self):
        image = "registry.example/btcpay@sha256:" + "a" * 64
        signed = {"signature": "fixture", "signed_by": "fixture", "apps": {
            "aiui": {"manifest": {"app": {"id": "aiui", "container": {"image": "localhost/aiui:internal"}}}},
            "btcpay": {"image": "registry.example/old-alias:latest"},
            "btcpay-server": {"manifest": {"app": {"id": "btcpay-server", "container": {"image": image},
                            "dependencies": [{"app_id": "bitcoin-ui"}]}}},
            "bitcoin-ui": {"image": "registry.example/stale-ui:tag", "manifest": {"app": {
                "id": "bitcoin-ui", "container": {"build": {"context": ".", "tag": "localhost/ui:local"}}}}},
        }}
        with tempfile.TemporaryDirectory() as path:
            public = {"apps": [{"id": "aiui"}, {"id": "btcpay"}, {"id": "bitcoin-ui"}]}
            self.assertEqual(gate.check(public, signed, Path(path)), [])
            # Hidden components still need proof when a displayed app pulls them.
            signed["apps"]["bitcoin-ui"]["manifest"]["app"]["container"] = {"image": "registry.example/ui:bad"}
            self.assertTrue(any("bitcoin-ui: manifest" in e for e in gate.check(public, signed, Path(path))))

    def test_visibility_data_is_loaded_from_shared_ui_policy(self):
        visible, canonical = gate.store_policy()
        for app_id in ("aiui", "router", "core-lightning", "bitcoin-ui", "lnd-tor", "example-postgres", "archy-new", "indeedhub-build_new"):
            self.assertFalse(visible(app_id), app_id)
        for app_id in ("datum", "gashboard", "podsteadr", "podsteadr-player", "new-signed-app"):
            self.assertTrue(visible(app_id), app_id)
        self.assertEqual(canonical("btcpay"), "btcpay-server")
        self.assertEqual(canonical("btcpayserver"), "btcpay-server")

    def test_signed_only_offers_cannot_escape_the_gate(self):
        signed = {"signature": "fixture", "signed_by": "fixture", "apps": {
            "new-app": {"manifest": {"app": {"id": "new-app", "container": {"image": "registry.example/new:latest"}}}}}}
        with tempfile.TemporaryDirectory() as path:
            self.assertTrue(any("new-app: manifest" in e for e in gate.check({"apps": []}, signed, Path(path))))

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
