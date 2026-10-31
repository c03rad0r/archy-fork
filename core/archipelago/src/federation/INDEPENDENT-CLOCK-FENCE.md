# Independent clock/fence implementation checkpoint

## Implemented source

- `platform_clock.rs`: registers Linux driver; recovery can install an authenticated
  logical anchor instead of anchoring authority to untrusted raw wall time.
- `independent_clock_fence.rs`: owned/pinned Unix seqpacket client, bounded polling,
  request/receipt binding, explicit recovery trajectory, existing Fence adapter.
- `independent_clock_fence_service.rs`: independent-service engine, authenticated
  administrator recovery channel, serialized sessions, encrypted durable fence,
  actual reserved transition allocation and atomic compare-and-advance.
- `independent_clock_fence_tests.rs`: disposable Unix peer and real-filesystem
  tests. AUTHORED, NOT RUN. No Rust commands were executed by this worker.

`protected_storage.rs` is unchanged. Its pending-storage bridge still owns the
authoritative snapshot and DurableFence watermark transaction; a remote anchor
alone is not snapshot recovery. No launcher installation, live provisioning,
service restart, commit or publication was performed. No active worker jobs.

## Adopted contract and engineering boundary

The coordinator adoption and D4 disposition explicitly allow **authenticated
explicit local recovery**, require suspend-inclusive immutable monotonic authority,
strict >300 discontinuity refusal, W preservation, and independently owned durable
fencing. They do not require a new product policy to implement a local service.
The previously missing service implementation is now source in this lane.

The exact remaining time-authority input is an **authenticated administrator
assertion of UTC at a specific current-boot BOOTTIME value, with the boot/domain
binding and the measured platform sampling-bracket qualification bound**. It is
the `ExplicitRecovery` payload, supplied over the separately authenticated admin
channel. It must originate in genuinely verified local recovery, not be generated
by copying an OS clock because its value looks plausible. There is no built-in
NTP, RTC, signed peer timestamp or default-zero time authority.

Main owns launcher/process provisioning and integration: run the service under a
different UID, retain its directory/key outside app-controlled backup/restore,
pin application/admin peer credentials and executable identities, exclude old
writers, pass connected descriptors, and wire the existing guarded storage bridge.
These installation/integration obligations are not claimed complete by this module.
Full-machine rollback still needs external state or the adopted identity migration.

## API and finite execution

`from_launcher(OwnedFd, PeerIdentity, Binding)` returns `IndependentRecovery` and
`IndependentFence`; construct `PlatformClock::with_recovery(recovery)` for the
existing pending bridge. Same-UID production authority is refused, including a
root application paired with a root authority. The shared Rc/RefCell preserves
one application owner and shared sticky failure; no transferable permit escapes.

On the separately owned process:

1. Explicitly provision an empty private directory with `AuthorityStore::provision`,
   or reopen it with `AuthorityStore::recover`. Supply a service-owned storage key
   distinct from the application key. Missing state never triggers provisioning.
2. Construct `AuthorityService::new(store)` and pin each accepted application
   descriptor using `Session::from_launcher`.
3. Call `authorize_recovery` on a **separate admin descriptor**, pinned to the
   service UID and exact authorized peer PID. The service sends a fresh 32-byte
   challenge; the admin responds with RecoveryAuthorization binding that challenge,
   wire version, protected identity/schema/incarnation and ExplicitRecovery.
4. Call `serve_one` per request on the independent blocking service owner. The
   engine is finite; launcher event-loop/entrypoint integration belongs to Main.

Transport protocol version 4 / protected reader-writer schema 2 uses at most 8192 bytes per JSON packet. All structured
receipts reject unknown/duplicate fields. Replies bind the exact transmitted bytes
by SHA-256 and the version/binding/fresh session/checked sequence. Kernel peer
credentials authenticate the connected channel; these receipts are not portable
certificates and must never be loaded from app files or relays.

Recovery/fence exchanges share a **two-second BOOTTIME deadline across send and
receive**, including scheduling delay and suspend. `poll` enables a delayed daemon
response; nonblocking syscalls handle readiness races. Each wait/transfer also has
a 64-iteration interruption bound. Deadline expiration, malformed/foreign/replayed
receipt or uncertain send/commit freezes the client. There are no transaction
retries, reconnect loops or extra authorization grace. The timeout is transport
availability policy, not clock tolerance or request lifetime.

Storage syscalls remain synchronous and can stall in the kernel; this source does
not claim an uninterruptible filesystem operation has a hard userspace deadline.
The client deadline bounds its wait and prevents a late effect; Main must supervise
the independent service's process/resource limits and preserve uncertain state.

## Effect-boundary correctness

Only recovery authenticates via IPC. The service consumes one explicit admin
authorization for one recovery, even if validation or reply delivery fails. New
process/reconnect recovery requires another explicit authorization; no restart
loads time authority from application data or implicitly renews the grant.

The returned immutable mapping is `trusted_wall + (BOOTTIME - trusted_monotonic)`.
Wire v4 also requires the authenticated anchor uncertainty (including its original
collection bracket) and a measured elapsed-time error bound in parts per billion.
Missing v4 fields and old wire versions refuse; no zero-error compatibility default
is provided. Growth is rounded outward and includes the current reading bracket.
Recovery requires the full interval's lower endpoint at or above W. Both interval
extremes must remain within the original 300-second discontinuity bound.
At integer-second decisions, ClockFence requires the whole interval to agree on
one integer second before admission, floor mutation, effects or pruning. A
crossed interval returns transient `ClockUncertain`, without reanchoring or
extending a deadline; the final post-persistence sample repeats the same check.
This deliberately sacrifices availability near uncertain second boundaries.
If the measured error grows too large, fresh authenticated recovery is required;
an old observation is never silently refreshed or its error capped.
PlatformClock installs that logical value at the original sampled BOOTTIME, not
the raw wall observation or a clamped minimum. Every subsequent sample checks boot,
monotonic ordering and the approved bracket locally, **without poll, recv, sleep,
fsync or any IPC wait**. Both endpoints of the observation's uncertainty interval
must lie within the existing 300-second drift boundary. The platform bound is
supplied by authenticated qualification, not an invented drift allowance.

Schema 2 permits a control-only floor transaction for an already durable snapshot:
the incarnation, snapshot revision and ciphertext digest remain EXACT, while W
is nondecreasing. Both the local intent/final controls and independent reservation/
CAS bind this tuple. Recovery authenticates the exact snapshot digest, whose
embedded original floor must be no higher than the independently committed floor.
Payload replacement still requires the next snapshot revision. Same-revision
digest changes and floor regressions refuse. Old reader/writer bindings refuse;
there is no automatic conversion of old authority records or rollback fallback.

The existing ClockFence performs this durable watermark commit before its second,
fresh local sample and immediate effect. If the fence exchange crosses H the
effect refuses; crossing a second requires refencing. Thus a slow daemon cannot
make a pre-wait clock sample the final effect authorization. Scheduler preemption
and the actual final sink still require the existing integration qualification.

## Independent durable state

Two fixed 8192-byte files maximum: `anchor` and `reserved`. A service-owned 0700
directory is held under exclusive flock; fixed descriptor-relative O_NOFOLLOW
opens require owned 0600 regular files with one link. Records are AEAD encrypted,
bind identity/schema/incarnation and are exact-length bounded. Recovery authenticates,
syncs and reads back the independent current record; unknown files, missing/corrupt
records, wrong keys and a leftover reserved transition refuse.

Preflight checks the adopted free-byte/inode floors, serializes and physically
allocates the exact next record, syncs file and directory, verifies readback and
aggregate allocated control bytes, and binds the reservation to its session.
CAS checks exact old anchor, owner, next snapshot revision (or exact same revision/
digest for a floor-only transaction) and nondecreasing W, then renames
the already-synced reserved record, fsyncs the directory and verifies readback.
Only then is Advanced emitted. A lost reply can leave a committed anchor; the
client freezes and authoritative restart discovers it. No rollback or retry of
an uncertain CAS is inferred. Leftover reservations require authenticated
snapshot/fence reconciliation, not deleting evidence to make restart pass.

## Qualification handoff

Use the parent's bounded offline resource slot (CPU 0-1, two Cargo jobs, 8 GiB,
zero swap, 512 tasks, one-hour command ceiling, RUST_MIN_STACK=16777216). Commands
from candidate root, through the parent's already bounded runner configuration:

```
scripts/test-backend-isolated.sh independent_driver
scripts/test-backend-isolated.sh platform_clock
scripts/test-backend-isolated.sh clock_fence
scripts/test-backend-isolated.sh protected_storage
scripts/test-backend-isolated.sh pending_storage_bridge
```

The authored disposable tests cover delayed replies, actual kernel peer credentials,
same-UID production refusal, wrong socket type, replay/foreign/digest failures,
deadline/truncation, durable CAS with dropped reply and reopen, competing owners,
missing/corrupt/foreign/ambiguous recovery, nonblocking final sampling, fractional
drift, admin challenge binding and single-use recovery. Same-process socketpair
fixtures are deliberately not installed privilege-isolation evidence.

Still required: compile and run these tests, real independently credentialed process
integration, process-death/fsync failure matrices, authoritative snapshot composition,
the seven C01 positives/full suite, actual suspend/reboot/coherence measurement,
packaged and installed acceptance. Linux only; no Android service binding supplied.
