import importlib.util
import json
from pathlib import Path
import re
import unittest

import yaml


ROOT = Path(__file__).resolve().parents[2]
spec = importlib.util.spec_from_file_location("generate_app_catalog", ROOT / "scripts/generate-app-catalog.py")
generator = importlib.util.module_from_spec(spec)
spec.loader.exec_module(generator)


class SecondaryHttpsUiPorts(unittest.TestCase):
    def test_pine_redirect_destination_is_in_generated_fips_ports(self):
        pine = yaml.safe_load((ROOT / "apps/pine/manifest.yml").read_text())["app"]
        self.assertEqual(generator.manifest_launch_port(pine), 10380)
        self.assertEqual(generator.manifest_secondary_https_ui_ports(pine), [10381])
        generated = (ROOT / "core/archipelago/src/fips/app_ports.rs").read_text()
        self.assertIn("    10380,\n    10381,\n", generated)
        host_policy = json.loads((ROOT / "image-recipe/host-policy/app-ports.json").read_text())
        self.assertEqual(host_policy, [int(port) for port in
                         re.findall(r"^    (\d+),$", generated, re.M)])
        self.assertIn(10381, host_policy)

    def test_secondary_port_needs_matching_https_ui_and_public_tcp_mapping(self):
        app = {
            "interfaces": {
                "secure": {"type": "ui", "protocol": "https", "port": 10381},
                "api": {"type": "api", "protocol": "https", "port": 10382},
            },
            "ports": [
                {"host": 10381, "protocol": "tcp", "auth": "none"},
                {"host": 10382, "protocol": "tcp", "auth": "none"},
            ],
        }
        self.assertEqual(generator.manifest_secondary_https_ui_ports(app), [10381])
        for change in (
            {"protocol": "udp"},
            {"auth": "local"},
            {"bind": "127.0.0.1"},
            {"host": 10383},
        ):
            candidate = {**app, "ports": [{**app["ports"][0], **change}]}
            self.assertEqual(generator.manifest_secondary_https_ui_ports(candidate), [])
        app["interfaces"]["secure"]["protocol"] = "http"
        self.assertEqual(generator.manifest_secondary_https_ui_ports(app), [])


if __name__ == "__main__":
    unittest.main()
