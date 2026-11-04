//! R1 regressions: source only, Rust execution UNRUN in this packet.
//! Hooks inject errors immediately BEFORE real sync_all calls; successful paths
//! still call real fsync. This is not a filesystem/power-loss qualification.
use super::*;
use std::cell::RefCell;
use std::os::unix::fs::PermissionsExt;

#[derive(Default)]
struct Probe {
    events: Vec<&'static str>,
    fail: Option<&'static str>,
    replace: Option<(std::path::PathBuf, Vec<u8>)>,
}
thread_local! {
    static PROBE: RefCell<Option<Probe>> = RefCell::new(None);
}
struct ProbeGuard;
impl ProbeGuard {
    fn start(fail: Option<&'static str>) -> Self {
        PROBE.with(|probe| {
            assert!(probe.borrow().is_none());
            *probe.borrow_mut() = Some(Probe {
                fail,
                ..Probe::default()
            });
        });
        Self
    }
    fn events(&self) -> Vec<&'static str> {
        PROBE.with(|probe| probe.borrow().as_ref().unwrap().events.clone())
    }
}
impl Drop for ProbeGuard {
    fn drop(&mut self) {
        PROBE.with(|probe| *probe.borrow_mut() = None);
    }
}
pub(super) fn event(name: &'static str) -> Result<()> {
    PROBE.with(|probe| {
        let mut probe = probe.borrow_mut();
        if let Some(probe) = probe.as_mut() {
            probe.events.push(name);
            if name == "recovery-target-synced" {
                if let Some((path, bytes)) = probe.replace.take() {
                    // Same authentic bytes on a DIFFERENT inode must not count
                    // as the inode whose successful fsync was just observed.
                    let replacement = path.with_extension("replacement");
                    std::fs::write(&replacement, bytes)?;
                    std::fs::set_permissions(&replacement, std::fs::Permissions::from_mode(0o600))?;
                    std::fs::rename(replacement, path)?;
                }
            }
            ensure!(probe.fail != Some(name), "injected {name}");
        }
        Ok(())
    })
}

struct RecordingFence {
    value: Option<Anchor>,
}
impl Fence for RecordingFence {
    fn preflight(&mut self, _: &Anchor) -> Result<()> {
        Ok(())
    }
    fn load(&mut self) -> Result<Option<Anchor>> {
        Ok(self.value.clone())
    }
    fn compare_and_advance(&mut self, old: Option<&Anchor>, next: &Anchor) -> Result<()> {
        event("fence-cas")?;
        ensure!(self.value.as_ref() == old, "test CAS mismatch");
        self.value = Some(next.clone());
        Ok(())
    }
}
fn empty() -> Snapshot {
    Snapshot {
        known: vec![],
        payloads: vec![],
        unknown: vec![],
        metadata: serde_json::json!({}),
    }
}
fn fixture() -> (tempfile::TempDir, RecordingFence, ProtectedStore) {
    let dir = tempfile::tempdir().unwrap();
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let first = Prepared::new(empty(), [3; 32], 1, 20, &[7; 32]).unwrap();
    let mut fence = RecordingFence { value: None };
    let store = ProtectedStore::provision(dir.path(), [7; 32], first, &mut fence).unwrap();
    (dir, fence, store)
}
fn interrupted_write(cut: &'static str) -> (tempfile::TempDir, RecordingFence, Anchor) {
    let (dir, mut fence, mut store) = fixture();
    let old = fence.value.clone();
    let prepared = store.prepare(empty(), 21).unwrap();
    let next = prepared.anchor().clone();
    let bytes = prepared.encrypted.clone();
    let probe = ProbeGuard::start(Some(cut));
    let error = store.commit(prepared, &mut fence).err().unwrap();
    assert!(error.to_string().contains(cut));
    let expected = match cut {
        "write-complete" => vec!["write-complete"],
        "write-target-sync" => vec!["write-complete", "write-target-sync"],
        "write-directory-sync" => vec![
            "write-complete",
            "write-target-sync",
            "write-target-synced",
            "write-directory-sync",
        ],
        _ => panic!("unknown write cut"),
    };
    assert_eq!(probe.events(), expected);
    assert_eq!(fence.value, old);
    assert!(store.prepare(empty(), 21).is_err());
    assert_eq!(std::fs::read(dir.path().join(slot(&next))).unwrap(), bytes);
    let control: Control = serde_json::from_slice(
        &crate::storage_crypto::open(
            &read_file(&store.dir, CONTROL, CONTROL_ONE).unwrap(),
            &[7; 32],
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(control.current, old);
    assert_eq!(control.next, Some(next.clone()));
    drop(probe);
    drop(store); // Releases every store descriptor/lock before real reopen.
    (dir, fence, next)
}
fn success_events() -> Vec<&'static str> {
    vec![
        "recovery-authenticated",
        "recovery-target-sync",
        "recovery-target-synced",
        "recovery-directory-sync",
        "recovery-directory-synced",
        "recovery-bound",
        "fence-cas",
        "recovery-finalize",
        "recovery-finalized",
    ]
}

#[test]
fn r1_complete_write_and_sync_failures_reopen_in_exact_order() {
    for cut in [
        "write-complete",
        "write-target-sync",
        "write-directory-sync",
    ] {
        for already_next in [false, true] {
            let (dir, mut fence, next) = interrupted_write(cut);
            // Explicit model of already-next authority, NOT durable fence proof.
            if already_next {
                fence.value = Some(next.clone());
            }
            let probe = ProbeGuard::start(None);
            let (store, _) = ProtectedStore::recover(dir.path(), [7; 32], &mut fence).unwrap();
            assert_eq!(probe.events(), success_events());
            assert_eq!(store.current(), &next);
            assert_eq!(fence.value, Some(next.clone()));
            drop(probe);
            drop(store);
            let (store, _) = ProtectedStore::recover(dir.path(), [7; 32], &mut fence).unwrap();
            assert_eq!(store.current(), &next);
        }
    }
}

#[test]
fn r1_recovery_sync_errors_preserve_intent_and_authority_on_repeated_reopen() {
    for failed_sync in ["recovery-target-sync", "recovery-directory-sync"] {
        for already_next in [false, true] {
            let (dir, mut fence, next) = interrupted_write("write-complete");
            if already_next {
                fence.value = Some(next.clone());
            }
            let authority = fence.value.clone();
            let intent = std::fs::read(dir.path().join(CONTROL)).unwrap();
            let target = std::fs::read(dir.path().join(slot(&next))).unwrap();
            for _ in 0..2 {
                let probe = ProbeGuard::start(Some(failed_sync));
                let error = ProtectedStore::recover(dir.path(), [7; 32], &mut fence)
                    .err()
                    .unwrap();
                assert!(error.to_string().contains(failed_sync));
                let all = success_events();
                let cut = all.iter().position(|event| *event == failed_sync).unwrap();
                assert_eq!(probe.events(), all[..=cut]);
                assert_eq!(fence.value, authority);
                assert_eq!(std::fs::read(dir.path().join(CONTROL)).unwrap(), intent);
                assert_eq!(std::fs::read(dir.path().join(slot(&next))).unwrap(), target);
                assert!(!dir.path().join(TEMP).exists());
            }
            let probe = ProbeGuard::start(None);
            let (store, _) = ProtectedStore::recover(dir.path(), [7; 32], &mut fence).unwrap();
            assert_eq!(probe.events(), success_events());
            assert_eq!(store.current(), &next);
        }
    }
}

#[test]
fn r1_identical_ciphertext_replacement_is_not_the_synced_inode() {
    for already_next in [false, true] {
        let (dir, mut fence, next) = interrupted_write("write-complete");
        if already_next {
            fence.value = Some(next.clone());
        }
        let authority = fence.value.clone();
        let intent = std::fs::read(dir.path().join(CONTROL)).unwrap();
        let target = dir.path().join(slot(&next));
        let bytes = std::fs::read(&target).unwrap();
        let probe = ProbeGuard::start(None);
        PROBE.with(|probe| probe.borrow_mut().as_mut().unwrap().replace = Some((target, bytes)));
        let error = ProtectedStore::recover(dir.path(), [7; 32], &mut fence)
            .err()
            .unwrap();
        assert!(error
            .to_string()
            .contains("recovery target identity changed"));
        assert!(!probe.events().contains(&"fence-cas"));
        assert!(!probe.events().contains(&"recovery-finalize"));
        assert_eq!(fence.value, authority);
        assert_eq!(std::fs::read(dir.path().join(CONTROL)).unwrap(), intent);
    }
}

#[test]
fn r1_unauthenticated_target_never_reaches_recovery_sync_or_cas() {
    for already_next in [false, true] {
        let (dir, mut fence, next) = interrupted_write("write-complete");
        if already_next {
            fence.value = Some(next.clone());
        }
        let authority = fence.value.clone();
        let intent = std::fs::read(dir.path().join(CONTROL)).unwrap();
        std::fs::write(dir.path().join(slot(&next)), b"torn").unwrap();
        let probe = ProbeGuard::start(None);
        assert!(ProtectedStore::recover(dir.path(), [7; 32], &mut fence).is_err());
        assert!(probe.events().is_empty());
        assert_eq!(fence.value, authority);
        assert_eq!(std::fs::read(dir.path().join(CONTROL)).unwrap(), intent);
    }
}

// A genuine child-process termination/reopen regression SOURCE. This child
// exits at the post-write/pre-fsync seam without unwinding, not a power-loss
// emulator. Parent retains only test authority; real fence qualification open.
#[test]
fn r1_process_child() {
    let Some(path) = std::env::var_os("ARCHY_R1_CHILD_DIRECTORY") else {
        return;
    };
    let value: Anchor =
        serde_json::from_str(&std::env::var("ARCHY_R1_CHILD_ANCHOR").unwrap()).unwrap();
    let mut fence = RecordingFence { value: Some(value) };
    let (mut store, _) = ProtectedStore::recover(Path::new(&path), [7; 32], &mut fence).unwrap();
    let prepared = store.prepare(empty(), 21).unwrap();
    let _probe = ProbeGuard::start(None);
    // event() invokes this only in this explicitly selected child.
    CHILD_EXIT.with(|exit| exit.set(true));
    let _ = store.commit(prepared, &mut fence);
    panic!("child missed complete-write cut");
}
thread_local! { static CHILD_EXIT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) }; }
pub(super) fn exit_after_complete_write() {
    CHILD_EXIT.with(|exit| {
        if exit.get() {
            std::process::exit(73);
        }
    });
}
#[test]
fn r1_process_exit_after_complete_write_reopens_before_authorizing() {
    for already_next in [false, true] {
        let (dir, mut fence, store) = fixture();
        let anchor = serde_json::to_string(store.current()).unwrap();
        drop(store);
        let module = module_path!().split_once("::").unwrap().1;
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                &format!("{module}::r1_process_child"),
                "--nocapture",
            ])
            .env("ARCHY_R1_CHILD_DIRECTORY", dir.path())
            .env("ARCHY_R1_CHILD_ANCHOR", anchor)
            .spawn()
            .unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let status = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break status;
            }
            if std::time::Instant::now() >= deadline {
                child.kill().unwrap();
                child.wait().unwrap();
                panic!("R1 child exceeded fixed test bound");
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        };
        assert_eq!(status.code(), Some(73));
        assert_eq!(fence.value.as_ref().unwrap().revision, 1);
        let control: Control = serde_json::from_slice(
            &crate::storage_crypto::open(
                &std::fs::read(dir.path().join(CONTROL)).unwrap(),
                &[7; 32],
            )
            .unwrap(),
        )
        .unwrap();
        assert_eq!(control.current, fence.value);
        let next = control.next.clone().unwrap();
        // Model an already-next fence separately from process termination;
        // this does NOT qualify an independently durable production fence.
        if already_next {
            fence.value = Some(next.clone());
        }
        let probe = ProbeGuard::start(None);
        let (store, _) = ProtectedStore::recover(dir.path(), [7; 32], &mut fence).unwrap();
        assert_eq!(probe.events(), success_events());
        assert_eq!(store.current(), &next);
        assert_eq!(fence.value, Some(next));
    }
}
// End R1 process regressions
