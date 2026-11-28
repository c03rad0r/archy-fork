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


def store_policy(path: Path | None = None):
    """Read the shared UI classification data; refuse an unknown predicate shape."""
    path = path or Path(__file__).resolve().parents[1] / "neode-ui/src/views/apps/serviceNames.ts"
    source = re.sub(r"//[^\n]*", "", path.read_text())
    def names(name):
        match = re.search(r"export const " + name + r" = new Set\(\[(.*?)\]\)", source, re.S)
        if not match:
            raise ValueError("missing UI store classification: " + name)
        body = match.group(1)
        values = re.findall(r"'([^']+)'", body)
        if re.sub(r"'[^']+'|[\s,]", "", body):
            raise ValueError("unsupported UI store classification syntax")
        return set(values)
    services, internal = names("SERVICE_NAMES"), names("NODE_INTERNAL_IDS")
    body = re.search(r"export function isServiceContainer\(id: string\): boolean \{(.*?)\n\}", source, re.S)
    if not body or 'return !isServiceContainer(id) && !NODE_INTERNAL_IDS.has(id)' not in source:
        raise ValueError("unsupported UI store visibility predicate")
    body = body.group(1)
    residual = re.sub(r"if \(SERVICE_NAMES\.has\(id\)\) return true", "", body)
    residual = re.sub(r"if \(id\.(?:startsWith|endsWith)\('[^']+'\)\) return true", "", residual)
    residual = re.sub(r"if \(/.*?/\.test\(id\)\) return true", "", residual)
    residual = residual.replace("return false", "")
    if residual.strip():
        raise ValueError("unsupported UI store visibility branch")
    prefixes = re.findall(r"id\.startsWith\('([^']+)'\)", body)
    suffixes = re.findall(r"id\.endsWith\('([^']+)'\)", body)
    pattern = re.search(r"if \(/(.*?)/\.test\(id\)\) return true", body)
    aliases = re.search(r"const id = \[(.*?)\]\.includes\(app.id\) \? '([^']+)' : app.id", source)
    if not pattern or not aliases:
        raise ValueError("unsupported UI store pattern/alias predicate")
    suffix_pattern = re.compile(pattern.group(1))
    alias_ids = re.findall(r"'([^']+)'", aliases.group(1))
    def visible(app_id):
        return (app_id not in services and app_id not in internal
                and not any(app_id.startswith(p) for p in prefixes)
                and not any(app_id.endswith(p) for p in suffixes)
                and not suffix_pattern.search(app_id))
    def canonical(app_id):
        return aliases.group(2) if app_id in alias_ids else app_id
    return visible, canonical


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


def selected_signed_manifest(entry: dict) -> dict | None:
    # Match the daemon's current capability selection; unsupported future
    # variants cannot supply install authority to this release.
    supported = {"runtime-migration-backup-v1", "npm-legacy-host-gateway-v1"}
    for variant in reversed(entry.get("manifest_variants", [])):
        requires = variant.get("requires", [])
        if requires and all(capability in supported for capability in requires):
            value = variant.get("manifest")
            return value if isinstance(value, dict) else None
    value = entry.get("manifest")
    return value if isinstance(value, dict) else None


def check(public: dict, signed: dict, apps_dir: Path, architecture: str = "x86_64") -> list[str]:
    errors: list[str] = []
    visible, canonical = store_policy()
    if architecture not in ("x86_64", "aarch64"):
        return ["unsupported catalog architecture"]
    if signed.get("architecture", "x86_64") != architecture:
        errors.append("signed catalog architecture does not match release")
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
                elif selected_signed_manifest(entries[app_id]) is None:
                    errors.append(f"{app_id}: image has no usable embedded signed manifest")
                check_ref(app_id, "manifest", image)
            elif not container.get("build"):
                errors.append(f"{app_id}: no image or local build")
            entry = entries.get(app_id, {})
            # resolve_catalog_image returns immediately without container.image;
            # the Build branch uses its source context/tag, never these overrides.
            if image:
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

    # The UI derives install authority from signed entries, including new IDs
    # absent from bundled presentation copy. ARM must not inherit x86 offers.
    if architecture == "x86_64":
        for item in public.get("apps", []):
            if visible(item["id"]):
                visit(canonical(item["id"]))
    for app_id in entries:
        if visible(app_id):
            visit(canonical(app_id))
    return errors


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--public", type=Path, default=Path("neode-ui/public/catalog.json"))
    parser.add_argument("--signed", type=Path, default=Path("releases/runtime-migration-v1/app-catalog.json"))
    parser.add_argument("--apps-dir", type=Path, default=Path("apps"))
    parser.add_argument("--architecture", choices=("x86_64", "aarch64"), default="x86_64")
    args = parser.parse_args()
    errors = check(json.loads(args.public.read_text()), json.loads(args.signed.read_text()), args.apps_dir, args.architecture)
    for error in errors:
        print(error)
    print(f"public_app_store_trust: {len(errors)} error(s)")
    return 1 if errors else 0


if __name__ == "__main__":
    raise SystemExit(main())
