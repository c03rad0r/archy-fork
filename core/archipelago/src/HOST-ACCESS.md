# Protected host access

The protected manager consumes an additional inherited Unix seqpacket capability
at FD6, before runtime descriptor allocation. Its peer must be the exact live
root parent. The client duplicates it CLOEXEC and installs it once. The clock
authority still uses FD4 and is not given the host capability.

The application/authority entries are now `c01-managed-v3` and
`c01-authority-v3`, both requiring launch grant version3. Monitored host-worker
grants remain version2 (host request/response wire1 and clock wire4 unchanged).
Application FD8 must be
an O_PATH capability to the root-owned static runtime proxy embedded in this exact
backend. `export-runtime-proxy` emits those public executable bytes without
starting the daemon. `build.rs` builds the relay as static PIE and rejects a
foreign ELF machine or PT_INTERP; no caller-supplied loader/interpreter qualifies.
Both native roles consume FD9 as their own read-only storage-key file capability.
The grant carries only `key_file.device`/`key_file.inode`, never serialized key
bytes. Admission requires a root-owned, single-link, private-mode0400/0600 regular
32-byte file, initial offset zero, exact identity and stable metadata. Consumption
is CLOEXEC, the key is zeroizing, and wrong-type/foreign/public/writable/aliased/
empty sources refuse admission. Application executable/kernel checks and the
root-parent grant precede the key read. Old selectors and inline-key grants refuse.

Application grants also bind `runtime_data_dir` separately from private manager
`data_dir`. Both effective configuration paths must match the authenticated grant;
an environment-only runtime path, alias, equal/nested root or missing binding
refuses before path creation. The runtime root retains existing app/volume paths,
while manager identity, credentials, desired/install/uninstall and protected state
stay private. Root LND-worker FD5 independently names the runtime tree. Namespace
views and preservation-checked metadata migration remain supervisor obligations.

This lets the root supervisor prepare/open key capabilities without loading their
bytes into its heap, then fork the fresh NTS administrator late. The administrator,
runtime and host I/O workers must receive NO key descriptors; only the exact
application and authority get their respective FD9. Close unrelated inherited
descriptors before exec. This is a required caller contract, not a claim that the
unfinished supervisor has already enforced it. Fresh collection/deadlines and
prepared namespace/listener setup remain necessary; no saved-report fallback.
Before receiving private grants, the application rejects non-regular capabilities
before reopening them, verifies exact proxy bytes and ownership, and requires the
root-loaded AppArmor policy emitted by `export-manager-exec-profile`. Its name is
bound to the embedded policy's SHA256; missing or non-enforcing policy refuses
activation. This complementary policy denies anonymous/internal executables even
when inherited or imported as descriptors. Landlock alone does not cover those
objects. The application then installs Landlock EXECUTE confinement to the exact
proxy inode, requiring ABI2 and granting REFER-only over `/` to preserve existing
DAC-governed cross-directory rename/link and backup restore. No directory-wide
EXECUTE permission is granted. A seccomp companion filter
rejects foreign/x32 ABIs and namespace changes; clone3 requests use the ordinary
libc clone fallback, allowing threads but excluding new namespaces.

This enables only the immutable relay. The supervisor must still provide the
runtime socket and executable mount aliases; ordinary PATH changes alone do not
make absolute command paths safe or functional. Private manager metadata and
runtime data must remain separated. Migration/provisioning and those namespace
views are not installed by this module.
The supervisor must load the exact AppArmor policy and protect its lifetime and
the proxy inode. The label check trusts root policy administration; it does not
prove the contents of an independently replaced policy with the same name.

`host_access::HostOwner` is a bounded root-side engine for the trusted supervisor.
The supervisor must establish an actual connection under the nonroot manager's
credentials (a socketpair created entirely as root is not an application peer),
pin that PID/UID/GID, and retain exclusive lifecycle ownership. The data directory
is a trusted supervisor input, never an RPC field. The engine retains its inode.

The only currently admitted operation is `ReadLndAdminMacaroon`. It replaces the
shared wallet reader's `sudo cat` path in protected mode. There is no operation
for executing code, opening an arbitrary path, changing permissions, spending,
signing, stopping services or restoring financial data. Future operations need
separate typed contracts and qualification. General `host_sudo` entry points
explicitly refuse in protected mode; they must not become broker escape hatches.

Each request has exact version1/checked sequence/operation fields and one bounded
packet. No request-selected arguments, environment or executable are accepted.
Responses retain the same version and sequence. Every request/response exchange
uses one two-second BOOTTIME deadline established at client admission, including
blocking-pool queue time and final receipt acceptance; failures after transmission
poison the connection, with no
reconnect/retry fallback. An authenticated unavailable wallet result remains
retryable, allowing normal LND startup or credential rotation. Calls are admitted
through a one-slot semaphore before scheduling blocking work, and cancellation
does not free that slot while the actual request is outstanding.

The fixed relative path is opened component-by-component with `O_NOFOLLOW`,
directory descriptors and CLOEXEC. The final credential must be a nonempty
regular single-link file of at most8192 bytes. Nonblocking open avoids FIFO
hangs; bounded read and metadata recheck refuse changing files. No symlink or
caller-provided path can redirect the reader. Secret receive buffers are guarded
before any read, encodings use fixed-capacity zeroizing buffers, and decoded
credentials wipe on rejection/cancellation. Only the successful existing wallet
API deliberately relinquishes the returned bytes. Unavailable responses expose
no filesystem diagnostics.

The deadline bounds admission, socket waiting and result acceptance, NOT the
completion of uninterruptible filesystem syscalls. The reader checks it between
operations and refuses a late result. The supervisor MUST run this engine in a
separate bounded credential-I/O process, outside its control/lifecycle loop. If
that process stalls, the supervisor must close/revoke its manager connection,
signal retirement and retain its process handle until reaped; do not create more
workers over an unreaped one. A thread timeout cannot cancel a blocked syscall.
No hard filesystem-completion or installed-supervisor guarantee is claimed here.
Both socket constructors enforce CLOEXEC; fork-only aliases remain the trusted
supervisor's ownership/lifetime responsibility. Wait for idle readiness outside
`serve_one`; the two-second request deadline is not an idle-session lifetime.

The native `archipelago host-access-owner` entry point now supplies that separate
I/O-process role. It requires permanent root IDs and inherited no-new-privileges,
disables dumpability, authenticates FD3 as its exact live root parent and sets
parent-death SIGKILL before accepting one <=8192-byte grant. The grant binds
version2, this process ID, exact application peer and data directory device/inode.
FD4 is the accepted application socket; FD5 is the already-open directory
capability. No path/code/environment input is accepted. The directory is checked
against its grant, and the application socket against its kernel credentials.
The caller must close every unrelated inherited descriptor before exec and retain
the actual spawning thread and process handle. The supervisor creates the listener
under its own root credentials, then passes the accepted endpoint to this worker;
the application's pinned socket peer remains its root supervisor. The worker's
loop waits for idle readiness outside request deadlines and exits on any failed
exchange. FD3 remains a private progress channel: fixed24-byte network-order
`version:u32,event:u32,sequence:u64,deadline_boottime_ns:u64`. Version1 events are
Ready=1 (sequence/deadline zero), Started=2 and Completed=3. Started is delivered
before any request filesystem access; Completed follows response transmission.
Both use the same immutable transaction deadline. Failed progress delivery
terminates the worker. An old unmonitored version1 launch grant is refused.

`scripts/c01_host_watch.py` validates actual sender PID/root IDs via
SCM_CREDENTIALS (SO_PASSCRED enabled before fork), strict events/sequences and
BOOTTIME deadlines. The parent retains the accepted app endpoint; expiration or
protocol failure calls shutdown on this alias, revoking the worker's duplicate
even if its syscall is stuck. The caller must then request retirement and keep
its pidfd/cgroup/slot until actual reaping. The observer never waits for filesystem
completion, restarts a worker, or extends a deadline. Process creation, resource
bounds, retained nonblocking reaping and installed lifecycle integration remain
required at the caller.

This component does not install a supervisor, remove host sudo rules, close
user-service/container IPC escapes or qualify writer exclusion. Direct legacy
sudo paths outside the shared wrapper still need conversion. C01/D09 activation
must remain blocked until all necessary operations have typed replacements and
the installed access boundaries are actually enforced and tested.
