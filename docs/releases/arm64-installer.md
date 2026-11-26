# ARM64 installer qualification

The ARM64 ISO recipe targets **generic ARM64 UEFI** machines, starting with a
QEMU `virt` machine and AArch64 UEFI firmware. This is an installer candidate,
not an accepted Raspberry Pi SD-card image or support claim for every ARM board.
The recipe retains the signed Debian EFI chain, encrypted installation, recovery
payload and required offline containers. It omits x86 BIOS boot code and selects
native ARM packages. Its kernel/security gates remain mandatory.

Run the existing `image-recipe/build-debian-iso.sh` entry point with `ARCH=arm64`,
an exact clean reviewed `--source-ref`, and `--input-manifest` containing native
ARM64 inputs. A successful shell check or ISO assembly is not boot acceptance.

Before running the recipe:

1. Build the backend and radio tools in the pinned Debian ARM64 userspace.
2. Verify the FIPS and Tailscale packages, relay executable, and every offline
   container are ARM64. A registry tag shared with x86 does not establish this;
   inspect the selected immutable manifest/config and binary ELF machine.
3. Retain exact source, input digests and build-image receipts. Do not substitute
   x86 containers or remove the required Filebrowser/Fedimint offline payloads.
4. Build in disposable isolation without host wallets, keys or live services.

Acceptance must use the final immutable ISO bytes through UEFI boot,
installation to an empty disposable disk, reboot, login, setup, native app
launch, OTA/recovery and the required protected execution checks. Record ISO
and decompressed payload hashes, compression settings and size comparison
against the previous published artifact of the same architecture/variant. If
there is no previous ARM ISO, explicitly record that rather than compare an x86
ISO as though it were an ARM predecessor. Physical target acceptance is separate
from the VM result. Never relax AppArmor or other host-owner admission guards to
make a candidate start.

## Raspberry Pi distinction

Pi firmware boot needs its own firmware/kernel/device-tree and media recipe;
this UEFI ISO does not provide it. The historical Pi prototype does not establish
current device support. Debian currently documents stable Raspberry Pi images
separately and places Pi 5 support in forky/sid; check the exact selected kernel
and firmware before choosing a board target. See the [Debian Raspberry Pi image
instructions](https://wiki.debian.org/RaspberryPiImages) and [Debian ARM64
installation guide](https://www.debian.org/releases/trixie/arm64/).
