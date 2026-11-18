#!/usr/bin/env python3
"""Fail release qualification when a displayed app cannot pass image trust.

The catalog's detached release-root signature is checked separately by
release_payload.verify_release_catalog. This checks the contents it authorizes.
Actual pulls and app installation remain required ISO/OTA acceptance checks.
"""

from __future__ import annotations

import argparse
import json
import re
from pathlib import Path

import yaml


DIGEST_REF = re.compile(r"^(?:[^\s/@.]+\.[^\s/@]+|[^\s/@]+:[^\s/@]+|localhost)/[^\s@]+@sha256:[0-9a-f]{64}$")


def manifests_for(app_id: str, entries: dict, apps_dir: Path) -> list[dict]:
    entry = entries.get(app_id, {})
    catalog_manifests = [entry.get("manifest")]
    catalog_manifests += [v.get("manifest") for v in entry.get("manifest_variants", [])]
    catalog_manifests = [m for m in catalog_manifests if isinstance(m, dict)]
    if catalog_manifests:
        return catalog_manifests
    path = apps_dir / app_id / "manifest.yml"
    if path.is_file():
        return [yaml.safe_load(path.read_text())]
    return []


def check(public: dict, signed: dict, apps_dir: Path) -> list[str]:
    errors: list[str] = []
    entries = signed.get("apps", {})
    if not signed.get("signature") or not signed.get("signed_by"):
        errors.append("release catalog is unsigned")
    seen: set[str] = set()

    def check_ref(app_id: str, source: str, image: str) -> None:
        if DIGEST_REF.fullmatch(image):
            return
        errors.append(f"{app_id}: {source} image is not an immutable registry digest")

    def visit(app_id: str) -> None:
        if app_id in seen:
            return
        seen.add(app_id)
        manifests = manifests_for(app_id, entries, apps_dir)
        if not manifests:
            errors.append(f"{app_id}: no signed catalog or disk manifest")
            return
        for manifest in manifests:
            app = manifest.get("app", {})
            if app.get("id") != app_id:
                errors.append(f"{app_id}: manifest ID mismatch")
                continue
            container = app.get("container", {})
            image = container.get("image")
            if image:
                if app_id not in entries:
                    errors.append(f"{app_id}: image has no signed catalog entry")
                check_ref(app_id, "manifest", image)
            elif not container.get("build"):
                errors.append(f"{app_id}: no image or local build")
            entry = entries.get(app_id, {})
            if entry.get("image"):
                check_ref(app_id, "catalog primary", entry["image"])
            for name, ref in (entry.get("images") or {}).items():
                check_ref(app_id, f"catalog stack {name}", ref)
            for version in entry.get("versions", []):
                if version.get("image"):
                    check_ref(app_id, f"catalog version {version.get('version')}", version["image"])
                else:
                    errors.append(f"{app_id}: catalog version {version.get('version')} has no immutable image")
            for dependency in app.get("dependencies", []):
                if isinstance(dependency, dict) and dependency.get("app_id"):
                    visit(dependency["app_id"])

    for item in public.get("apps", []):
        visit(item["id"])
    return errors


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--public", type=Path, default=Path("neode-ui/public/catalog.json"))
    parser.add_argument("--signed", type=Path, default=Path("releases/app-catalog.json"))
    parser.add_argument("--apps-dir", type=Path, default=Path("apps"))
    args = parser.parse_args()
    errors = check(json.loads(args.public.read_text()), json.loads(args.signed.read_text()), args.apps_dir)
    for error in errors:
        print(error)
    print(f"public_app_store_trust: {len(errors)} error(s)")
    return 1 if errors else 0


if __name__ == "__main__":
    raise SystemExit(main())
