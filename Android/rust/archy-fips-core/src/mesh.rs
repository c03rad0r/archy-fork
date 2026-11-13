//! Mesh lifecycle: identity, config assembly, and the node task.
//!
//! Host-buildable (no JNI) so the config/identity logic is unit-testable;
//! only [`start`] needs a real TUN fd and therefore only runs on-device.

use std::os::fd::{FromRawFd, OwnedFd};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{anyhow, Context, Result};
use fips::config::{NostrRendezvousPolicy, PeerConfig, TransportInstances, UdpConfig};
use fips::{Config, Identity, Node};
use tokio::sync::Notify;

/// How long `start` waits for the node to come up (TUN attach + transports).
const START_TIMEOUT: Duration = Duration::from_secs(15);

/// How long `stop` waits for the node task to drain.
const STOP_TIMEOUT: Duration = Duration::from_secs(5);

struct MeshHandle {
    runtime: tokio::runtime::Runtime,
    udp_sockets: Arc<Mutex<Vec<OwnedFd>>>,
    task: Option<tokio::task::JoinHandle<()>>,
    shutdown: Arc<Notify>,
    running: Arc<AtomicBool>,
    npub: String,
    address: String,
    #[cfg(feature = "experimental-usb")]
    usb: UsbSession,
}

#[cfg(feature = "experimental-usb")]
struct UsbSession {
    generation: u64,
    attach: fips::transport::usb::UsbAttach,
}

#[cfg(feature = "experimental-usb")]
static USB_IDS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

static LIFECYCLE: Mutex<()> = Mutex::new(());
static MESH: Mutex<Option<MeshHandle>> = Mutex::new(None);

#[derive(Debug, Clone)]
pub struct IdentityInfo {
    pub secret_hex: String,
    pub npub: String,
    /// The phone's own ULA on the mesh (fd::/8), for VpnService.addAddress.
    pub address: String,
}

/// Generate a fresh mesh identity from the OS CSPRNG.
pub fn generate_identity() -> Result<IdentityInfo> {
    // ~1 in 2^128 chance a candidate is off the curve; loop regardless.
    loop {
        let mut bytes = [0u8; 32];
        getrandom::getrandom(&mut bytes).context("OS RNG")?;
        if let Ok(id) = Identity::from_secret_bytes(&bytes) {
            return Ok(IdentityInfo {
                secret_hex: hex::encode(bytes),
                npub: id.npub(),
                address: id.address().to_ipv6().to_string(),
            });
        }
    }
}

/// Re-derive npub + ULA from a stored secret.
pub fn derive_identity(secret: &str) -> Result<IdentityInfo> {
    let id = Identity::from_secret_str(secret).map_err(|e| anyhow!("bad secret: {e}"))?;
    Ok(IdentityInfo {
        secret_hex: secret.to_string(),
        npub: id.npub(),
        address: id.address().to_ipv6().to_string(),
    })
}

/// Build the phone-side node config: leaf-only (never routes third-party
/// traffic — battery), no DNS responder, TUN enabled but attached to the
/// VpnService fd rather than created.
///
/// `listen_port` 0 = ephemeral UDP (outbound-only, the default posture).
/// Non-zero = fixed UDP bind so a nearby phone can dial us directly over a
/// local link (party mode); leaf_only still guarantees we never carry
/// third-party transit even while accepting an inbound link.
pub fn build_config(secret: &str, peers: Vec<PeerConfig>, listen_port: u16) -> Config {
    let mut cfg = Config::default();
    cfg.node.identity.nsec = Some(secret.to_string());
    cfg.node.identity.persistent = false;
    cfg.node.leaf_only = true;
    // Android uses JNI diagnostics; the desktop /run control socket is not
    // available in the app sandbox.
    cfg.node.control.enabled = false;
    cfg.tun.enabled = true;
    cfg.tun.mtu = Some(1280);
    cfg.dns.enabled = false;
    cfg.transports.udp = TransportInstances::Single(UdpConfig {
        bind_addr: Some(format!("0.0.0.0:{listen_port}")),
        ..Default::default()
    });
    // TCP with no bind_addr = outbound-only (fallback when UDP is blocked).
    cfg.transports.tcp = TransportInstances::Single(Default::default());
    #[cfg(feature = "experimental-usb")]
    {
        cfg.node.path.enabled = true;
        cfg.transports.usb = TransportInstances::Single(fips::config::UsbConfig {
            role: fips::config::TransportRole::Preferred,
            // Android owns device enumeration and permission, not libusb.
            host: Some(false),
            ..Default::default()
        });
    }
    // Fast-connect profile — a phone opens the app and expects the node NOW.
    // Stock pacing is tuned for always-on routers: a failed discovery backs
    // off 30s, session resends gap out to 8-16s, dead links redial at
    // 5s→300s. Over 5G that stacked into a ~40s first connect (observed
    // 2026-07-24: anchor +10s, session +40s). Retries only fire while a
    // link/session is down, so steady-state traffic is unchanged.
    cfg.node.retry.base_interval_secs = 1; // dead-link redial 1s,2s,4s…
    cfg.node.retry.max_backoff_secs = 30; // …capped at 30s, not 5 min
    cfg.node.retry.max_retries = 30;
    cfg.node.rate_limit.handshake_resend_interval_ms = 400;
    cfg.node.rate_limit.handshake_resend_backoff = 1.5;
    cfg.node.rate_limit.handshake_max_resends = 10;
    // Current upstream lookup pacing is [1, 2, 4, 8] seconds with no
    // additional post-failure suppression. Retain its tested defaults.
    // Resolve public endpoints only for identities already in the selected
    // node/anchor configuration. Static LAN/TCP addresses remain first choice.
    // Phones consume adverts but do not publish a public endpoint advert.
    cfg.node.rendezvous.nostr.enabled = true;
    cfg.node.rendezvous.nostr.advertise = false;
    cfg.node.rendezvous.nostr.policy = NostrRendezvousPolicy::ConfiguredOnly;
    cfg.node.rendezvous.nostr.share_local_candidates = false;
    cfg.peers = peers
        .into_iter()
        .map(|mut peer| {
            peer.via_nostr = true;
            peer
        })
        .collect();
    cfg
}

/// Parse the peers JSON handed over from Kotlin. Shape = fips `PeerConfig`:
/// `[{"npub":"…","alias":"…","addresses":[{"transport":"udp","addr":"host:2121","priority":10},…]}]`
pub fn parse_peers(peers_json: &str) -> Result<Vec<PeerConfig>> {
    serde_json::from_str(peers_json).context("peers JSON")
}

/// Start the mesh node on the given TUN fd (from `VpnService.establish()`,
/// detached — the node owns it from here). Returns (npub, ula) on success.
/// Any previously running node is stopped first.
pub fn start(
    secret: &str,
    peers_json: &str,
    tun_fd: i32,
    listen_port: u16,
) -> Result<(String, String)> {
    let _lifecycle = LIFECYCLE.lock().unwrap();
    stop_inner();
    anyhow::ensure!(tun_fd >= 0, "invalid TUN descriptor");
    // Ownership crosses JNI once; every error path closes the descriptor.
    let tun = unsafe { OwnedFd::from_raw_fd(tun_fd) };

    let peers = parse_peers(peers_json)?;
    let config = build_config(secret, peers, listen_port);
    let mut node = Node::new(config).map_err(|e| anyhow!("node init: {e}"))?;
    #[cfg(feature = "experimental-usb")]
    let usb = UsbSession {
        generation: USB_IDS.fetch_add(1, Ordering::Relaxed),
        attach: node.enable_app_owned_usb(),
    };
    let (outbound, inbound) = node.enable_app_owned_tun();
    let udp_fds = node.enable_app_owned_udp_fd();
    let udp_sockets = Arc::new(Mutex::new(Vec::<OwnedFd>::new()));
    let npub = node.npub();
    let address = node.identity().address().to_ipv6().to_string();

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .thread_name("archy-fips")
        .build()
        .context("tokio runtime")?;

    let shutdown = Arc::new(Notify::new());
    let running = Arc::new(AtomicBool::new(false));
    let (started_tx, started_rx) = tokio::sync::oneshot::channel::<Result<()>>();

    let task = {
        let udp_sockets = udp_sockets.clone();
        let shutdown = shutdown.clone();
        let running = running.clone();
        runtime.spawn(async move {
            if let Err(e) = node.start().await {
                let _ = started_tx.send(Err(anyhow!("node start: {e}")));
                let _ = node.stop().await;
                return;
            }
            // Hold owned copies only while this node runs. JNI duplicates these
            // under the same lock, so Android never sees a reused borrowed fd.
            for socket in udp_fds.try_iter().collect::<Vec<_>>() {
                let fd = unsafe { libc::fcntl(socket.fd, libc::F_DUPFD_CLOEXEC, 0) };
                if fd < 0 {
                    udp_sockets.lock().unwrap().clear();
                    let _ = started_tx.send(Err(std::io::Error::last_os_error().into()));
                    let _ = node.stop().await;
                    return;
                }
                udp_sockets.lock().unwrap().push(unsafe { OwnedFd::from_raw_fd(fd) });
            }
            let pump = match crate::tun_pump::TunPump::start(tun, outbound, inbound, node.effective_ipv6_mtu().saturating_sub(60)) {
                Ok(pump) => pump,
                Err(e) => {
                    udp_sockets.lock().unwrap().clear();
                    let _ = started_tx.send(Err(e));
                    let _ = node.stop().await;
                    return;
                }
            };
            running.store(true, Ordering::SeqCst);
            let _ = started_tx.send(Ok(()));
            tokio::select! {
                result = node.run_rx_loop() => {
                    if let Err(e) = result {
                        tracing::error!("mesh rx loop error: {e}");
                    }
                }
                _ = shutdown.notified() => {}
                _ = async {
                    while pump.is_running() { tokio::time::sleep(Duration::from_millis(100)).await; }
                } => { tracing::warn!("TUN stopped; stopping mesh"); }
            }
            udp_sockets.lock().unwrap().clear();
            if let Err(e) = node.stop().await {
                tracing::warn!("mesh stop: {e}");
            }
            drop(pump);
            running.store(false, Ordering::SeqCst);
        })
    };

    let started = runtime.block_on(async { tokio::time::timeout(START_TIMEOUT, started_rx).await });
    let failure = match started {
        Ok(Ok(Ok(()))) => None,
        Ok(Ok(Err(e))) => Some(e),
        Ok(Err(_)) => Some(anyhow!("node task died during start")),
        Err(_) => Some(anyhow!("node start timed out")),
    };
    if let Some(e) = failure {
        task.abort();
        udp_sockets.lock().unwrap().clear();
        runtime.shutdown_timeout(Duration::from_secs(1));
        return Err(e);
    }

    *MESH.lock().unwrap() = Some(MeshHandle {
        runtime,
        udp_sockets,
        task: Some(task),
        shutdown,
        running,
        npub: npub.clone(),
        address: address.clone(),
        #[cfg(feature = "experimental-usb")]
        usb,
    });
    Ok((npub, address))
}

/// Stop the mesh node if running. Idempotent.
pub fn stop() {
    let _lifecycle = LIFECYCLE.lock().unwrap();
    stop_inner();
}

/// Zero for stable builds or a stopped node. Permission results must name the
/// exact native generation they were requested for, never a replacement node.
pub fn usb_generation() -> u64 {
    #[cfg(feature = "experimental-usb")]
    if let Ok(mesh) = MESH.lock() {
        if let Some(handle) = mesh.as_ref().filter(|h| h.running.load(Ordering::SeqCst)) {
            return handle.usb.generation;
        }
    }
    0
}

/// Takes ownership of every nonnegative descriptor, including on rejection.
/// No process-global pending queue: Android enumerates attachments after start.
pub fn attach_usb(fd: i32, host: bool, generation: u64) -> bool {
    if fd < 0 {
        return false;
    }
    // SAFETY: JNI's contract transfers a detached, exclusively owned fd.
    let owned = unsafe { OwnedFd::from_raw_fd(fd) };
    #[cfg(feature = "experimental-usb")]
    if let Ok(mesh) = MESH.lock() {
        if let Some(handle) = mesh.as_ref().filter(|h| {
            h.running.load(Ordering::SeqCst) && h.usb.generation == generation && generation != 0
        }) {
            let label = format!("android-{}", USB_IDS.fetch_add(1, Ordering::Relaxed));
            if host {
                handle.usb.attach.host_device(owned, label);
            } else {
                handle.usb.attach.accessory(owned, label);
            }
            return true;
        }
    }
    let _ = (host, generation);
    drop(owned);
    false
}

fn stop_inner() {
    let Some(mut handle) = MESH.lock().unwrap().take() else {
        return;
    };
    handle.udp_sockets.lock().unwrap().clear();
    handle.shutdown.notify_one();
    if let Some(task) = handle.task.take() {
        let _ = handle
            .runtime
            .block_on(async { tokio::time::timeout(STOP_TIMEOUT, task).await });
    }
    handle.runtime.shutdown_background();
}

/// Owned duplicates for one Android network-binding pass. The caller closes
/// these immediately after setting socket options; the node retains ownership.
pub fn duplicate_udp_sockets() -> Vec<OwnedFd> {
    let guard = MESH.lock().unwrap();
    let Some(handle) = guard.as_ref() else {
        return Vec::new();
    };
    let sockets = handle
        .udp_sockets
        .lock()
        .unwrap()
        .iter()
        .filter_map(|fd| fd.try_clone().ok())
        .collect();
    sockets
}

pub fn is_running() -> bool {
    MESH.lock()
        .unwrap()
        .as_ref()
        .map(|h| h.running.load(Ordering::SeqCst))
        .unwrap_or(false)
}

/// `{running, npub, address, version}` for the Kotlin status surface.
pub fn status_json() -> String {
    let guard = MESH.lock().unwrap();
    match guard.as_ref() {
        Some(h) => serde_json::json!({
            "running": h.running.load(Ordering::SeqCst),
            "npub": h.npub,
            "address": h.address,
            "version": fips::version::short_version(),
        })
        .to_string(),
        None => serde_json::json!({ "running": false, "version": fips::version::short_version() })
            .to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identity_roundtrip() {
        let a = generate_identity().unwrap();
        let b = derive_identity(&a.secret_hex).unwrap();
        assert_eq!(a.npub, b.npub);
        assert_eq!(a.address, b.address);
        // ULA in fd::/8
        assert!(a.address.starts_with("fd"));
    }

    #[test]
    fn peers_json_parses_into_peer_config() {
        let peers = parse_peers(
            r#"[{
                "npub": "npub1abc",
                "alias": "My Archipelago",
                "addresses": [
                    {"transport": "udp", "addr": "192.0.2.10:2121", "priority": 10},
                    {"transport": "tcp", "addr": "192.0.2.10:8443", "priority": 20}
                ]
            }]"#,
        )
        .unwrap();
        assert_eq!(peers.len(), 1);
        assert_eq!(peers[0].addresses.len(), 2);
        assert!(peers[0].is_auto_connect());
    }

    #[test]
    fn config_is_leaf_only_with_tun() {
        let id = generate_identity().unwrap();
        let cfg = build_config(&id.secret_hex, vec![], 0);
        assert!(cfg.node.leaf_only);
        assert!(cfg.tun.enabled);
        assert_eq!(cfg.tun.mtu(), 1280);
        assert!(!cfg.dns.enabled);
        assert!(!cfg.transports.udp.is_empty());
        assert!(!cfg.transports.tcp.is_empty());
    }

    #[test]
    fn public_endpoint_fallback_keeps_configured_identity_and_static_addresses() {
        let id = generate_identity().unwrap();
        let peers = parse_peers(&format!(
            r#"[{{"npub":"{}","addresses":[{{"transport":"udp","addr":"192.0.2.10:2121"}}]}}]"#,
            id.npub
        ))
        .unwrap();
        let before = serde_json::to_value(&peers[0].addresses).unwrap();
        let cfg = build_config(&id.secret_hex, peers, 0);
        assert!(cfg.node.rendezvous.nostr.enabled);
        assert!(!cfg.node.rendezvous.nostr.advertise);
        assert!(!cfg.node.rendezvous.nostr.share_local_candidates);
        assert_eq!(
            cfg.node.rendezvous.nostr.policy,
            NostrRendezvousPolicy::ConfiguredOnly
        );
        assert_eq!(cfg.peers.len(), 1);
        assert_eq!(cfg.peers[0].npub, id.npub);
        assert!(cfg.peers[0].via_nostr);
        assert_eq!(
            serde_json::to_value(&cfg.peers[0].addresses).unwrap(),
            before
        );
    }

    #[test]
    fn listen_port_sets_fixed_udp_bind() {
        let id = generate_identity().unwrap();
        let cfg = build_config(&id.secret_hex, vec![], 2121);
        // Party mode keeps leaf_only — accepting a link is not routing transit.
        assert!(cfg.node.leaf_only);
        let TransportInstances::Single(udp) = &cfg.transports.udp else {
            panic!("expected single UDP transport");
        };
        assert_eq!(udp.bind_addr.as_deref(), Some("0.0.0.0:2121"));
    }
}

#[cfg(test)]
mod usb_ownership_tests {
    use super::*;
    use std::io::Read;
    use std::os::fd::IntoRawFd;
    use std::os::unix::net::UnixStream;

    #[test]
    fn rejected_usb_descriptors_close_in_both_roles() {
        for host in [false, true] {
            let (owned, mut other) = UnixStream::pair().unwrap();
            other
                .set_read_timeout(Some(Duration::from_secs(1)))
                .unwrap();
            assert!(!attach_usb(owned.into_raw_fd(), host, 0));
            assert_eq!(other.read(&mut [0_u8]).unwrap(), 0);
        }
        assert!(!attach_usb(-1, true, 0));
    }

    #[test]
    fn stopped_node_never_exposes_a_usb_generation() {
        assert_eq!(usb_generation(), 0);
    }
}
