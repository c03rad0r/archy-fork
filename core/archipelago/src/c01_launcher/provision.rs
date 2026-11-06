//! Explicit data-only store operations. Legacy FD14 import requires a separate
//! version-2 root appointment and cannot initialize an existing protected store.
//! No clock grant, daemon activation or automatic recovery fallback is provided.
use super::*;
use crate::federation::platform_clock::independent_driver;
use crate::federation::protected_storage::{Prepared, ProtectedStore};

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Operation {
    ProvisionAuthority,
    RecoverAuthority,
    ProvisionSnapshot,
    InspectSnapshot,
    ImportLegacySnapshot,
    ProvisionEpoch,
    RecoverEpoch,
    EpochLifetime,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    version: u32,
    process_id: u32,
    operation: Operation,
    store_dir: PathBuf,
    binding: Binding,
    key_file: KeyFile,
    peer: Peer,
    #[serde(default)]
    epoch: Option<EpochLaunch>,
    #[serde(default)]
    legacy: Option<super::legacy_import::Appointment>,
}

pub(crate) fn run() -> Result<()> {
    ensure!(
        std::env::args_os().len() == 2,
        "store provisioning accepts only inherited capabilities"
    );
    isolation::require_unprivileged()?;
    let legacy_capability = if unsafe { libc::fcntl(14, libc::F_GETFD) } >= 0 {
        Some(inherited(14)?)
    } else {
        None
    };
    let epoch_capability = if unsafe { libc::fcntl(13, libc::F_GETFD) } >= 0 {
        Some(inherited(13)?)
    } else {
        None
    };
    ensure!(
        unsafe { libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0) } == 0,
        "provisioner dump exclusion"
    );
    let control = inherited(3)?;
    independent_driver::check_peer(
        &control,
        PeerIdentity {
            pid: unsafe { libc::getppid() },
            uid: 0,
            gid: 0,
        },
    )?;
    let mut poll = libc::pollfd {
        fd: control.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    ensure!(
        unsafe { libc::poll(&mut poll, 1, 2000) } == 1,
        "provisioning parent unavailable"
    );
    let mut bytes = [0u8; 8192];
    let n = unsafe {
        libc::recv(
            control.as_raw_fd(),
            bytes.as_mut_ptr().cast(),
            bytes.len(),
            libc::MSG_TRUNC,
        )
    };
    ensure!(
        n > 0 && n <= bytes.len() as isize,
        "provisioning grant bound"
    );
    let request: Request = serde_json::from_slice(&bytes[..n as usize])?;
    ensure!(
        request.version
            == (if matches!(request.operation, Operation::ImportLegacySnapshot) {
                2
            } else {
                1
            })
            && request.process_id == std::process::id()
            && request.binding.reader_schema == 2
            && request.binding.writer_schema == 2
            && request.binding.local_identity != [0; 32]
            && request.binding.incarnation != [0; 32],
        "provisioning binding"
    );
    ensure!(
        matches!(request.operation, Operation::ImportLegacySnapshot)
            == (request.legacy.is_some() && legacy_capability.is_some()),
        "legacy import requires its explicit appointment and FD14"
    );
    if !matches!(request.operation, Operation::ImportLegacySnapshot) {
        ensure!(
            request.legacy.is_none() && legacy_capability.is_none(),
            "unexpected legacy import capability"
        );
    } else {
        ensure!(
            request.epoch.is_none() && epoch_capability.is_none(),
            "legacy import cannot grant an epoch"
        );
    }
    ensure!(
        request.store_dir.is_absolute() && request.store_dir.canonicalize()? == request.store_dir,
        "canonical provisioning store required"
    );
    let meta = std::fs::symlink_metadata(&request.store_dir)?;
    ensure!(
        meta.is_dir() && meta.uid() == unsafe { libc::geteuid() } && meta.mode() & 0o7777 == 0o700,
        "private provisioning store owner/mode"
    );
    ensure!(
        request.peer.uid != 0
            && request.peer.uid != unsafe { libc::geteuid() }
            && request.peer.pid > 1,
        "independent store principal required"
    );
    let key = storage_key(inherited(9)?, &request.key_file)?;
    let endpoint = inherited(4)?;
    match request.operation {
        Operation::ProvisionEpoch | Operation::RecoverEpoch | Operation::EpochLifetime => {
            let epoch = request
                .epoch
                .context("explicit epoch provisioning appointment missing")?;
            ensure!(
                epoch.store_dir.is_absolute()
                    && epoch.store_dir.canonicalize()? == epoch.store_dir
                    && epoch.store_dir != request.store_dir
                    && (epoch.key_file.device, epoch.key_file.inode)
                        != (request.key_file.device, request.key_file.inode),
                "epoch provisioning custody alias"
            );
            let epoch_key = storage_key(
                epoch_capability.context("epoch FD13 missing")?,
                &epoch.key_file,
            )?;
            let store = service::AuthorityStore::recover(
                &request.store_dir,
                key.copy_for_owner(),
                request.binding.clone(),
            )?;
            let journal = if matches!(request.operation, Operation::ProvisionEpoch) {
                independent_driver::epoch::EpochStore::provision(
                    &epoch.store_dir,
                    epoch_key.copy_for_owner(),
                    request.binding.clone(),
                    epoch.delegation,
                )?
            } else {
                independent_driver::epoch::EpochStore::recover(
                    &epoch.store_dir,
                    epoch_key.copy_for_owner(),
                    request.binding.clone(),
                    epoch.delegation,
                )?
            };
            let session = service::Session::from_launcher(
                endpoint,
                request.peer.identity(),
                request.binding,
            )?;
            let mut authority = service::AuthorityService::with_epoch_store(store, journal)?;
            let context = authority.prepare_epoch_recovery(&session)?;
            stage::send(&control, &serde_json::to_vec(&context)?)?;
            command_wait(
                &control,
                b"REVOKE",
                if matches!(request.operation, Operation::EpochLifetime) {
                    -1
                } else {
                    2000
                },
            )?;
            authority.revoke_for_sleep()?;
            stage::send(&control, b"EPOCH_REVOKED")?;
            command(&control, b"RELEASE")?;
            Ok(())
        }
        Operation::ProvisionAuthority | Operation::RecoverAuthority => {
            let mut session = service::Session::from_launcher(
                endpoint,
                request.peer.identity(),
                request.binding.clone(),
            )?;
            let store = if matches!(request.operation, Operation::ProvisionAuthority) {
                service::AuthorityStore::provision(
                    &request.store_dir,
                    key.copy_for_owner(),
                    request.binding,
                )?
            } else {
                service::AuthorityStore::recover(
                    &request.store_dir,
                    key.copy_for_owner(),
                    request.binding,
                )?
            };
            let mut authority = service::AuthorityService::new(store);
            stage::send(&control, b"STORE_READY")?;
            // No authorize_recovery call: Recover requests remain refused. Only
            // the production authenticated storage fence protocol is available.
            loop {
                authority.serve_one(&mut session)?;
            }
        }
        Operation::ProvisionSnapshot
        | Operation::InspectSnapshot
        | Operation::ImportLegacySnapshot => {
            let (_, mut fence) = independent_driver::from_launcher(
                endpoint,
                request.peer.identity(),
                request.binding.clone(),
            )?;
            if matches!(request.operation, Operation::ProvisionSnapshot) {
                let snapshot = crate::federation::pending::correlation::protected_owner::empty_provisioning_snapshot(
                    &hex::encode(request.binding.local_identity))?;
                // Zero is the initial empty-store floor, not a clock observation.
                let first = Prepared::new(snapshot, request.binding.incarnation, 1, 0, &key.0)?;
                drop(ProtectedStore::provision(
                    &request.store_dir,
                    key.copy_for_owner(),
                    first,
                    &mut fence,
                )?);
            } else if matches!(request.operation, Operation::ImportLegacySnapshot) {
                ensure!(
                    request.epoch.is_none(),
                    "legacy import cannot grant a clock epoch"
                );
                let first = super::legacy_import::prepare(
                    request
                        .legacy
                        .as_ref()
                        .context("legacy appointment missing")?,
                    legacy_capability.context("legacy FD14 missing")?,
                    &request.binding,
                    &key.0,
                )?;
                // The production storage protocol refuses existing destinations
                // and existing fences. Partial imports stay frozen for recovery.
                drop(ProtectedStore::provision(
                    &request.store_dir,
                    key.copy_for_owner(),
                    first,
                    &mut fence,
                )?);
            }
            let (store, _) =
                ProtectedStore::recover(&request.store_dir, key.copy_for_owner(), &mut fence)?;
            stage::send(&control, &serde_json::to_vec(store.current())?)?;
            let mut release = [0u8; 8];
            let mut poll = libc::pollfd {
                fd: control.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            ensure!(
                unsafe { libc::poll(&mut poll, 1, 2000) } == 1,
                "provisioning receipt not acknowledged"
            );
            let n = unsafe {
                libc::recv(
                    control.as_raw_fd(),
                    release.as_mut_ptr().cast(),
                    release.len(),
                    libc::MSG_TRUNC,
                )
            };
            ensure!(
                n == 7 && &release[..7] == b"RELEASE",
                "provisioning release refused"
            );
            Ok(())
        }
    }
}

fn command(control: &OwnedFd, expected: &[u8]) -> Result<()> {
    command_wait(control, expected, 2000)
}

fn command_wait(control: &OwnedFd, expected: &[u8], timeout: i32) -> Result<()> {
    let mut poll = libc::pollfd {
        fd: control.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    ensure!(
        unsafe { libc::poll(&mut poll, 1, timeout) } == 1,
        "epoch control deadline"
    );
    let mut bytes = [0; 32];
    let count = unsafe {
        libc::recv(
            control.as_raw_fd(),
            bytes.as_mut_ptr().cast(),
            bytes.len(),
            libc::MSG_TRUNC,
        )
    };
    ensure!(
        count == expected.len() as isize && &bytes[..expected.len()] == expected,
        "epoch control refused"
    );
    Ok(())
}
