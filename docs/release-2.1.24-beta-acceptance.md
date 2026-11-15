# 2.1.24 App Store and update acceptance

Status: held and superseded by 2.1.25. The tagged worker still creates public
systemd unit directories as 0700 under its private umask. Retain the tag and
build evidence; do not advertise this candidate.

The operator requested correction of an empty App Store and updates that were
offered but could not download, followed by a new release. Retain the immutable
2.1.23 source and signed artifacts; they do not contain these corrections.

The public catalog retained a stale signature after an earlier metadata edit.
Its unchanged 64-app payload has now been signed locally and independently
verified against the release root. The signature-only repair is canonical
commit `aa536155a4b9d45412830375c4f27d9418190b34`, mirrored to Gitea with exact
public-byte verification. A previously empty installed App Store now loads at
desktop and phone width. This does not prove installation of every app.

Public update status must ask the fixed privileged owner even when its journal
directory is root-only. The owner returns null before the first transaction;
errors remain errors. Do not make its journal readable as a workaround.

An operator bootstrap can leave root-private download staging. The new fixed
owner action may retain that directory only after matching both signed component
sizes and hashes to the current committed transaction. It refuses active or
recovering owners, extra files, links, changed bytes and nonprivate or nonroot
staging. It does not delete files, change their modes, or activate an update.
The unprivileged manager creates the successor download directory itself.

Production OTA and ISO verification also checks the release catalog signature
using the separately appointed verifier, so an invalid catalog cannot silently
accompany a new release.

The maintainer approved the four 2.1.24 notes in the unchanged Settings modal.
Source checks have passed 3,190 isolated backend tests (29 explicit ignores),
eight root-owned disposable staging cases, 41 Python boundary tests, all 2,778
frontend tests across 310 files, and Vue typechecking. A normal dashboard download completed on one affected node;
another completed download was independently observed on the other. Both
downloaded pairs match the signed 2.1.22 manifest and no apply was performed by
this qualification. The 2.1.24 installed status correction is still pending.

Qualification exits:

- Isolated backend and full frontend regression, plus root-owned disposable
  staging tests with negative custody and active-transaction cases.
- Installed acceptance of the recovered update status/download flow; the
  maintainer's approval of the 2.1.24 release notes is recorded above.
- Ordinary authenticated status and download on affected installations, followed
  by one signed update and independent identity, wallet, app, session and
  container preservation checks. A root-only submit does not prove UI download.
- Exact canonical review/merge and mirror parity, production build and operator
  signatures, retained historical compatibility checks, ISO installation,
  reboot and first login. Publish OTA, Companion and ISO together only after
  their required artifact and installed acceptance gates pass.
