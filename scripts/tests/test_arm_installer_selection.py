"""Exercise the real recipe's architecture branches without building or installing."""
from pathlib import Path
import os
import subprocess
import tempfile
import unittest

RECIPE = Path(__file__).resolve().parents[2] / 'image-recipe/_archived/build-auto-installer-iso.sh'
SOURCE = RECIPE.read_text()


def block(start, end):
    return SOURCE.split(start, 1)[1].split(end, 1)[0]


class ArmInstallerSelection(unittest.TestCase):
    def run_shell(self, script, **env):
        return subprocess.run(['bash', '-eu', '-c', script], text=True, capture_output=True,
                              env={**os.environ, **env})

    def test_architecture_packages_and_aliases(self):
        selection = block('# Architecture-dependent variables\n', '\nSCRIPT_DIR=')
        for arch, deb in [('x86_64', 'amd64'), ('amd64', 'amd64'), ('arm64', 'arm64'), ('aarch64', 'arm64')]:
            result = self.run_shell(selection + '\nprintf "%s\\n" "$DEB_ARCH" "$GRUB_TARGET" "$GRUB_PC_PKG" "${ARCH_PACKAGES[@]}"', ARCH=arch)
            self.assertEqual(result.returncode, 0, result.stderr)
            values = result.stdout.splitlines()
            self.assertEqual(values[0], deb)
            if deb == 'arm64':
                self.assertEqual(values, ['arm64', 'arm64-efi', ''])
            else:
                self.assertEqual(values, ['amd64', 'x86_64-efi', 'grub-pc-bin', 'intel-microcode', 'amd64-microcode', 'intel-media-va-driver', 'i965-va-driver'])
        self.assertNotEqual(self.run_shell(selection, ARCH='armv7l').returncode, 0)

    def test_installer_tools_and_compression_follow_target(self):
        setup = 'BIOS_PACKAGES=()' + block('BIOS_PACKAGES=()', '\n# wget gets')
        for arch in ('amd64', 'arm64'):
            result = self.run_shell('apt-get() { printf "%s\\n" "$@"; }; APT_V4="";\n' + setup + '\nprintf "BCJ=%s\\n" "${BCJ[*]}"; printf "INCLUDE=%s\\n" "$BIOS_INCLUDE"', DEB_ARCH=arch)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertIn('grub-efi-' + arch + '-bin', result.stdout)
            if arch == 'arm64':
                self.assertNotIn('grub-pc', result.stdout)
                self.assertNotIn('isolinux', result.stdout)
                self.assertNotIn('x86', result.stdout)
                self.assertIn('BCJ=\n', result.stdout)
            else:
                self.assertIn('isolinux', result.stdout)
                self.assertIn('BCJ=-Xbcj x86', result.stdout)

    def test_arm_menu_has_native_serial_and_no_bios_chainloader(self):
        original = block("<<'GRUBCFG'\n", '\nGRUBCFG')
        customization = block('# ARM UEFI has no BIOS partition boot sector', '# The verified EFI tree')
        customization = customization[customization.index('if ['):]
        for arch in ('amd64', 'arm64'):
            with tempfile.TemporaryDirectory() as tmp:
                config = Path(tmp) / 'boot/grub/grub.cfg'
                config.parent.mkdir(parents=True)
                config.write_text(original)
                result = self.run_shell(customization, DEB_ARCH=arch, INSTALLER_ISO=tmp)
                self.assertEqual(result.returncode, 0, result.stderr)
                if arch == 'amd64':
                    self.assertEqual(config.read_text(), original)
                else:
                    self.assertIn('Return to UEFI firmware', config.read_text())
                    self.assertIn('console=ttyAMA0,115200', config.read_text())
                    self.assertNotIn('chainloader +1', config.read_text())

    def test_arm_iso_requires_efi_and_does_not_advertise_bios(self):
        marker = 'if [ "$DEB_ARCH" = arm64 ]; then\n    # Generic ARM64 UEFI'
        invocation = marker + block(marker, '\n# Checksums:')
        with tempfile.TemporaryDirectory() as tmp:
            env = dict(DEB_ARCH='arm64', EFI_IMG=tmp + '/efi.img', OUTPUT_ISO=tmp + '/out.iso', INSTALLER_ISO=tmp, WORK_DIR=tmp, ISOHDPFX=tmp + '/bios')
            runner = 'xorriso() { printf "%s\\n" "$@"; };\n' + invocation
            absent = self.run_shell(runner, **env)
            self.assertNotEqual(absent.returncode, 0)
            self.assertNotIn('mkisofs', absent.stdout)
            Path(env['EFI_IMG']).write_bytes(b'argument fixture only')
            result = self.run_shell(runner, **env)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertIn('-appended_part_as_gpt', result.stdout)
            self.assertIn('C12A7328-F81F-11D2-BA4B-00A0C93EC93B', result.stdout)
            self.assertNotIn('isolinux', result.stdout)
            self.assertNotIn('-isohybrid-mbr', result.stdout)
            legacy = self.run_shell(runner, **{**env, 'DEB_ARCH': 'amd64'})
            self.assertEqual(legacy.returncode, 0, legacy.stderr)
            self.assertIn('-isohybrid-mbr', legacy.stdout)
            self.assertIn('isolinux/isolinux.bin', legacy.stdout)
            self.assertIn('-eltorito-alt-boot', legacy.stdout)


if __name__ == '__main__':
    unittest.main()
