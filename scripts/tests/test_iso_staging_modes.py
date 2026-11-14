#!/usr/bin/env python3
"""Regress the r3 ISO mode failure without building an image."""

import os
from pathlib import Path
import subprocess
import tempfile
import unittest


BUILDER = Path(__file__).resolve().parents[2] / "image-recipe/_archived/build-auto-installer-iso.sh"


def stage_mode(policy: str) -> tuple[int, int, int]:
    with tempfile.TemporaryDirectory() as temporary:
        stage = Path(temporary) / "installer-iso"
        script = ('umask 077\n' + policy + '\n'
                  'mkdir -p "$ISO_STAGE/live" "$ISO_STAGE/archipelago"\n'
                  'printf kernel > "$ISO_STAGE/live/vmlinuz"\n')
        subprocess.run(["bash", "-eu", "-c", script],
                       env={**os.environ, "ISO_STAGE": str(stage)}, check=True)
        return tuple(path.stat().st_mode & 0o777 for path in
                     (stage, stage / "live", stage / "live/vmlinuz"))


class IsoStagingModesTest(unittest.TestCase):
    def test_public_stage_is_readable_under_private_parent_umask(self) -> None:
        source = BUILDER.read_text()
        anchor = 'INSTALLER_ISO="$WORK_DIR/installer-iso"'
        before = source[:source.index(anchor)]
        policy = before.splitlines()[-1]
        self.assertEqual(policy, "umask 022")
        self.assertEqual(stage_mode(""), (0o700, 0o700, 0o600))
        self.assertEqual(stage_mode(policy), (0o755, 0o755, 0o644))

    def test_private_build_precedes_public_iso_staging(self) -> None:
        source = BUILDER.read_text()
        self.assertLess(source.index('if [ "$(tar --occurrence=1 -tvf "$ROOTFS_TAR" .'),
                        source.index('umask 022\nINSTALLER_ISO='))
        self.assertLess(source.index('umask 022\nINSTALLER_ISO='),
                        source.index('xorriso -as mkisofs'))
        self.assertLess(source.index('normalize_public_iso_tree "$INSTALLER_ISO"'),
                        source.index('if [ ! -f "$EFI_IMG" ]; then'))
        subprocess.run(["bash", "-n", str(BUILDER)], check=True)

    def test_private_copied_inputs_become_public_without_changing_inputs(self) -> None:
        source = BUILDER.read_text()
        function = source.split('normalize_public_iso_tree() {\n', 1)[1].split('\n}\n', 1)[0]
        function = 'normalize_public_iso_tree() {\n' + function + '\n}\n'
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            private = root / "private"
            stage = root / "installer-iso"
            private.mkdir(mode=0o700)
            (private / "web-ui").mkdir(mode=0o700)
            inputs = {
                "vmlinuz": (b"kernel", 0o600),
                "rootfs.tar": (b"archive contents stay byte exact", 0o600),
                "auto-install.sh": (b"#!/bin/sh\nexit 0\n", 0o700),
                "web-ui/index.html": (b"<html>ready</html>", 0o600),
            }
            for name, (payload, mode) in inputs.items():
                path = private / name
                path.write_bytes(payload)
                path.chmod(mode)
            commands = (
                'umask 077\n'
                'mkdir -p "$ISO_STAGE/live" "$ISO_STAGE/archipelago"\n'
                'cp "$PRIVATE/vmlinuz" "$ISO_STAGE/live/vmlinuz"\n'
                'cp "$PRIVATE/rootfs.tar" "$ISO_STAGE/archipelago/rootfs.tar"\n'
                'cp "$PRIVATE/auto-install.sh" "$ISO_STAGE/auto-install.sh"\n'
                'cp -a "$PRIVATE/web-ui" "$ISO_STAGE/archipelago/web-ui"\n'
                'test "$(stat -c %a "$ISO_STAGE/live/vmlinuz")" = 600\n'
                'test "$(stat -c %a "$ISO_STAGE/archipelago/web-ui")" = 700\n'
                + function + 'normalize_public_iso_tree "$ISO_STAGE"\n'
            )
            subprocess.run(["bash", "-eu", "-c", commands], check=True,
                           env={**os.environ, "ISO_STAGE": str(stage), "PRIVATE": str(private)})
            for directory in (stage, stage / "live", stage / "archipelago",
                              stage / "archipelago/web-ui"):
                self.assertEqual(directory.stat().st_mode & 0o777, 0o755, directory)
            staged = {
                "live/vmlinuz": ("vmlinuz", 0o644),
                "archipelago/rootfs.tar": ("rootfs.tar", 0o644),
                "auto-install.sh": ("auto-install.sh", 0o755),
                "archipelago/web-ui/index.html": ("web-ui/index.html", 0o644),
            }
            for destination, (original, mode) in staged.items():
                self.assertEqual((stage / destination).stat().st_mode & 0o777, mode)
                self.assertEqual((stage / destination).read_bytes(), (private / original).read_bytes())
                self.assertEqual((private / original).stat().st_mode & 0o777,
                                 inputs[original][1])


if __name__ == "__main__":
    unittest.main()
