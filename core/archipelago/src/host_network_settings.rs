//! Typed network settings contract. No executable/path/argv is accepted here.
//! Production remains unavailable until the supervisor-owned asynchronous NM
//! adapter is installed. Never send a long activation through HostWatch.
use anyhow::{ensure, Result};
use serde::{Deserialize, Serialize};
use std::net::{IpAddr, Ipv4Addr};
use std::time::Duration;
use zeroize::Zeroize;

#[path = "host_network_transport.rs"]
pub(crate) mod transport;

pub(crate) const OPERATION_BUDGET: Duration = Duration::from_secs(45);
const EXCHANGE_BUDGET: Duration = Duration::from_millis(1500);
const MAX_POLLS: usize = 90;

#[derive(Debug)]
pub(crate) struct Rejected;
impl std::fmt::Display for Rejected {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Network request rejected before mutation")
    }
}
impl std::error::Error for Rejected {}

/// Deliberately neither Clone nor Debug: credentials must not enter diagnostics.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct WifiProfile {
    ssid: String,
    password: String,
}
impl Drop for WifiProfile {
    fn drop(&mut self) {
        self.password.zeroize();
    }
}
impl WifiProfile {
    /// Only for the protected NM D-Bus adapter; never log or pass to a process.
    pub(crate) fn credentials(&self) -> (&str, &str) {
        (&self.ssid, &self.password)
    }
    pub(crate) fn new(ssid: &str, password: &str) -> Result<Self> {
        let value = Self {
            ssid: ssid.into(),
            password: password.into(),
        };
        value.validate()?;
        Ok(value)
    }
    fn validate(&self) -> Result<()> {
        ensure!(
            !self.ssid.is_empty() && self.ssid.len() <= 32 && !self.ssid.contains('\0'),
            "Invalid Wi-Fi SSID (1–32 bytes required)"
        );
        ensure!(
            self.password.len() <= 1024 && self.password.bytes().all(|b| b >= 32 && b != 127),
            "Wi-Fi password must be at most 1024 bytes with no control characters"
        );
        Ok(())
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) enum Ipv4Mode {
    Dhcp,
    Static {
        address: Ipv4Addr,
        prefix: u8,
        gateway: Option<Ipv4Addr>,
        dns: DnsPolicy,
    },
}
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) enum DnsPolicy {
    /// Ethernet IP edits do not implicitly replace explicit DNS settings.
    Preserve,
    Automatic,
    Servers(Vec<IpAddr>),
}
impl DnsPolicy {
    pub(crate) fn servers(values: &[String]) -> Result<Self> {
        let value = Self::Servers(
            values
                .iter()
                .map(|s| {
                    s.parse()
                        .map_err(|_| anyhow::anyhow!("Invalid DNS server address"))
                })
                .collect::<Result<_>>()?,
        );
        value.validate()?;
        Ok(value)
    }
    fn validate(&self) -> Result<()> {
        if let Self::Servers(servers) = self {
            ensure!(
                !servers.is_empty() && servers.len() <= 6,
                "DNS requires 1–6 servers"
            );
            for (index, server) in servers.iter().enumerate() {
                ensure!(
                    !server.is_unspecified()
                        && !server.is_multicast()
                        && *server != IpAddr::V4(Ipv4Addr::BROADCAST)
                        && !servers[..index].contains(server),
                    "Invalid or duplicate DNS server"
                );
                // A scoped link-local IPv6 address needs an interface scope absent
                // from this wire; refuse rather than silently route it elsewhere.
                if let IpAddr::V6(ip) = server {
                    ensure!(
                        ip.segments()[0] & 0xffc0 != 0xfe80,
                        "Scoped DNS address requires an interface"
                    );
                }
            }
        }
        Ok(())
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) enum Mutation {
    Wifi(WifiProfile),
    Ethernet {
        interface: String,
        ipv4: Ipv4Mode,
    },
    /// Explicit DNS action on the owner's frozen active physical uplink set.
    Dns {
        policy: DnsPolicy,
    },
}
impl Mutation {
    pub(crate) fn dhcp(interface: &str) -> Result<Self> {
        let value = Self::Ethernet {
            interface: interface.into(),
            ipv4: Ipv4Mode::Dhcp,
        };
        value.validate()?;
        Ok(value)
    }
    pub(crate) fn static_ipv4(
        interface: &str,
        cidr: &str,
        gateway: &str,
        dns: Option<&str>,
    ) -> Result<Self> {
        let (address, prefix) = cidr
            .split_once('/')
            .ok_or_else(|| anyhow::anyhow!("Static IPv4 requires an explicit CIDR prefix"))?;
        let value = Self::Ethernet {
            interface: interface.into(),
            ipv4: Ipv4Mode::Static {
                address: address
                    .parse()
                    .map_err(|_| anyhow::anyhow!("Invalid static IPv4 address"))?,
                prefix: prefix
                    .parse()
                    .map_err(|_| anyhow::anyhow!("Invalid IPv4 prefix"))?,
                gateway: if gateway.is_empty() {
                    None
                } else {
                    Some(
                        gateway
                            .parse()
                            .map_err(|_| anyhow::anyhow!("Invalid IPv4 gateway"))?,
                    )
                },
                dns: match dns {
                    Some(dns) => DnsPolicy::servers(&[dns.into()])?,
                    None => DnsPolicy::Preserve,
                },
            },
        };
        value.validate()?;
        Ok(value)
    }
    /// MUST also run after decoding at the privileged owner; serde is not validation.
    pub(crate) fn validate(&self) -> Result<()> {
        match self {
            Self::Wifi(profile) => profile.validate(),
            Self::Dns { policy } => {
                ensure!(
                    !matches!(policy, DnsPolicy::Preserve),
                    "DNS mutation requires explicit policy"
                );
                policy.validate()
            }
            Self::Ethernet { interface, ipv4 } => {
                ensure!(
                    !interface.is_empty()
                        && interface.len() < 16
                        && interface.as_bytes()[0].is_ascii_alphanumeric()
                        && interface
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b"_-.".contains(&b)),
                    "Invalid interface name"
                );
                ensure!(interface != "lo", "Loopback is not an Ethernet target");
                if let Ipv4Mode::Static {
                    address,
                    prefix,
                    gateway,
                    dns,
                } = ipv4
                {
                    ensure!(
                        *prefix > 0 && *prefix <= 32 && usable_v4(*address),
                        "Invalid static IPv4 address/prefix"
                    );
                    let mask = u32::MAX << (32 - *prefix);
                    if *prefix < 31 {
                        let host = u32::from(*address) & !mask;
                        ensure!(
                            host != 0 && host != !mask,
                            "Static address is network/broadcast address"
                        );
                    }
                    if let Some(gateway) = gateway {
                        ensure!(
                            usable_v4(*gateway)
                                && gateway != address
                                && (u32::from(*gateway) & mask) == (u32::from(*address) & mask),
                            "Gateway must be a distinct on-link IPv4 address"
                        );
                        if *prefix < 31 {
                            let host = u32::from(*gateway) & !mask;
                            ensure!(
                                host != 0 && host != !mask,
                                "Gateway is network/broadcast address"
                            );
                        }
                    }
                    dns.validate()?;
                }
                Ok(())
            }
        }
    }
}
fn usable_v4(ip: Ipv4Addr) -> bool {
    !ip.is_unspecified() && !ip.is_multicast() && !ip.is_loopback() && ip != Ipv4Addr::BROADCAST
}

/// Internal NM adapter plan, NOT a wire type. The adapter overlays only these
/// fields onto the owner's version-checked GetSettings result. Omitted fields
/// (routes, metrics, MTU, IPv6 method, DNS search domains, etc.) are preserved.
#[derive(Debug, PartialEq)]
pub(crate) struct IpPatch {
    pub method: Option<&'static str>,
    pub address: Option<Option<(Ipv4Addr, u8)>>,
    pub gateway: Option<Option<Ipv4Addr>>,
    pub dns: Option<(Vec<Ipv4Addr>, Vec<std::net::Ipv6Addr>, bool)>,
}
impl IpPatch {
    pub(crate) fn for_mutation(mutation: &Mutation) -> Result<Self> {
        mutation.validate()?;
        let mut patch = Self {
            method: None,
            address: None,
            gateway: None,
            dns: None,
        };
        let dns = match mutation {
            Mutation::Ethernet {
                ipv4: Ipv4Mode::Dhcp,
                ..
            } => {
                patch.method = Some("auto");
                patch.address = Some(None);
                patch.gateway = Some(None);
                &DnsPolicy::Preserve
            }
            Mutation::Ethernet {
                ipv4:
                    Ipv4Mode::Static {
                        address,
                        prefix,
                        gateway,
                        dns,
                    },
                ..
            } => {
                patch.method = Some("manual");
                patch.address = Some(Some((*address, *prefix)));
                patch.gateway = Some(*gateway);
                dns
            }
            Mutation::Dns { policy } => policy,
            Mutation::Wifi(_) => {
                anyhow::bail!("Wi-Fi requires a secret-bearing profile transaction")
            }
        };
        patch.dns = match dns {
            DnsPolicy::Preserve => None,
            DnsPolicy::Automatic => Some((vec![], vec![], false)),
            DnsPolicy::Servers(servers) => Some((
                servers
                    .iter()
                    .filter_map(|ip| {
                        if let IpAddr::V4(ip) = ip {
                            Some(*ip)
                        } else {
                            None
                        }
                    })
                    .collect(),
                servers
                    .iter()
                    .filter_map(|ip| {
                        if let IpAddr::V6(ip) = ip {
                            Some(*ip)
                        } else {
                            None
                        }
                    })
                    .collect(),
                true,
            )),
        };
        Ok(patch)
    }
}

/// Owner-generated epoch + operation counter, bound to the admitted peer lifetime.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Ticket {
    pub epoch: [u8; 16],
    pub sequence: u64,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum Phase {
    Accepted,
    Applying,
    Verifying,
    Succeeded,
    Rejected,
    Unknown,
}
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Receipt {
    pub ticket: Ticket,
    pub phase: Phase,
}

/// Dedicated network-settings protocol, not a Host operation. The transport must
/// enforce credentials, packet truncation/ancillary rejection, and exact next
/// exchange sequence before dispatch. No duplicate Submit is ever executed.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Request {
    pub version: u32,
    pub sequence: u64,
    pub operation: RequestOperation,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) enum RequestOperation {
    Submit(Mutation),
    Status(Ticket),
}
impl Request {
    pub(crate) fn decode(
        packet: zeroize::Zeroizing<Vec<u8>>,
        expected_sequence: u64,
    ) -> Result<Self> {
        ensure!(packet.len() <= 4096, "Network request exceeds packet bound");
        // serde diagnostics can echo secret-bearing unknown fields or values.
        let request: Self = serde_json::from_slice(&packet)
            .map_err(|_| anyhow::anyhow!("Invalid network settings packet"))?;
        ensure!(
            request.version == 1 && request.sequence != 0 && request.sequence == expected_sequence,
            "Network protocol version/sequence refused"
        );
        match &request.operation {
            RequestOperation::Submit(mutation) => mutation.validate()?,
            RequestOperation::Status(ticket) => ensure!(
                ticket.sequence != 0 && ticket.epoch != [0; 16],
                "Invalid network ticket"
            ),
        }
        Ok(request)
    }
    pub(crate) fn encode(&self) -> Result<zeroize::Zeroizing<Vec<u8>>> {
        let packet = zeroize::Zeroizing::new(
            serde_json::to_vec(self)
                .map_err(|_| anyhow::anyhow!("Cannot encode network settings packet"))?,
        );
        ensure!(packet.len() <= 4096, "Network request exceeds packet bound");
        Ok(packet)
    }
}

/// Owner-side progress guard. `now` is CLOCK_BOOTTIME supplied by the owner,
/// never a caller timestamp. This is not itself a scheduler or a durable journal.
pub(crate) struct Lifecycle {
    receipt: Receipt,
    end: Duration,
}
impl Lifecycle {
    pub(crate) fn accept(ticket: Ticket, now: Duration) -> Result<Self> {
        ensure!(
            ticket.epoch != [0; 16] && ticket.sequence != 0,
            "Invalid network ticket"
        );
        Ok(Self {
            receipt: Receipt {
                ticket,
                phase: Phase::Accepted,
            },
            end: now
                .checked_add(OPERATION_BUDGET)
                .ok_or_else(|| anyhow::anyhow!("Invalid network clock"))?,
        })
    }
    pub(crate) fn observe(&mut self, now: Duration, authority_alive: bool) -> Receipt {
        if (!authority_alive || now >= self.end)
            && matches!(
                self.receipt.phase,
                Phase::Accepted | Phase::Applying | Phase::Verifying
            )
        {
            self.receipt.phase = Phase::Unknown;
        }
        self.receipt
    }
    pub(crate) fn transition(
        &mut self,
        phase: Phase,
        now: Duration,
        authority_alive: bool,
    ) -> Result<Receipt> {
        self.observe(now, authority_alive);
        // Success requires readback verification, never mere NM method return.
        ensure!(
            phase != Phase::Succeeded || self.receipt.phase == Phase::Verifying,
            "Network success requires verification"
        );
        self.receipt = advance(
            self.receipt,
            Receipt {
                ticket: self.receipt.ticket,
                phase,
            },
        )?;
        Ok(self.receipt)
    }
}

/// Implement ONLY over supervisor-authenticated bounded IPC. No runtime-selected
/// socket, bus address, subprocess or fallback. submit consumes the secret once.
#[async_trait::async_trait]
pub(crate) trait Transport: Sync {
    async fn submit(&self, mutation: Mutation) -> Result<Receipt>;
    async fn status(&self, ticket: Ticket) -> Result<Receipt>;
}

/// A receipt can move forward or repeat, but cannot turn uncertainty into success.
fn advance(previous: Receipt, next: Receipt) -> Result<Receipt> {
    ensure!(
        previous.ticket == next.ticket,
        "Network receipt identity changed; outcome unknown"
    );
    let allowed = match previous.phase {
        Phase::Accepted => true,
        Phase::Applying => next.phase != Phase::Accepted && next.phase != Phase::Rejected,
        Phase::Verifying => matches!(
            next.phase,
            Phase::Verifying | Phase::Succeeded | Phase::Unknown
        ),
        _ => next.phase == previous.phase,
    };
    ensure!(allowed, "Network receipt regressed; outcome unknown");
    Ok(next)
}

/// No retry of submit, no detached task, and no cancellation-as-rollback claim.
/// Owner lifetime/deadline holds even if this future or its HTTP request is dropped.
pub(crate) async fn complete(transport: &impl Transport, mutation: Mutation) -> Result<()> {
    mutation.validate()?;
    let end = tokio::time::Instant::now() + OPERATION_BUDGET;
    let exchange = |end| std::cmp::min(end, tokio::time::Instant::now() + EXCHANGE_BUDGET);
    let mut receipt = tokio::time::timeout_at(exchange(end), transport.submit(mutation))
        .await
        .map_err(|_| anyhow::anyhow!("Network submission outcome unknown; do not retry"))?
        .map_err(|_| {
            anyhow::anyhow!("Network submission unavailable or outcome unknown; do not retry")
        })?;
    ensure!(
        receipt.ticket.epoch != [0; 16] && receipt.ticket.sequence != 0,
        "Invalid network receipt; outcome unknown"
    );
    for _ in 0..MAX_POLLS {
        match receipt.phase {
            Phase::Succeeded => return Ok(()),
            Phase::Rejected => return Err(Rejected.into()),
            Phase::Unknown => anyhow::bail!("Network mutation outcome unknown; do not retry"),
            _ => {}
        }
        tokio::time::sleep_until(std::cmp::min(
            end,
            tokio::time::Instant::now() + Duration::from_millis(500),
        ))
        .await;
        ensure!(
            tokio::time::Instant::now() < end,
            "Network completion deadline expired; outcome unknown; do not retry"
        );
        let next = tokio::time::timeout_at(exchange(end), transport.status(receipt.ticket))
            .await
            .map_err(|_| {
                anyhow::anyhow!("Network status deadline expired; outcome unknown; do not retry")
            })?
            .map_err(|_| {
                anyhow::anyhow!("Network status unavailable; outcome unknown; do not retry")
            })?;
        receipt = advance(receipt, next)?;
    }
    anyhow::bail!("Network completion poll bound reached; outcome unknown; do not retry")
}

/// Execute through the independently supervised, installed FD11 capability.
pub(crate) async fn apply(mutation: Mutation) -> Result<()> {
    transport::apply(mutation).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn network_settings_validation() {
        for interface in ["", "lo", "--help", "../eth0", "eth0\n", "0123456789012345"] {
            assert!(Mutation::dhcp(interface).is_err());
        }
        assert!(Mutation::dhcp("enp1s0.2").is_ok());
        for ip in [
            "192.0.2.2",
            "192.0.2.2/33",
            "192.0.2.2/24/x",
            "::1/64",
            "192.0.2.0/24",
            "192.0.2.255/24",
        ] {
            assert!(Mutation::static_ipv4("eth0", ip, "", None).is_err());
        }
        assert!(Mutation::static_ipv4("eth0", "192.0.2.2/24", "198.51.100.1", None).is_err());
        let value = Mutation::static_ipv4("eth0", "192.0.2.2/24", "192.0.2.1", None).unwrap();
        assert!(matches!(
            value,
            Mutation::Ethernet {
                ipv4: Ipv4Mode::Static {
                    dns: DnsPolicy::Preserve,
                    ..
                },
                ..
            }
        ));
        assert!(DnsPolicy::servers(&["::".into()]).is_err());
        assert!(DnsPolicy::servers(&["fe80::1".into()]).is_err());
        assert!(DnsPolicy::servers(&["1.1.1.1".into(), "1.1.1.1".into()]).is_err());
        assert!(DnsPolicy::servers(&["1.1.1.1".into(), "2606:4700:4700::1111".into()]).is_ok());
    }

    #[test]
    fn network_settings_wifi_wire_is_strict() {
        assert!(WifiProfile::new("", "").is_err());
        assert!(WifiProfile::new(&"é".repeat(17), "").is_err());
        // WPA3/SAE has no WPA2 passphrase-length restriction. The owner checks
        // the selected network's security before any mutation.
        assert!(WifiProfile::new("ssid", "short").is_ok());
        assert!(WifiProfile::new("ssid", &"long password ".repeat(10)).is_ok());
        assert!(WifiProfile::new("ssid", &"a".repeat(1025)).is_err());
        assert!(WifiProfile::new("ssid", "line\nbreak").is_err());
        assert!(WifiProfile::new("ssid", &"a".repeat(64)).is_ok());
        assert!(WifiProfile::new("ssid", "").is_ok());
        assert!(serde_json::from_str::<Mutation>(
            r#"{"Wifi":{"ssid":"a","password":"","argv":[]}}"#
        )
        .is_err());
        assert!(serde_json::from_str::<Mutation>(r#"{"Run":{"path":"/bin/sh"}}"#).is_err());
        let invalid: Mutation =
            serde_json::from_str(r#"{"Wifi":{"ssid":"","password":""}}"#).unwrap();
        assert!(invalid.validate().is_err());
    }

    #[test]
    fn network_settings_packet_sequence_and_secret_errors() {
        let request = Request {
            version: 1,
            sequence: 1,
            operation: RequestOperation::Submit(Mutation::Wifi(
                WifiProfile::new("ssid", "12345678").unwrap(),
            )),
        };
        assert!(Request::decode(request.encode().unwrap(), 1).is_ok());
        assert!(Request::decode(request.encode().unwrap(), 2).is_err());
        let malformed = zeroize::Zeroizing::new(
            br#"{"version":1,"sequence":1,"operation":{"secret-value":{}}}"#.to_vec(),
        );
        let error = Request::decode(malformed, 1).err().unwrap().to_string();
        assert!(!error.contains("secret-value"));
        assert!(Request::decode(zeroize::Zeroizing::new(vec![b' '; 4097]), 1).is_err());
    }

    fn receipt(phase: Phase) -> Receipt {
        Receipt {
            ticket: Ticket {
                epoch: [1; 16],
                sequence: 1,
            },
            phase,
        }
    }
    #[test]
    fn network_settings_receipt_fences() {
        assert!(advance(receipt(Phase::Verifying), receipt(Phase::Applying)).is_err());
        assert!(advance(receipt(Phase::Applying), receipt(Phase::Rejected)).is_err());
        assert!(advance(receipt(Phase::Unknown), receipt(Phase::Succeeded)).is_err());
        let mut other = receipt(Phase::Succeeded);
        other.ticket.sequence = 2;
        assert!(advance(receipt(Phase::Accepted), other).is_err());
    }

    #[test]
    fn network_settings_owner_deadline_and_preservation_plan() {
        let mut lifecycle =
            Lifecycle::accept(receipt(Phase::Accepted).ticket, Duration::ZERO).unwrap();
        assert!(lifecycle
            .transition(Phase::Succeeded, Duration::ZERO, true)
            .is_err());
        lifecycle
            .transition(Phase::Applying, Duration::ZERO, true)
            .unwrap();
        lifecycle
            .transition(Phase::Verifying, Duration::from_secs(1), true)
            .unwrap();
        assert!(lifecycle
            .transition(Phase::Succeeded, OPERATION_BUDGET, true)
            .is_err());
        assert_eq!(
            lifecycle.observe(Duration::ZERO, true).phase,
            Phase::Unknown
        );
        let mut revoked =
            Lifecycle::accept(receipt(Phase::Accepted).ticket, Duration::ZERO).unwrap();
        assert_eq!(revoked.observe(Duration::ZERO, false).phase, Phase::Unknown);
        let dhcp = IpPatch::for_mutation(&Mutation::dhcp("eth0").unwrap()).unwrap();
        assert_eq!(dhcp.method, Some("auto"));
        assert_eq!(dhcp.address, Some(None));
        assert_eq!(dhcp.gateway, Some(None));
        assert_eq!(dhcp.dns, None);
        let dns = IpPatch::for_mutation(&Mutation::Dns {
            policy: DnsPolicy::servers(&["1.1.1.1".into(), "::1".into()]).unwrap(),
        })
        .unwrap();
        assert_eq!(dns.method, None);
        assert_eq!(dns.address, None);
        assert_eq!(dns.gateway, None);
        assert_eq!(
            dns.dns.unwrap(),
            (
                vec![Ipv4Addr::new(1, 1, 1, 1)],
                vec![std::net::Ipv6Addr::LOCALHOST],
                true
            )
        );
    }

    #[tokio::test(start_paused = true)]
    async fn network_settings_completion_deadline() {
        let fake = Fake {
            submits: AtomicUsize::new(0),
            polls: AtomicUsize::new(0),
            phase: Phase::Applying,
            fail_submit: false,
        };
        let start = tokio::time::Instant::now();
        assert!(complete(&fake, Mutation::dhcp("eth0").unwrap())
            .await
            .unwrap_err()
            .to_string()
            .contains("deadline"));
        assert!(start.elapsed() <= OPERATION_BUDGET);
        assert_eq!(fake.submits.load(Ordering::SeqCst), 1);
        assert!(fake.polls.load(Ordering::SeqCst) < MAX_POLLS);
    }

    struct Fake {
        submits: AtomicUsize,
        polls: AtomicUsize,
        phase: Phase,
        fail_submit: bool,
    }
    #[async_trait::async_trait]
    impl Transport for Fake {
        async fn submit(&self, _: Mutation) -> Result<Receipt> {
            self.submits.fetch_add(1, Ordering::SeqCst);
            if self.fail_submit {
                anyhow::bail!("secret diagnostic must not escape");
            }
            Ok(receipt(Phase::Accepted))
        }
        async fn status(&self, _: Ticket) -> Result<Receipt> {
            self.polls.fetch_add(1, Ordering::SeqCst);
            Ok(receipt(self.phase))
        }
    }
    #[tokio::test]
    async fn network_settings_completion_and_no_resubmit() {
        for phase in [Phase::Succeeded, Phase::Unknown, Phase::Rejected] {
            let fake = Fake {
                submits: AtomicUsize::new(0),
                polls: AtomicUsize::new(0),
                phase,
                fail_submit: false,
            };
            assert_eq!(
                complete(&fake, Mutation::dhcp("eth0").unwrap())
                    .await
                    .is_ok(),
                phase == Phase::Succeeded
            );
            assert_eq!(fake.submits.load(Ordering::SeqCst), 1);
            assert_eq!(fake.polls.load(Ordering::SeqCst), 1);
        }
        let fake = Fake {
            submits: AtomicUsize::new(0),
            polls: AtomicUsize::new(0),
            phase: Phase::Succeeded,
            fail_submit: true,
        };
        let error = complete(&fake, Mutation::dhcp("eth0").unwrap())
            .await
            .unwrap_err()
            .to_string();
        assert!(!error.contains("secret diagnostic"));
        assert_eq!(fake.submits.load(Ordering::SeqCst), 1);
        assert_eq!(fake.polls.load(Ordering::SeqCst), 0);
    }
    #[tokio::test]
    async fn network_settings_unintegrated_refuses() {
        let message = apply(Mutation::dhcp("eth0").unwrap())
            .await
            .unwrap_err()
            .to_string();
        assert!(message.contains("Use the local operating system network settings"));
        assert!(message.ends_with("No change was submitted."));
    }

    struct Hung;
    #[async_trait::async_trait]
    impl Transport for Hung {
        async fn submit(&self, _: Mutation) -> Result<Receipt> {
            std::future::pending().await
        }
        async fn status(&self, _: Ticket) -> Result<Receipt> {
            panic!("must not poll without ticket")
        }
    }
    #[tokio::test(start_paused = true)]
    async fn network_settings_submission_deadline() {
        let start = tokio::time::Instant::now();
        let error = complete(
            &Hung,
            Mutation::Wifi(WifiProfile::new("ssid", "12345678").unwrap()),
        )
        .await
        .unwrap_err();
        assert!(error.to_string().contains("outcome unknown"));
        assert_eq!(start.elapsed(), EXCHANGE_BUDGET);
    }
}
