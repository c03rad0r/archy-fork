//! Explicit private-composition entry point. Never run by ordinary unit tests.
use super::*;
use std::os::fd::AsRawFd;
use std::path::PathBuf;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires the disposable C01 network PID1 fixture"]
async fn serve() {
    assert_eq!(std::env::var("C01_NETWORK_FIXTURE").unwrap(), "1");
    assert!(std::path::Path::new("/run/.containerenv").exists());
    assert_eq!(
        std::fs::read_to_string("/run/c01-network-fixture").unwrap(),
        "private-network-composition\n"
    );
    let role = std::env::var("C01_DNS_ROLE").unwrap();
    assert!(matches!(role.as_str(), "host" | "managed"));
    let root = PathBuf::from(format!("/run/c01-fixture-{role}"));
    let mut listener_fd = None;
    let mut session = None;
    if role == "managed" {
        assert_eq!(unsafe { libc::geteuid() }, 61001);
        crate::session::bind_protected_root(&root).unwrap();
        use std::os::fd::{FromRawFd, OwnedFd};
        let raw =
            unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC, 0) };
        assert!(raw >= 0);
        let mut address: libc::sockaddr_un = unsafe { std::mem::zeroed() };
        address.sun_family = libc::AF_UNIX as _;
        for (slot, byte) in address
            .sun_path
            .iter_mut()
            .zip(b"/run/c01-fixture-managed/host.sock\0")
        {
            *slot = *byte as _;
        }
        assert_eq!(
            unsafe {
                libc::connect(
                    raw,
                    (&address as *const libc::sockaddr_un).cast(),
                    std::mem::size_of_val(&address) as _,
                )
            },
            0
        );
        crate::host_access::install(unsafe { OwnedFd::from_raw_fd(raw) }).unwrap();
        let end = tokio::time::Instant::now() + std::time::Duration::from_secs(15);
        while !root.join("host-ready").exists() {
            assert!(tokio::time::Instant::now() < end);
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        assert!(crate::fips::iface::addresses_on("fips0").is_empty());
        let facts = crate::fips::service::public_facts().await.unwrap();
        assert_eq!(facts.address, Some("fd00:20::2".parse().unwrap()));
        assert_eq!(facts.service_state, "active");
        std::fs::write(
            root.join("host-facts.json"),
            serde_json::to_vec(&facts).unwrap(),
        )
        .unwrap();
        let sessions = crate::session::SessionStore::new_for_tests(root.join("sessions.json"));
        session = Some(sessions.create().await);
        let mut gate = AppGate::new(
            sessions,
            crate::auth::AuthManager::new(root.clone()),
            crate::rate_limit::LoginRateLimiter::new(),
            root.clone(),
        );
        gate.tls = Arc::new(crate::appgate::tls::GateTls::with_paths(
            root.join("cert.pem"),
            root.join("key.pem"),
        ));
        let app = GatedPort {
            guest_access: false,
            port: 18001,
            app_id: "fixture".into(),
            app_name: "Private composition".into(),
            icon: None,
            declared: true,
            session_passthrough: false,
            auth_enabled: true,
        };
        *gate.port_map.write().await = crate::appgate::identity::test_port_map(app.clone());
        let gate = Arc::new(gate);
        let listener = TcpListener::bind("127.0.0.2:18001").await.unwrap();
        listener_fd = Some(listener.as_raw_fd());
        tokio::spawn(async move {
            loop {
                let (stream, peer) = listener.accept().await.unwrap();
                tokio::spawn(serve_connection(stream, peer, gate.clone(), app.clone()));
            }
        });
        let state:crate::publishing::State=serde_json::from_value(serde_json::json!({
            "schema":1,"version":1,"connections":["fips","tor"],"projects":{"fixture-site":{
                "id":"fixture-site","name":"Fixture website","routes":["fips","tor"],"domain":null,
                "draft":"","revisions":[],"fips_publication":{"port":32000,"html":"website-fips-marker","created_at":"fixture"},
                "tor_publication":{"port":32100,"html":"website-tor-marker","created_at":"fixture"}
            }}
        })).unwrap();
        crate::publishing::serving::replace_snapshot(state).await;
        for (port, route) in [
            (32000, crate::publishing::Route::Fips),
            (32100, crate::publishing::Route::Tor),
        ] {
            let bind = crate::publishing::serving::fips_listener_address(
                facts.address.unwrap(),
                port,
                true,
            );
            let listener = TcpListener::bind(bind).await.unwrap();
            tokio::spawn(crate::publishing::serving::listen(
                listener,
                "fixture-site".into(),
                port,
                route,
            ));
        }
        let peer_listener = TcpListener::bind("127.0.0.1:5679").await.unwrap();
        tokio::spawn(async move {
            loop {
                let (stream, _) = peer_listener.accept().await.unwrap();
                tokio::spawn(async move {
                    let service = hyper::service::service_fn(
                        |request: hyper::Request<hyper::Body>| async move {
                            let allowed = crate::server::is_peer_allowed_path(request.uri().path());
                            Ok::<_, std::convert::Infallible>(
                                hyper::Response::builder()
                                    .status(if allowed { 200 } else { 403 })
                                    .body(hyper::Body::from("restricted-peer-fixture"))
                                    .unwrap(),
                            )
                        },
                    );
                    let _ = hyper::server::conn::Http::new()
                        .serve_connection(stream, service)
                        .await;
                });
            }
        });
        let observation_root = root.clone();
        tokio::spawn(async move {
            for _ in 0..100 {
                if let Ok(bytes) = crate::host_access::execute(
                    crate::host_access::capabilities::Operation::GatePublicFacts,
                )
                .await
                {
                    if let Ok(facts) = serde_json::from_slice::<
                        crate::host_access::capabilities::gate_facts::Facts,
                    >(&bytes)
                    {
                        if facts
                            .gates
                            .iter()
                            .any(|gate| gate.pid == std::process::id() && gate.port == 19001)
                        {
                            std::fs::write(observation_root.join("gate-facts.json"), bytes)
                                .unwrap();
                            return;
                        }
                    }
                }
                tokio::time::sleep(std::time::Duration::from_millis(200)).await;
            }
            panic!("independent gate observation unavailable");
        });
    }
    let daemon = mdns_sd::ServiceDaemon::new().unwrap();
    let properties: std::collections::HashMap<String, String> = [
        ("fixture".into(), role.clone()),
        ("did".into(), format!("did:example:c01-{role}")),
        (
            "pubkey".into(),
            "79be667ef9dcbbac55a06295ce870b07029bfcdb2dce28d959f2815b16f81798".into(),
        ),
    ]
    .into_iter()
    .collect();
    let info = mdns_sd::ServiceInfo::new(
        "_archipelago._tcp.local.",
        &format!("c01-{role}"),
        &format!("c01-{role}.local."),
        if role == "managed" {
            "192.0.2.2,fd00:10::2"
        } else {
            "192.0.2.3,fd00:10::3"
        },
        if role == "managed" { 18001 } else { 18002 },
        Some(properties),
    )
    .unwrap();
    daemon.register(info).unwrap();
    let receiver = daemon.browse("_archipelago._tcp.local.").unwrap();
    let seen_root = root.clone();
    let own_role = role.clone();
    tokio::task::spawn_blocking(move || {
        while let Ok(event) = receiver.recv() {
            if let mdns_sd::ServiceEvent::ServiceResolved(info) = event {
                let other = info
                    .get_properties()
                    .get("fixture")
                    .map(|v| v.val_str().to_owned());
                if other.as_deref().is_some_and(|value| value != own_role)
                    && !info.get_addresses().is_empty()
                {
                    std::fs::write(seen_root.join("seen.json"),serde_json::to_vec(&serde_json::json!({
                        "discovered":other,"fullname":info.get_fullname(),"port":info.get_port(),
                        "addresses":info.get_addresses().iter().map(ToString::to_string).collect::<Vec<_>>()
                    })).unwrap()).unwrap();
                }
            }
        }
    });
    std::fs::write(
        root.join("ready.json"),
        serde_json::to_vec(&serde_json::json!({
            "pid":std::process::id(),"listener_fd":listener_fd,"fixture_session":session
        }))
        .unwrap(),
    )
    .unwrap();
    tokio::time::sleep(std::time::Duration::from_secs(180)).await;
    daemon.shutdown().unwrap();
}
