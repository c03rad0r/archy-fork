> Sanitized detailed source transcription **S12**, captured 2026-10-24. Original planning steps, acceptance criteria and historical evidence are retained rather than condensed. Read [current context and precedence](00-Current-Context-and-Index.md) first: dated holds, approvals, test counts and “latest” labels below belong to their original checkpoint and do not grant current execution/publication authority. Privacy replacements preserve roles and test semantics. See [section coverage](16-Section-Coverage.md).

<a id="s12-section-001"></a>
# Non-IndeeHub release takeover — provisional inventory

Operator authorizes taking over non-IndeeHub work, including KithMoot, outstanding Archy Gitea PRs/issues and forthcoming UI/UX changes, followed by a qualified OTA/release and exact accepted-history publication to ngit and Gitea. Do not interfere with the other agent's branches or ongoing IndeeHub work. Operator clarified that the other agent is still writing the coordination handoff: scope/boundaries are therefore provisional, not inferred complete from older documents.

<a id="s12-section-002"></a>
## Owned workspace

`[private checkout or evidence location]`, branch `work/non-indeehub-release`, created from exact main `fcc18b392f44e67d1fac6d676b0b39742d3b3cff`. Other worktrees/indexes and their intentional uncommitted changes remain untouched. No merges, issue closures, deployments, tags or pushes yet.

<a id="s12-section-003"></a>
## Read-only inventory

Anonymous Gitea API snapshot in `[private evidence label: open-pulls.private.json]` and `[private evidence label: open-issues.private.json]`:
- PR163: Podsteadr, head57cfaa6667eb957dd42e93a40adf2fdfb911e331.
- PR164: Qortal stack/credentials/Quadlet IEC limits, headf115478fdfd7f561fed4f48d46333b6b204f7253.
- Eleven open non-PR issue numbers:159,146,142,80,68,66,62,58,52,50,5. These span bugs, hardening, hardware and substantial feature requests. No blanket closure or claim they are all current-release-ready.
- Both mirrors advertised mainfcc18b392 during this inspection. v1.9.0-alpha and v1.9.1-alpha tag refs also matched in the bounded query. This is NOT full historical parity, review/proposal synchronization or a release audit.
- KithMoot candidate remains separate at ada6e71e6 +1a868adc0 with its existing handoff and qualification evidence; not installed on operator node. Its platform changes require integration review against current main.

<a id="s12-section-004"></a>
## Gates retained

Follow repository AGENTS.md: ngit canonical contribution/review, merge once, mirror exact accepted commits/tag objects; no force rewriting. Do not close Gitea PRs without reviewed/linked accepted disposition. Preserve release regression checklist exits, payment recovery without another payment, persistent data and uninstall decisions. Unit tests on installed-app hosts only via isolated runner. Never publish private infrastructure/access configuration.

`docs/post-1.8.22-regressions-20261001.md` reading is IN PROGRESS through line958 at this checkpoint; continue at959 before release planning decisions. Its historical checked/unchecked entries require reconciliation with later source/acceptance rather than blindly reopening or closing everything. Do not copy private historical details into new public artifacts.

<a id="s12-section-005"></a>
## Next safe work

Await/ingest the freshly completed coordination handoff and acknowledge exact ownership without editing the other agent's implementation branch. Meanwhile finish read-only release-document and PR/issue inventory. Obtain the operator's concrete UI/UX additions before freezing scope. Build per-item source/review/automated/artifact/node/device acceptance rows, with IndeeHub ownership clearly excluded or marked as an external dependency. No publication until actual qualification and operator review gates pass.

No source-validated remaining execution estimate yet: pending handoff, issue scope, UI/UX requests and existing evidence reconciliation determine it. No calendar target committed. The task expanded from KithMoot alone to the non-IndeeHub release portfolio; old app-only effort cannot be reused as a release forecast. Do not subtract test counts or mark executor B1 scenarios complete from this inventory.

