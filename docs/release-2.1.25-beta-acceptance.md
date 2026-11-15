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
