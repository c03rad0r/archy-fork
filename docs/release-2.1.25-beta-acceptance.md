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
The maintainer approved the phone preview for this change.


## Signed OTA installed acceptance

The immutable release source is `caf945bee4c106e2e9a0c6abcda79f3a47be3331`,
annotated tag `v2.1.25`. The signed manifest SHA256 is
`1e9aba710de72e0f92103f96422ac654456847732077a53ddb491aa1453c1b69`.
The backend SHA256 is
`11e82fd4c9b9f301b59d51e2788726e29b8c4a893d32cd811e61e67939251093`;
the frontend archive SHA256 is
`0e4c119a97c8499c219e4582259705e484b754f450e30dfb9e3f9ad44b2733f4`.
Later accepted main commits do not change these signed artifacts.

The existing 2.1.22 OTA layout passed normal dashboard download, one
authenticated application, committed owner and healthy 2.1.25 startup.
Its 34 app containers, protected private state, registry and existing valid
sessions were preserved. The old dashboard did not expose Install after reload;
application used its authenticated update API. The upgraded dashboard's normal
status page passed without the former private-journal permissions error.

An original signed 1.9.1 installer was installed onto a disposable UEFI SATA
virtual disk. Its normal first-boot app adoption and password setup completed
before the upgrade baseline. One download and one authenticated application of
2.1.25 passed, with both app containers, protected data and the exact installed-app
registry preserved. Legacy session rows were preserved during preflight. The
upgraded loader requires reauthentication for those old cookies: the protected
status request returned 401, normal password login passed, and the new test
session was logged out. Session policy remained unchanged. Both recovery helpers
were installed with exact source bytes and executable modes. Temporary update
selectors were removed after committed acceptance.

Access to the recovered 1.8.21 baseline was subsequently renewed explicitly.
Its separate upgrade to the same signed 2.1.25 artifacts also committed and
preserved all ten app containers and protected private state. That result does
not substitute for the fresh 1.9.1 layout qualification above.

The ISO overlay regression fixture omitted the crash guard now required by the
installer. Qualification used a separately recorded correction that supplies the
exact source helper, verifies installed bytes and mode, and proves a missing
helper fails installation. The durable test correction accompanies feed
promotion. The immutable release source, installer and signed OTA artifacts
remain unchanged; the original failed fixture result is retained.

OTA publication and the new 2.1.25 ISO have separate acceptance boundaries.
These installed OTA results do not assert that the new ISO has passed its own
installation, reboot or signing gates. Historical releases outside the twelve
signed compatibility entries are not qualified by these results.
