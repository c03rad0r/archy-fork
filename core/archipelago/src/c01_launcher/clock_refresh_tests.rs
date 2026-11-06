//! Production normal caller/Bridge/control loop across real app/authority PIDs.
//! NTS, collector namespace transition and outer cgroup are fixture seams.
//! Clock mechanism qualification only; no actual namespace isolation claim.
use super::*;
use crate::federation::pending::correlation::protected_owner;
use crate::federation::platform_clock::independent_driver::epoch;
use crate::federation::protected_storage::{self as storage, Fence};
use std::os::unix::fs::PermissionsExt;
use std::time::Duration;

const APP: u32 = 61021;
const AUTH: u32 = 61022;
fn config() -> serde_json::Value {
    serde_json::from_slice(
        &std::fs::read(std::env::var("C01_NORMAL_REFRESH_CASE").unwrap()).unwrap(),
    )
    .unwrap()
}
fn control() -> OwnedFd {
    unsafe {
        OwnedFd::from_raw_fd(
            std::env::var("C01_NORMAL_REFRESH_FD")
                .unwrap()
                .parse()
                .unwrap(),
        )
    }
}
fn bind_listener(address: &str) -> OwnedFd {
    let fd = unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC, 0) };
    assert!(fd >= 0);
    let fd = unsafe { OwnedFd::from_raw_fd(fd) };
    let mut a: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    a.sun_family = libc::AF_UNIX as _;
    for (d, s) in a.sun_path[1..].iter_mut().zip(address.as_bytes()) {
        *d = *s as _;
    }
    let len = std::mem::offset_of!(libc::sockaddr_un, sun_path) + 1 + address.len();
    assert_eq!(
        unsafe {
            libc::bind(
                fd.as_raw_fd(),
                (&a as *const libc::sockaddr_un).cast(),
                len as _,
            )
        },
        0
    );
    assert_eq!(unsafe { libc::listen(fd.as_raw_fd(), 4) }, 0);
    stage::require_listener(&fd).unwrap();
    fd
}
fn accept_app(listener: &OwnedFd) -> OwnedFd {
    stage::wait(listener, stage::now().unwrap() + 120_000_000_000).unwrap();
    let fd = unsafe {
        libc::accept4(
            listener.as_raw_fd(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            libc::SOCK_CLOEXEC,
        )
    };
    assert!(fd >= 0);
    unsafe { OwnedFd::from_raw_fd(fd) }
}

#[test]
#[ignore = "normal authority subprocess entry, invoked by integration parent"]
fn normal_refresh_authority_process() {
    assert_eq!(std::env::var("ARCHY_TEST_ISOLATED").as_deref(), Ok("1"));
    assert_eq!(unsafe { libc::geteuid() }, AUTH);
    let c = config();
    let control = control();
    passcred(&control).unwrap();
    let listener = bind_listener(c["address"].as_str().unwrap());
    stage::send(&control, b"LISTENING").unwrap();
    let app: Peer = serde_json::from_slice(
        &receive_parent(&control, stage::now().unwrap() + 120_000_000_000).unwrap(),
    )
    .unwrap();
    let binding: Binding = serde_json::from_value(c["binding"].clone()).unwrap();
    let mut session =
        service::Session::from_launcher(accept_app(&listener), app.identity(), binding.clone())
            .unwrap();
    let root = PathBuf::from(c["root"].as_str().unwrap());
    let mut authority = service::AuthorityService::with_epoch_store(
        service::AuthorityStore::recover(&root.join("authority"), [9; 32], binding.clone())
            .unwrap(),
        epoch::EpochStore::recover(
            &root.join("epoch"),
            [7; 32],
            binding.clone(),
            serde_json::from_value(c["delegation"].clone()).unwrap(),
        )
        .unwrap(),
    )
    .unwrap();
    let challenge = authority.prepare_epoch_recovery(&session).unwrap();
    stage::send(
        &control,
        &serde_json::to_vec(&serde_json::json!({"status":"EPOCH_CONTEXT","challenge":challenge}))
            .unwrap(),
    )
    .unwrap();
    stage::epoch_administrator_control(&control, &mut authority).unwrap();
    let (admin, peer) =
        stage::accept_administrator(&control, listener.try_clone().unwrap()).unwrap();
    authority
        .authorize_epoch_recovery(admin, peer.identity(), &session)
        .unwrap();
    stage::send(&control, b"AUTHORIZED").unwrap();
    // Same loop that the normal c01-authority-v4 entry executes.
    let _ = super::super::run_authority_loop(
        &mut authority,
        &mut session,
        &listener,
        &control,
        app.identity(),
        &binding,
        true,
    );
}

#[test]
#[ignore = "normal application subprocess entry, invoked by integration parent"]
fn normal_refresh_application_process() {
    assert_eq!(std::env::var("ARCHY_TEST_ISOLATED").as_deref(), Ok("1"));
    assert_eq!(unsafe { libc::geteuid() }, APP);
    let c = config();
    let control = control();
    passcred(&control).unwrap();
    let authority: Peer = serde_json::from_slice(
        &receive_parent(&control, stage::now().unwrap() + 120_000_000_000).unwrap(),
    )
    .unwrap();
    let settings = Configuration {
        version: 1,
        address: c["address"].as_str().unwrap().into(),
    };
    let fd = connect(&settings, authority.identity()).unwrap();
    stage::send(&control, b"CONNECTED").unwrap();
    assert_eq!(
        receive_parent(&control, stage::now().unwrap() + 120_000_000_000).unwrap(),
        b"INITIAL_AUTHORIZED"
    );
    stage::install_application(control).unwrap();
    let root = PathBuf::from(c["root"].as_str().unwrap());
    let data = root.join("data");
    let binding: Binding = serde_json::from_value(c["binding"].clone()).unwrap();
    protected_owner::install_with_clock_refresh(
        data.clone(),
        root.join("snapshot"),
        [8; 32],
        fd,
        authority.identity(),
        binding,
        Some(settings),
    )
    .unwrap();
    stage::application_recovered(true).unwrap();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    stage::application_listening(&listener).unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        use crate::federation::clock_fence::{OriginalHorizon,LIFETIME_SECONDS};
        protected_owner::fixture_clock_refresh_seed(&data).await.unwrap();
        let now=std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
        let original=OriginalHorizon::from_signed_origin(now-LIFETIME_SECONDS+1).unwrap();
        let uncertain=c["uncertain"].as_bool().unwrap();
        let mut invoked=false;
        for _ in 0..50 {
            let result=protected_owner::fixture_clock_refresh_effect(&data,"refresh-op-1".into(),original,uncertain).await;
            if result.is_ok() || result.as_ref().is_err_and(|e|e.to_string().contains("EffectUncertain")) {invoked=true;break;}
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(invoked);
        if uncertain {
            std::fs::write(data.join("refresh-result.json"),b"{\"uncertain_effect\":true,\"ready\":false}").unwrap();
            tokio::time::sleep(Duration::from_millis(200)).await;return;
        }
        let before=protected_owner::fixture_clock_refresh_evidence(&data).await.unwrap();
        let mut domains=vec![before["domain"].clone()];let mut after=before.clone();
        for _ in 0..500 {
            if let Ok(next)=protected_owner::fixture_clock_refresh_evidence(&data).await {
                if !domains.contains(&next["domain"]) {domains.push(next["domain"].clone());after=next;}
                if domains.len()==3 {break;}
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(domains.len(),3,"normal caller did not automatically recover two epochs");
        for key in ["file_sha256","fresh","deferred","mints","approvers","anchor"] {assert_eq!(before[key],after[key],"handover changed {key}");}
        assert!(protected_owner::fixture_clock_refresh_effect(&data,"refresh-op-1".into(),original,false).await.is_err());
        assert!(protected_owner::fixture_clock_refresh_effect(&data,"refresh-op-2".into(),original,false).await.is_err());
        let fresh=OriginalHorizon::from_signed_origin(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs()).unwrap();
        let mut fresh_effect=false;
        for _ in 0..50 {
            if protected_owner::fixture_clock_refresh_effect(&data,"refresh-op-3".into(),fresh,false).await.is_ok(){fresh_effect=true;break;}
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(fresh_effect);
        std::fs::write(data.join("refresh-result.json"),serde_json::to_vec(&serde_json::json!({"before":before,"after":after,"domains":domains,"new_request_succeeded":true,"old_consumed_and_expired_refused":true,"pid":std::process::id()})).unwrap()).unwrap();
    });
}

struct InitialFence(service::AuthorityService);
impl Fence for InitialFence {
    fn load(&mut self) -> Result<Option<storage::Anchor>> {
        self.0.fixture_load()
    }
    fn preflight(&mut self, next: &storage::Anchor) -> Result<()> {
        self.0.fixture_preflight(next)
    }
    fn compare_and_advance(
        &mut self,
        expected: Option<&storage::Anchor>,
        next: &storage::Anchor,
    ) -> Result<()> {
        self.0.fixture_advance(expected, next)
    }
}
#[test]
fn normal_caller_bridge_and_authority_loop_clock_handover_multiprocess() {
    assert_eq!(std::env::var("ARCHY_TEST_ISOLATED").as_deref(), Ok("1"));
    assert_eq!(unsafe { libc::geteuid() }, 0);
    for uncertain in [false, true] {
        let root = tempfile::tempdir().unwrap();
        std::fs::set_permissions(root.path(), std::fs::Permissions::from_mode(0o711)).unwrap();
        for name in ["data", "snapshot", "authority", "epoch"] {
            let p = root.path().join(name);
            std::fs::create_dir(&p).unwrap();
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        let identity = root.path().join("data/identity");
        std::fs::create_dir(&identity).unwrap();
        std::fs::set_permissions(&identity, std::fs::Permissions::from_mode(0o700)).unwrap();
        let keys = nostr_sdk::prelude::Keys::parse(&"03".repeat(32)).unwrap();
        std::fs::write(identity.join("nostr_secret"), "03".repeat(32)).unwrap();
        std::fs::set_permissions(
            identity.join("nostr_secret"),
            std::fs::Permissions::from_mode(0o600),
        )
        .unwrap();
        let binding = Binding {
            local_identity: keys.public_key().to_bytes(),
            incarnation: [2; 32],
            reader_schema: 2,
            writer_schema: 2,
        };
        let mut fence = InitialFence(service::AuthorityService::new(
            service::AuthorityStore::provision(
                &root.path().join("authority"),
                [9; 32],
                binding.clone(),
            )
            .unwrap(),
        ));
        let snapshot =
            protected_owner::empty_provisioning_snapshot(&hex::encode(binding.local_identity))
                .unwrap();
        let prepared =
            storage::Prepared::new(snapshot, binding.incarnation, 1, 0, &[8; 32]).unwrap();
        drop(
            storage::ProtectedStore::provision(
                &root.path().join("snapshot"),
                [8; 32],
                prepared,
                &mut fence,
            )
            .unwrap(),
        );
        drop(fence);
        let model = crate::federation::platform_clock::characterized::CharacterizedModel {
            identity: crate::federation::platform_clock::characterized::platform_identity()
                .unwrap(),
            evidence_sha256: [4; 32],
            additive: Duration::from_nanos(80_727_399),
            rate_numerator: 39_838_449,
            rate_denominator: 225_169_318_399,
            max_raw_holdover: Duration::from_secs(10),
            max_reference_age: Duration::from_secs(8),
            max_adjustment: Duration::from_secs(1),
            association_multiplier: 2,
        };
        let delegation = epoch::IssuerDelegation {
            id: [3; 32],
            allow_wake: false,
            allow_refresh: true,
            max_awake: Duration::from_secs(2),
            characterized: Some(model),
        };
        drop(
            epoch::EpochStore::provision(
                &root.path().join("epoch"),
                [7; 32],
                binding.clone(),
                delegation.clone(),
            )
            .unwrap(),
        );
        fn chown_tree(path: &Path, uid: u32) {
            let c = std::ffi::CString::new(path.as_os_str().as_encoded_bytes()).unwrap();
            assert_eq!(unsafe { libc::chown(c.as_ptr(), uid, uid) }, 0);
            if path.is_dir() {
                for e in std::fs::read_dir(path).unwrap() {
                    chown_tree(&e.unwrap().path(), uid);
                }
            }
        }
        for name in ["data", "snapshot"] {
            chown_tree(&root.path().join(name), APP);
        }
        for name in ["authority", "epoch"] {
            chown_tree(&root.path().join(name), AUTH);
        }
        let executable = root.path().join("native-tests");
        std::fs::copy(std::env::current_exe().unwrap(), &executable).unwrap();
        std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o755)).unwrap();
        let address = format!("archy-c01-authority-{}", uuid::Uuid::new_v4().simple());
        let case = root.path().join("case.json");
        std::fs::write(&case,serde_json::to_vec(&serde_json::json!({"root":root.path(),"binding":binding,"delegation":delegation,"address":address,"uncertain":uncertain})).unwrap()).unwrap();
        std::fs::set_permissions(&case, std::fs::Permissions::from_mode(0o644)).unwrap();
        let driver = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/regression/c01-clock-refresh.py");
        // The isolated runner starts in the selected worktree's core directory.
        // Reject shared-target artifacts compiled from a different frozen tree.
        let active_manifest = std::env::current_dir().unwrap().join("archipelago");
        assert_eq!(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .canonicalize()
                .unwrap(),
            active_manifest.canonicalize().unwrap(),
            "test executable was compiled from a different source tree; rebuild"
        );
        assert_eq!(
            std::fs::read_to_string(&driver).unwrap(),
            include_str!("../../../../tests/regression/c01-clock-refresh.py"),
            "clock fixture differs from compiled source; rebuild"
        );
        let result = std::process::Command::new("/usr/bin/python3")
            .arg("-B")
            .arg(driver)
            .arg(&executable)
            .arg(&case)
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        );
        eprintln!(
            "NORMAL_CALLER_CLOCK_HANDOVER {}",
            String::from_utf8_lossy(&result.stdout)
        );
    }
}
