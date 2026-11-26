# ARM64 application OTA

ARM64 application payloads use the same release version as x86, with separate
signed manifests and assets. This does not create a bootable Raspberry Pi image
or establish physical-board acceptance.

| Target | Signed architecture | Feed | Backend asset | Frontend/runtime asset |
| --- | --- | --- | --- | --- |
| x86 | `x86_64` | `releases/manifest.json` | `archipelago` | `archipelago-frontend-VERSION.tar.gz` |
| ARM64 | `aarch64` | `releases/manifest-arm64.json` | `archipelago-aarch64` | `archipelago-frontend-VERSION-aarch64.tar.gz` |

Logical component names remain `archipelago` and
`archipelago-frontend-VERSION.tar.gz`, so installed paths and transactional
recovery retain their existing semantics. ARM runtime archives must contain
native ARM runtime tools; a browser-only build does not establish this.

An absent signed architecture means historical x86 only. Overrides, configured
mirrors and cached offers cannot authorize another architecture. Both staged
ELF bytes and the independent privileged prepare/apply/restore paths check the
native machine. Legacy x86 releases retain their existing default names and
receipt keys. Previously published x86 updaters cannot acquire these new checks
retroactively: never place ARM assets in the historical x86 feed or filenames.

## Build and custody

Build from the exact reviewed, clean, annotated release source. ARM userspace
must retain the agreed Debian compatibility floor. Record its own clean
production-root build receipt with target `aarch64-unknown-linux-gnu`; the
root-controlled appointment selects it under `releases["VERSION/aarch64"]`.
The historical `releases["VERSION"]` entry remains x86. Neither architecture's
receipt can authorize the other. The independent appointed verifier must match
the publishing host and must not be the candidate binary. Production trust,
source/tree/lock checks and sealed-byte signature verification remain required.

Stage ARM assets under `releases/vVERSION/` using the names above. Generate the
pending manifest with `scripts/create-release-manifest.sh --version VERSION
--architecture aarch64 --application-only --backend PATH --frontend PATH
--output releases/pending/vVERSION/manifest-arm64.json`. Review the byte domain
and sign only that pending document with `scripts/sign-manifest.sh`. The signer
selects a native prebuilt binary for its own host; no signing key belongs in a
build container or report.

After canonical review, mirror parity, native tests, installed-node OTA and
recovery acceptance, use `scripts/publish-release-assets.sh VERSION REMOTE ''
aarch64`. This uploads and downloads back separate ARM application assets and
the signed ARM manifest. It does not promote either feed, replace x86 artifacts,
or publish a bootable ARM image. ARM OS transaction-plan publication is refused
until separately qualified. The default x86 publisher still requires its signed
ISO before any API mutation.

Feed promotion remains a separate reviewed action after public byte verification.
Update both ngit and Gitea release descriptions, identify ARM application OTA
versus bootable images, include the Companion link and state physical acceptance
accurately. Do not relabel an earlier unsigned/unguarded candidate as a new
reviewed release or reuse x86 clock qualification on ARM hardware.
