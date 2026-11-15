# 2.1.25 upgrade permission repair acceptance

Status: candidate; source checks are not installed or publication acceptance.
Retain the tagged 2.1.24 source/build. It is withheld from release publication.

The upgrade-rescue proposal `addbbb60` identifies a second permission boundary:
`mkdir(mode=0755)` under the worker's umask 077 creates a 0700 systemd drop-in
directory. The manager cannot inspect the protected-updater marker paths and
refuses ownership determination. The worker now pins root custody without
following links and explicitly sets 0755 only on its fixed public unit
directories. Transaction journals remain private; existing unrelated files,
foreign owner drop-ins, mutable directories and symlink checks are preserved.

The original failure is retained as a disposable root fixture result. Require
fresh-directory and pre-existing-0700 cases, an actual unprivileged read and
missing-marker probe, and negative custody cases. Keep historical adoption,
recovery, scheduling and full source regression checks. Then require exact
signed artifact, fresh legacy-layout upgrade, existing OTA-layout upgrade,
normal status/download, preservation, ISO install/reboot/login and public byte
verification before feed promotion. All 2.1.24 catalog, staging, installer and
Companion requirements carry forward.

The proposal's F1 recovery of already-stuck 2.1.21 installations is distinct from
preventing a new upgrade failure. Earlier fresh 1.9.1 to signed 2.1.22 acceptance
does not prove that the proposed rescue script works end to end. That proposal
is not merged or executed by this change. Preserve failure evidence and require
an exact diagnosed recovery before describing an already-stuck node as fixed.

The maintainer approved the new 2.1.25 notes; the modal layout remains
unchanged. The previously approved four notes are retained with one added note
about systemd drop-in permissions.

## Older historical layouts

A recovered 1.8.21 installation was independently compared read-only with the
root-signed historical manifest and exact frontend archive: its backend and
complete ISO-projected UI matched. Access was subsequently revoked; no update
attempt or helper activation is authorized by that observation.

Preserved failure evidence showed that plain `web-ui.bak` contained the newer
UI after a retry, while the authentic original survived at the historical
`.bak.<epoch-milliseconds>` location. Adoption now prefers the ordinary backup,
then examines at most 16 correctly named rotated candidates. It accepts only
the complete signed historical byte/mode domain with the existing narrow ISO,
Companion and routing rules; it never treats the name or timestamp as trust.
Every candidate remains in place. A frozen authenticated copy is compared again
before the owner is scheduled. Changed bytes, links, unknown names and excessive
candidate sets are refused, and no match retains the failure evidence.

Both recovery helpers are already part of the OTA scripts transaction. A new
filesystem regression verifies their installation with executable modes and
exact restoration of the former scripts domain when absent originally. The
active ISO recipe now explicitly stages and installs the current crash guard,
as it already does for the doctor, even with a cached root filesystem. This does
not enable broad legacy repair on the recovered node or claim that the legacy
binary-only guard provides paired application recovery; the signed owner must
pass its independent paired recovery acceptance.

## Peer-folder mobile layout

The peer-folder detail screen uses one file card per row below 768px, two
columns from 768px and three from 1024px. The former unconditional two-column
base was still active on phones. Browser qualification uses the actual Vue
component and dashboard styles with disposable catalog fixtures; verify free
and paid cards, no horizontal overflow, empty/loading/error states, phone and
desktop widths, and both OS color-scheme preferences. This is source-browser
evidence; the signed installed dashboard remains a separate release check.
Maintainer preview approval is required before merging this UI change.
