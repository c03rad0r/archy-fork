//! Render and lifecycle Quadlet `.container` units for companion UI
//! containers (archy-bitcoin-ui, archy-lnd-ui, archy-electrs-ui).
//!
//! Why Quadlet: companions used to run as fire-and-forget `tokio::spawn`
//! blocks from `install.rs`. If archipelago crashed mid-spawn or the
//! kernel reaped a parent cgroup, companions vanished from `podman ps`
//! entirely and only a manual `podman run` brought them back. Putting the
//! unit on disk and letting systemd own start/restart removes that whole
//! class of failure: the daemon is now systemd, archipelago is just the
//! provisioner.
//!
//! Design constraints kept this module small on purpose:
//!
//! - **Single responsibility**: render → write → enable → disable. We do
//!   NOT pull images here — the caller is expected to have the image
//!   present locally (companions either build from `/opt/archipelago/docker/`
//!   or are pre-pulled by `install_companion_image`). The quadlet unit
//!   declares `Pull=never` so a missing image surfaces immediately
//!   instead of silently retrying behind systemd's restart loop.
//! - **Atomic writes**: `tempfile + rename` so a partially-written unit
//!   is never visible to systemd. A daemon-reload during a rolling
//!   update can't see half a file.
//! - **Idempotent**: `write_if_changed` compares bytes before touching
//!   the file. No daemon-reload, no service-restart cascade if the
//!   rendered bytes match what's on disk.
//! - **systemctl --user only**: archipelago runs as uid=1000 with
//!   linger enabled. We never touch the system bus from here.
//!
//! See `docs/rust-orchestrator-migration.md` and the failure-mode log in
//! `feedback_container_lifecycle_failure_modes.md` for the incident
//! that motivated the move.

use anyhow::{anyhow, Context, Result};
use archipelago_container::AppManifest;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::fs;
use tokio::process::Command;

const QUADLET_START_TIMEOUT: Duration = Duration::from_secs(90);
const QUADLET_STOP_TIMEOUT: Duration = Duration::from_secs(45);

/// Default rootless quadlet directory. Resolved per-user at runtime via
/// `unit_dir()`. Tests pass an explicit dir.
pub const DEFAULT_REL_UNIT_DIR: &str = ".config/containers/systemd";

#[derive(Debug, Clone)]
pub struct BindMount {
    pub host: PathBuf,
    pub container: PathBuf,
    pub read_only: bool,
}

#[derive(Debug, Clone, Default)]
#[allow(dead_code)] // Bridge is reserved for Phase 5 per-app network isolation.
pub enum NetworkMode {
    #[default]
    Default,
    /// Host networking is only for companion/proxy containers that need to
    /// reach node-local daemons directly. It cannot be combined with
    /// PublishPort because Podman discards port mappings in host mode.
    Host,
    /// A user-defined podman network — quadlet creates the container
    /// attached to it. The network must already exist (orchestrator's
    /// `ensure_container_network` handles that on every reconcile tick).
    Bridge(String),
    /// Rootless slirp4netns networking. Podman rejects network aliases with
    /// this mode, so render only Network=slirp4netns.
    Slirp4netns,
    /// Permit explicit host aliases as well as LAN upstreams for NPM.
    Slirp4netnsHostLoopback,
    /// Preserve existing NPM upstreams using pasta's former host gateway.
    Slirp4netnsLegacyGateway,
    /// Rootless pasta networking. This is more reliable than slirp4netns for
    /// host port forwarding on long-running web apps.
    Pasta,
}

/// systemd Restart= policy for the generated `.service` unit.
///
/// Everything archipelago generates uses Always. Backends used to use
/// OnFailure, justified as "clean exits — e.g. operator-issued `systemctl
/// stop` — stay stopped". That justification was wrong on systemd's own
/// semantics: `Restart=` is never consulted for a unit stopped via
/// `systemctl stop` (systemd.service(5): "the service is not restarted if it
/// is stopped with systemctl stop or an equivalent operation"), and that is
/// exactly how archipelago stops these apps
/// (`prod_orchestrator` → `stop_service_with_timeout`). So OnFailure bought
/// none of the behaviour it claimed to.
///
/// What it cost was apps vanishing. Quadlet renders `podman run … --rm`, so
/// the container is deleted the moment it stops; OnFailure then declines to
/// restart after a CLEAN exit, and bitcoind exits 0 on SIGTERM. Any clean
/// stop therefore deleted the container AND left it deleted, so the app
/// disappeared from podman and from My Apps until a later archipelago
/// reconcile tick recreated it — logged as "previously-running app has no
/// container after boot — recreating" for bitcoin-knots and electrumx
/// repeatedly on 2026-08-07, and reported by the operator as "Bitcoin Knots
/// disappeared again". A crash always self-healed; only a clean exit
/// stranded it, which is why this hid for so long.
///
/// Always also restores the premise of the Quadlet migration: systemd owns
/// supervision, so an app comes back without needing archipelago alive to
/// notice. Safe against restart-looping because no manifest declares a
/// one-shot container and there is no manifest-level restart field.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RestartPolicy {
    Always,
    /// Retained as a deliberate opt-in for a unit that genuinely must stay
    /// down after a clean exit. Nothing selects it today — do not wire it to
    /// backends again without re-reading the note above.
    OnFailure,
}

impl Default for RestartPolicy {
    fn default() -> Self {
        Self::Always
    }
}

impl RestartPolicy {
    fn as_systemd(self) -> &'static str {
        match self {
            Self::Always => "always",
            Self::OnFailure => "on-failure",
        }
    }
}

/// Container healthcheck wired through to Podman.
/// Systemd should consider the unit started once the container process is
/// running; health probes are app status, not boot ordering. Blocking
/// `systemctl start` on health made boot reconciliation hang when an image
/// lacked the probe helper binary, even though the service itself was live.
///
/// Ranges roughly mirror the manifest's HealthCheck struct: `cmd` is the
/// shell form (`/usr/bin/curl -fsS http://localhost:8332/health` etc.),
/// `interval`/`timeout` use systemd time format ("30s", "5m"), `retries`
/// is the consecutive-failures threshold before "unhealthy" trips.
#[derive(Debug, Clone)]
pub struct HealthSpec {
    pub cmd: String,
    pub interval: String,
    pub timeout: String,
    pub retries: u32,
}

/// One Quadlet `.container` unit. Field set is deliberately small —
/// add a new field only when a real manifest needs it.
#[derive(Debug, Clone, Default)]
pub struct QuadletUnit {
    pub name: String,
    pub description: String,
    pub image: String,
    pub network: NetworkMode,
    pub user: Option<String>,
    pub memory_mb: Option<u32>,
    pub cap_drop_all: bool,
    pub cap_add: Vec<String>,
    pub bind_mounts: Vec<BindMount>,
    pub extra_podman_args: Vec<String>,
    pub depends_on: Vec<String>,
    /// Phase 3.4: when present the rendered unit emits HealthCmd=,
    /// HealthInterval=, HealthTimeout=, and HealthRetries= for Podman's
    /// health state without blocking systemd's start job.
    pub health: Option<HealthSpec>,
    // Backend-manifest extensions (Phase 3.1). Companion units leave
    // these defaulted; the renderer skips empty/false directives so a
    // companion's rendered bytes are unchanged from before this PR.
    /// (host_port, container_port, protocol, bind). `bind` empty = 0.0.0.0.
    pub ports: Vec<(u16, u16, String, String)>,
    pub environment: Vec<String>,
    /// Secret-backed env: (env_key, podman secret name). Rendered as
    /// `Secret=<name>,type=env,target=<key>` so the VALUE never lands in
    /// this unit file on disk — only a reference to the podman secret
    /// store. The orchestrator registers the secrets before writing units.
    pub secret_env: Vec<(String, String)>,
    /// Container labels (`Label=k=v`). Carries the secret-env content hash
    /// for rotation-drift detection.
    pub labels: Vec<(String, String)>,
    pub devices: Vec<String>,
    pub add_hosts: Vec<(String, String)>,
    pub network_aliases: Vec<String>,
    pub entrypoint: Option<Vec<String>>,
    pub command: Vec<String>,
    pub read_only_root: bool,
    pub no_new_privileges: bool,
    pub apparmor_profile: Option<String>,
    pub seccomp_profile: Option<String>,
    pub cpu_quota: Option<u32>,
    pub restart_policy: RestartPolicy,
    pub stop_grace_secs: Option<u64>,
}

impl QuadletUnit {
    /// Passive reconciliation must not turn newly supported resource syntax into
    /// an implicit application update. Adopt omissions in an installed recipe;
    /// explicit install/update rendering deliberately does not call this method.
    pub fn adopt_legacy_resource_omissions(&mut self, installed: &str) {
        let args = directive_values(installed, "PodmanArgs=");
        if !args
            .iter()
            .any(|arg| arg.trim_start_matches('"').starts_with("--memory="))
        {
            self.memory_mb = None;
        }
        if !args
            .iter()
            .any(|arg| arg.trim_start_matches('"').starts_with("--tmpfs="))
        {
            self.extra_podman_args
                .retain(|arg| !arg.trim_start_matches('"').starts_with("--tmpfs="));
        }
    }

    /// File name on disk: `<name>.container`. Quadlet translates this
    /// into a `<name>.service` unit at daemon-reload time.
    pub fn unit_filename(&self) -> String {
        format!("{}.container", self.name)
    }

    /// systemd service name created by Quadlet for this unit.
    pub fn service_name(&self) -> String {
        format!("{}.service", self.name)
    }

    /// Render the canonical Quadlet unit text. Pure function — no I/O.
    pub fn render(&self) -> String {
        let mut s = String::with_capacity(512);
        let _ = writeln!(s, "# Generated by archipelago. DO NOT EDIT.");
        let _ = writeln!(s, "# Edits are overwritten on the next reconcile.");
        let _ = writeln!(s);
        let _ = writeln!(s, "[Unit]");
        let _ = writeln!(s, "Description={}", self.description);
        let _ = writeln!(s, "After=network-online.target");
        let _ = writeln!(s, "Wants=network-online.target");
        for dep in &self.depends_on {
            let _ = writeln!(s, "Requires={dep}");
            let _ = writeln!(s, "After={dep}");
        }
        let _ = writeln!(s);
        let _ = writeln!(s, "[Container]");
        let _ = writeln!(s, "ContainerName={}", self.name);
        let _ = writeln!(s, "Image={}", self.image);
        let grace = self
            .stop_grace_secs
            .unwrap_or_else(|| archipelago_container::runtime::stop_grace_secs_for(&self.name));
        let _ = writeln!(s, "StopTimeout={grace}");
        // Pull=never: companions are pre-pulled or built. A missing image
        // must surface as a unit start failure, not a silent retry storm.
        let _ = writeln!(s, "Pull=never");
        match &self.network {
            NetworkMode::Default => {}
            NetworkMode::Host => {
                let _ = writeln!(s, "Network=host");
            }
            NetworkMode::Slirp4netnsHostLoopback => {
                let _ = writeln!(s, "Network=slirp4netns:allow_host_loopback=true");
            }
            NetworkMode::Slirp4netnsLegacyGateway => {
                let _ = writeln!(
                    s,
                    "Network=slirp4netns:allow_host_loopback=true,cidr=169.254.1.0/24"
                );
            }
            NetworkMode::Slirp4netns => {
                let _ = writeln!(s, "Network=slirp4netns");
            }
            NetworkMode::Pasta => {
                let _ = writeln!(s, "Network=pasta");
            }
            NetworkMode::Bridge(net) => {
                let _ = writeln!(s, "Network={net}");
                for alias in &self.network_aliases {
                    let _ = writeln!(s, "NetworkAlias={alias}");
                    let _ = writeln!(s, "PodmanArgs=--network-alias={alias}");
                }
            }
        }
        if let Some(user) = &self.user {
            let _ = writeln!(s, "User={user}");
        }
        if self.cap_drop_all {
            let _ = writeln!(s, "DropCapability=ALL");
        }
        for cap in &self.cap_add {
            let _ = writeln!(s, "AddCapability={cap}");
        }
        if let Some(mb) = self.memory_mb {
            let _ = writeln!(s, "PodmanArgs=--memory={mb}m");
        }
        for bm in &self.bind_mounts {
            let mode = if bm.read_only { ":ro,Z" } else { ":Z" };
            let _ = writeln!(
                s,
                "Volume={}:{}{}",
                bm.host.display(),
                bm.container.display(),
                mode
            );
        }
        // Host networking exposes the container's ports on the host directly.
        // Podman rejects PublishPort combined with Network=host ("published
        // ports cannot be used with host network") and the unit crash-loops
        // (exit 125). Skip publishing in host mode — matches the NetworkMode
        // doc note that Podman discards port mappings under host networking.
        if !matches!(self.network, NetworkMode::Host) {
            for (host, container, proto, bind) in &self.ports {
                let p = if proto.is_empty() {
                    "tcp"
                } else {
                    proto.as_str()
                };
                // Unbound publishes are pinned to 0.0.0.0: rootlessport's
                // wildcard bind claims [::] too but BLACK-HOLES inbound v6
                // (accepts, forwards nothing — "empty response" from the
                // mesh, confirmed 2026-07-26). Pinning v4 frees the port's
                // v6 side for the daemon's mesh relay (app_port_v6_relay_loop),
                // which forwards to the v4 loopback listener that works.
                // NOTE: this changes the rendered directive for unbound
                // ports on purpose — the one-time drift/recreate at upgrade
                // is the deploy vehicle for the fix.
                if bind.is_empty() {
                    let _ = writeln!(s, "PublishPort=0.0.0.0:{host}:{container}/{p}");
                } else {
                    let _ = writeln!(s, "PublishPort={bind}:{host}:{container}/{p}");
                }
            }
        }
        for env in &self.environment {
            // env entries already arrive shaped as "KEY=VALUE"; quadlet
            // accepts that form on a single Environment= line per pair.
            let _ = writeln!(s, "Environment={}", quote_environment(env));
        }
        for (key, secret_name) in &self.secret_env {
            let _ = writeln!(s, "Secret={secret_name},type=env,target={key}");
        }
        for (k, v) in &self.labels {
            let _ = writeln!(s, "Label={k}={v}");
        }
        for dev in &self.devices {
            let _ = writeln!(s, "AddDevice={dev}");
        }
        for (name, ip) in &self.add_hosts {
            let _ = writeln!(s, "AddHost={name}:{ip}");
        }
        if self.read_only_root {
            let _ = writeln!(s, "ReadOnly=true");
        }
        if self.no_new_privileges {
            let _ = writeln!(s, "NoNewPrivileges=true");
        }
        if let Some(profile) = &self.apparmor_profile {
            let _ = writeln!(
                s,
                "PodmanArgs={}",
                shell_join(&[format!("--security-opt=apparmor={profile}")])
            );
        }
        let policy = archipelago_container::SecurityPolicy {
            seccomp_profile: self.seccomp_profile.clone(),
            ..Default::default()
        };
        let _ = writeln!(
            s,
            "SeccompProfile={}",
            archipelago_container::security_options::seccomp_profile_path(&policy)
        );
        if let Some(cpus) = self.cpu_quota {
            let _ = writeln!(s, "PodmanArgs=--cpus={cpus}");
        }
        if let Some(h) = &self.health {
            let _ = writeln!(s, "HealthCmd={}", h.cmd.replace('%', "%%"));
            let _ = writeln!(s, "HealthInterval={}", h.interval);
            let _ = writeln!(s, "HealthTimeout={}", h.timeout);
            let _ = writeln!(s, "HealthRetries={}", h.retries);
        }
        if let Some((first, rest)) = self.entrypoint.as_deref().and_then(<[String]>::split_first) {
            // Quadlet's Exec= sets only the command (the args passed to the
            // image's ENTRYPOINT) — it does NOT replace the entrypoint. So a
            // manifest entrypoint like `sh -lc` must be emitted as a real
            // Entrypoint= override; otherwise it gets appended to whatever
            // ENTRYPOINT the image baked in (e.g. the versioned bitcoind
            // images use `ENTRYPOINT ["bitcoind"]`, which turned the wrapper
            // into `bitcoind sh -lc ...` and crash-looped). Emitting
            // Entrypoint= makes the unit independent of the image's entrypoint.
            let _ = writeln!(s, "Entrypoint={}", first.replace('%', "%%"));
            let mut parts: Vec<String> = rest.to_vec();
            parts.extend(self.command.iter().cloned());
            if !parts.is_empty() {
                let _ = writeln!(s, "Exec={}", shell_join(&parts));
            }
        } else if !self.command.is_empty() {
            let _ = writeln!(s, "Exec={}", shell_join(&self.command));
        }
        for arg in &self.extra_podman_args {
            let _ = writeln!(s, "PodmanArgs={arg}");
        }
        let _ = writeln!(s);
        let _ = writeln!(s, "[Service]");
        if self.name == "filebrowser" {
            // Runs while the managed server is stopped, before it can expose
            // a default account. The helper verifies real login and root access.
            let mut argv = vec![
                "/usr/bin/python3".to_string(),
                "/opt/archipelago/scripts/filebrowser-credentials.py".to_string(),
                "--image".to_string(),
                self.image.clone(),
            ];
            for (target, flag) in [("/data", "--data-dir"), ("/srv", "--srv-root")] {
                if let Some(mount) = self
                    .bind_mounts
                    .iter()
                    .find(|m| m.container == Path::new(target))
                {
                    argv.extend([flag.to_string(), mount.host.display().to_string()]);
                }
            }
            let _ = writeln!(s, "ExecStartPre={}", shell_join(&argv));
        }
        // Dependency-gated apps may legitimately keep their container entrypoint
        // in a wait loop before the actual daemon binds ports. Fedimint waits
        // for Bitcoin IBD to finish before execing fedimintd; systemd's default
        // start timeout otherwise kills the generated podman run job and leaves
        // the unit stuck in deactivating. Health/status remains app-level state,
        // not a systemd start gate.
        let _ = writeln!(s, "TimeoutStartSec=0");
        let _ = writeln!(s, "TimeoutStopSec={}", grace.saturating_add(15));
        // Stop explicitly before Quadlet's generated `podman rm -f`. The
        // existing container may still carry Podman's old 10-second default;
        // StopTimeout alone only protects containers created after migration.
        let _ = writeln!(s, "ExecStop=");
        let _ = writeln!(
            s,
            "ExecStop=/usr/bin/podman stop --ignore --time={grace} --cidfile=%t/%N.cid"
        );
        // Restart policy + 10s backoff. RestartSec keeps a crash-loop
        // from saturating the journal. Companions: Always. Backends:
        // OnFailure (clean stops stay stopped).
        let _ = writeln!(s, "Restart={}", self.restart_policy.as_systemd());
        let _ = writeln!(s, "RestartSec=10");
        let _ = writeln!(s);
        let _ = writeln!(s, "[Install]");
        let _ = writeln!(s, "WantedBy=default.target");
        s
    }
}

/// Render a manifest's argv-style list as a single Exec= line. We do
/// the minimum quoting needed so quadlet's parser sees one element per
/// item: anything containing whitespace, quotes, or shell metacharacters
/// gets wrapped in double quotes with embedded `"` and `\` escaped.
///
/// `%` is escaped to `%%`: quadlet copies Exec= content into the generated
/// service's ExecStart, where systemd expands `%` specifiers at load time —
/// a bare `%s` in a manifest script silently became `/bin/bash` (the user's
/// shell) and corrupted bitcoind's generated rpc.conf.
fn shell_join(parts: &[String]) -> String {
    parts
        .iter()
        .map(|p| {
            let p = p.replace(['\r', '\n'], " ").replace('%', "%%");
            if p.is_empty()
                || p.chars()
                    .any(|c| c.is_whitespace() || "'\"\\$`".contains(c))
            {
                let escaped = p
                    .replace('\\', "\\\\")
                    .replace('"', "\\\"")
                    .replace('$', "$$");
                format!("\"{escaped}\"")
            } else {
                p
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn quote_environment(env: &str) -> String {
    // `%` → `%%` for the same systemd-specifier reason as shell_join.
    let env = env.replace(['\r', '\n'], " ").replace('%', "%%");
    if env.is_empty()
        || env
            .chars()
            .any(|c| c.is_whitespace() || "'\"\\$`".contains(c))
    {
        let escaped = env
            .replace('\\', "\\\\")
            .replace('"', "\\\"")
            .replace('$', "$$");
        format!("\"{escaped}\"")
    } else {
        env
    }
}

impl QuadletUnit {
    /// Build a backend-flavour QuadletUnit from a parsed AppManifest.
    /// Wired through `prod_orchestrator::install_via_quadlet`, gated by
    /// `Config::use_quadlet_backends`.
    ///
    /// `name` is the on-disk container name (typically the manifest's
    /// `app.id`, but the orchestrator may rename — see
    /// `compute_container_name`). The returned unit is NOT yet written;
    /// the caller is expected to merge in any environment overrides
    /// (resolve_dynamic_env, secret_env) before calling write_if_changed.
    pub fn from_manifest(manifest: &AppManifest, name: &str) -> Self {
        let app = &manifest.app;

        let network = match app.security.network_policy.as_str() {
            "host" => NetworkMode::Host,
            // Bridge name comes from the manifest's container.network if
            // set; otherwise the orchestrator manages a default network
            // separately and we fall back to host. Quadlet won't refuse
            // either form.
            other if !other.is_empty() && other != "isolated" => NetworkMode::Bridge(other.into()),
            _ => match app.container.network.as_deref() {
                Some("slirp4netns") => NetworkMode::Slirp4netns,
                Some("slirp4netns:allow_host_loopback=true") => {
                    NetworkMode::Slirp4netnsHostLoopback
                }
                Some("slirp4netns:allow_host_loopback=true,cidr=169.254.1.0/24") => {
                    NetworkMode::Slirp4netnsLegacyGateway
                }
                Some("pasta") => NetworkMode::Pasta,
                Some(n) if !n.is_empty() && n != "host" => NetworkMode::Bridge(n.into()),
                _ => NetworkMode::Default,
            },
        };

        let bind_mounts = app
            .volumes
            .iter()
            .filter(|v| v.volume_type != "tmpfs" && !v.source.is_empty())
            .map(|v| BindMount {
                host: PathBuf::from(&v.source),
                container: PathBuf::from(&v.target),
                read_only: v.options.iter().any(|o| o == "ro"),
            })
            .collect::<Vec<_>>();

        let memory_mb = app.resources.memory_limit.as_ref().and_then(|s| {
            // Manifests use forms like "1g", "512m", "1024". Convert to
            // MiB. Anything we can't parse gets dropped (renderer skips
            // None) — better to lose the limit than to mis-cap.
            parse_memory_mib(s)
        });

        Self {
            name: name.to_string(),
            description: format!("Archipelago app: {}", app.id),
            image: app.container.image_ref().unwrap_or_default(),
            network,
            user: app.security.user.map(|uid| uid.to_string()),
            memory_mb,
            cap_drop_all: true,
            cap_add: app.security.capabilities.clone(),
            bind_mounts,
            // Keep explicit scratch mounts separate from bind volumes. Pass each
            // as ONE argv element (including any spaces/specifiers in targets).
            // Normalize comma-separated options just like the libpod renderer;
            // an absent/empty option list keeps Podman's defaults.
            extra_podman_args: app
                .volumes
                .iter()
                .filter(|v| v.volume_type == "tmpfs")
                .map(|v| {
                    let options = v
                        .tmpfs_options
                        .as_deref()
                        .unwrap_or("")
                        .split(',')
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .collect::<Vec<_>>()
                        .join(",");
                    let mount = if options.is_empty() {
                        v.target.clone()
                    } else {
                        format!("{}:{options}", v.target)
                    };
                    shell_join(&[format!("--tmpfs={mount}")])
                })
                .collect(),
            depends_on: vec![],
            health: app.health_check.as_ref().and_then(translate_health_check),
            ports: app
                .ports
                .iter()
                .filter(|p| {
                    let ok = archipelago_container::manifest::host_can_bind_publish_ip(&p.bind);
                    if !ok {
                        tracing::warn!(
                            app = %app.id,
                            bind = %p.bind,
                            host_port = p.host,
                            "dropping publish: bind address not assignable on this host \
                             (rootlessport would crash-loop the unit)"
                        );
                    }
                    ok
                })
                .map(|p| (p.host, p.container, p.protocol.clone(), p.bind.clone()))
                .collect(),
            environment: app.environment.clone(),
            secret_env: app
                .container
                .secret_env_refs
                .iter()
                .map(|r| (r.env_key.clone(), r.secret_name.clone()))
                .collect(),
            labels: app
                .container
                .secret_env_hash
                .iter()
                .map(|h| {
                    (
                        archipelago_container::manifest::SECRET_ENV_HASH_LABEL.to_string(),
                        h.clone(),
                    )
                })
                .collect(),
            devices: app.devices.clone(),
            add_hosts: vec![("host.archipelago".into(), "10.89.0.1".into())],
            // Container always answers to its own name; manifest extras add the
            // short hostnames peers bake in (e.g. indeedhub api/minio/relay).
            // Only emitted for Bridge networks (slirp/pasta reject aliases).
            network_aliases: {
                let mut a = vec![name.to_string()];
                for extra in &app.container.network_aliases {
                    if !a.iter().any(|x| x == extra) {
                        a.push(extra.clone());
                    }
                }
                a
            },
            entrypoint: app.container.entrypoint.clone(),
            command: app.container.custom_args.clone(),
            read_only_root: app.security.readonly_root,
            no_new_privileges: app.security.no_new_privileges,
            apparmor_profile: app.security.apparmor_profile.clone(),
            seccomp_profile: app.security.seccomp_profile.clone(),
            cpu_quota: app.resources.cpu_limit,
            // Always, not OnFailure: with quadlet's `--rm`, OnFailure left a
            // cleanly-exited app deleted and unrestarted. See RestartPolicy.
            restart_policy: RestartPolicy::Always,
            stop_grace_secs: Some(super::prod_orchestrator::resolve_stop_grace_secs(
                manifest, name,
            )),
        }
    }
}

/// Translate the manifest's HealthCheck shape into a HealthSpec the
/// renderer understands. Returns None when the manifest's health spec
/// is malformed or unsupported rather than emitting a broken HealthCmd.
///
/// Supported shapes:
///   - type: tcp,  endpoint: "host:port"        → skipped for Quadlet units
///   - type: http, endpoint: "host:port" or "http(s)://host:port", path → wget/curl
///   - type: cmd,  endpoint: "<shell command>"  → `<shell command>` verbatim
///
/// For type=http we accept the endpoint with or without scheme; manifests
/// in the wild use both forms (`localhost:8175` and
/// `http://localhost:8175/`). Earlier we blindly prepended `http://` even
/// when one was already there, producing `http://http://...` HealthCmds
/// that pasted on .228 2026-05-02 and failed every probe.
fn translate_health_check(hc: &archipelago_container::HealthCheck) -> Option<HealthSpec> {
    let cmd = hc
        .container_command
        .clone()
        .or_else(|| default_health_command(hc))?;
    Some(HealthSpec {
        cmd,
        interval: hc.interval.clone(),
        timeout: hc.timeout.clone(),
        retries: hc.retries,
    })
}

fn default_health_command(hc: &archipelago_container::HealthCheck) -> Option<String> {
    Some(match hc.check_type.as_str() {
        // A generic TCP probe inside arbitrary app images is not reliable:
        // some images lack nc, some lack bash /dev/tcp, and failures leave
        // Podman/systemd health in a false-negative state. Keep TCP readiness
        // checks in the host-side lifecycle/status layer instead.
        "tcp" => return None,
        "http" => {
            let endpoint = hc.endpoint.as_deref()?.trim();
            // Accept either bare host:port or a full URL. If endpoint
            // already includes a scheme we use it as-is; otherwise we
            // prepend http://. This keeps existing http://foo manifests
            // working and stops the http://http:// double-prefix bug.
            let url = if endpoint.starts_with("http://") || endpoint.starts_with("https://") {
                endpoint.to_string()
            } else {
                format!("http://{endpoint}")
            };
            // If the endpoint already carried a path component, honour it
            // and ignore hc.path (manifests that bake the path into the
            // endpoint don't expect to merge a separate path field).
            // Otherwise append hc.path (default "/").
            let already_has_path = url
                .splitn(4, '/')
                .nth(3)
                .map(|p| !p.is_empty())
                .unwrap_or(false);
            let final_url = if already_has_path {
                url
            } else {
                let path = hc.path.as_deref().unwrap_or("/");
                format!("{url}{path}")
            };
            let helper_timeout = health_timeout_seconds(&hc.timeout);
            let (tcp_host, tcp_port) = health_url_host_port(&final_url);
            // Images vary wildly: SearXNG ships wget but no curl, while some
            // images (btcpay's dotnet base) ship neither but do have bash —
            // fall through to a bash /dev/tcp connect probe there so the
            // container can't report healthy while its port is dead
            // (btcpay-server, 2026-07-10). Podman's own health timeout bounds
            // the connect attempt. Only images with none of the three skip
            // Podman health entirely; host-side lifecycle probes still verify
            // reachability for those.
            format!(
                "if command -v wget >/dev/null 2>&1; then wget -q -T {1} -O /dev/null {0}; elif command -v curl >/dev/null 2>&1; then curl -fsS -m {1} {0}; elif command -v bash >/dev/null 2>&1; then bash -c 'exec 3<>/dev/tcp/{2}/{3}'; else exit 0; fi",
                final_url, helper_timeout, tcp_host, tcp_port
            )
        }
        "cmd" => hc.endpoint.as_deref()?.to_string(),
        _ => return None,
    })
}

/// Host and port of an http(s) health URL, for the bash /dev/tcp fallback
/// probe. Defaults to port 80/443 by scheme when the authority carries none.
fn health_url_host_port(url: &str) -> (String, u16) {
    let (default_port, rest) = if let Some(rest) = url.strip_prefix("https://") {
        (443, rest)
    } else {
        (80, url.strip_prefix("http://").unwrap_or(url))
    };
    let authority = rest.split('/').next().unwrap_or(rest);
    match authority.rsplit_once(':') {
        Some((host, port)) => match port.parse::<u16>() {
            Ok(port) => (host.to_string(), port),
            Err(_) => (authority.to_string(), default_port),
        },
        None => (authority.to_string(), default_port),
    }
}

fn health_timeout_seconds(raw: &str) -> u64 {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return 5;
    }

    let (number, multiplier) = match trimmed.chars().last() {
        Some('s') | Some('S') => (&trimmed[..trimmed.len() - 1], 1),
        Some('m') | Some('M') => (&trimmed[..trimmed.len() - 1], 60),
        Some('h') | Some('H') => (&trimmed[..trimmed.len() - 1], 3600),
        Some(c) if c.is_ascii_digit() => (trimmed, 1),
        _ => return 5,
    };

    number
        .trim()
        .parse::<u64>()
        .ok()
        .and_then(|n| n.checked_mul(multiplier))
        .filter(|n| *n > 0)
        .unwrap_or(5)
}

/// Parse the manifest's memory_limit string into MiB. Recognises the
/// forms our manifests actually use: "<n>", "<n>m"/"<n>M", "<n>g"/"<n>G",
/// and the IEC "<n>Mi"/"<n>Gi" most manifests are written in (the same
/// forms podman_client's parser accepts). Returns None for anything else;
/// the caller treats None as unlimited.
fn parse_memory_mib(raw: &str) -> Option<u32> {
    let trimmed = raw.trim();
    let trimmed = trimmed
        .strip_suffix('i')
        .filter(|s| s.ends_with(['g', 'G', 'm', 'M', 'k', 'K']))
        .unwrap_or(trimmed);
    if trimmed.is_empty() {
        return None;
    }
    let (num_part, mul) = match trimmed.chars().last()? {
        'g' | 'G' => (&trimmed[..trimmed.len() - 1], 1024u32),
        'm' | 'M' => (&trimmed[..trimmed.len() - 1], 1u32),
        'k' | 'K' => return None, // sub-MiB precision: drop, not worth it
        c if c.is_ascii_digit() => (trimmed, 1u32), // bare number, treat as MiB
        _ => return None,
    };
    num_part.trim().parse::<u32>().ok()?.checked_mul(mul)
}

/// Does a quadlet `.container` unit exist for this container name?
/// Errors count as "unknown" and return false — callers use this to decide
/// whether systemd owns the container, and claiming ownership on an
/// unreadable answer would route lifecycle ops around a live unit.
pub async fn unit_exists(name: &str) -> bool {
    let Ok(dir) = unit_dir().await else {
        return false;
    };
    tokio::fs::try_exists(dir.join(format!("{name}.container")))
        .await
        .unwrap_or(false)
}

#[cfg(test)]
tokio::task_local! {
    pub(crate) static TEST_UNIT_DIR: PathBuf;
}

/// Resolve the per-user quadlet dir under $HOME. Created if missing.
pub async fn unit_dir() -> Result<PathBuf> {
    #[cfg(test)]
    {
        if let Ok(dir) = TEST_UNIT_DIR.try_with(Clone::clone) {
            return Ok(dir);
        }
        static TEST_UNITS: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
        return Ok(TEST_UNITS
            .get_or_init(|| tempfile::tempdir().unwrap().keep())
            .clone());
    }
    #[cfg(not(test))]
    {
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .ok_or_else(|| anyhow!("HOME not set; cannot locate quadlet unit dir"))?;
        let dir = home.join(DEFAULT_REL_UNIT_DIR);
        fs::create_dir_all(&dir)
            .await
            .with_context(|| format!("create_dir_all {}", dir.display()))?;
        Ok(dir)
    }
}

/// The early same-node Portainer repair used a managed Quadlet drop-in. Once
/// the manifest supplies slirp, the two Network= entries are additive and
/// Podman rejects startup. Retire only that exact redundant managed override;
/// arbitrary operator settings must survive reconciliation.
pub async fn redundant_managed_network_override(
    unit: &QuadletUnit,
    dir: &Path,
) -> Result<Option<PathBuf>> {
    if unit.name != "portainer" || !matches!(unit.network, NetworkMode::Slirp4netns) {
        return Ok(None);
    }
    let path = dir.join("portainer.container.d/archy-same-node-network.conf");
    let body = match fs::read_to_string(&path).await {
        Ok(body) => body,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).context("read managed Portainer network override"),
    };
    let lines: Vec<&str> = body
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with(['#', ';']))
        .collect();
    Ok((lines == ["[Container]", "Network=slirp4netns"]).then_some(path))
}

async fn retire_managed_network_override(path: &Path) -> Result<()> {
    let backup = path.with_extension("conf.retired");
    match fs::hard_link(path, &backup).await {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            anyhow::ensure!(
                fs::read(path).await? == fs::read(&backup).await?,
                "Existing Portainer override backup differs; preserve both for operator review"
            );
        }
        Err(error) => return Err(error).context("back up managed Portainer network override"),
    }
    fs::remove_file(path)
        .await
        .context("retire redundant Portainer network override")?;
    tracing::info!("Retired redundant managed Portainer network override; backup retained");
    Ok(())
}

/// Atomically write the manifest unit and retire known redundant managed
/// overrides. Returns true whenever systemd needs a daemon-reload.
pub async fn write_if_changed(unit: &QuadletUnit, dir: &Path) -> Result<bool> {
    archipelago_container::security_options::validate_profiles(
        &archipelago_container::SecurityPolicy {
            apparmor_profile: unit.apparmor_profile.clone(),
            seccomp_profile: unit.seccomp_profile.clone(),
            ..Default::default()
        },
    )?;
    let path = dir.join(unit.unit_filename());
    let new_bytes = unit.render();
    let redundant = redundant_managed_network_override(unit, dir).await?;
    let changed = fs::read_to_string(&path)
        .await
        .map(|old| old != new_bytes)
        .unwrap_or(true);
    if changed {
        fs::create_dir_all(dir)
            .await
            .with_context(|| format!("create_dir_all {}", dir.display()))?;
        let tmp = path.with_extension("container.tmp");
        fs::write(&tmp, new_bytes.as_bytes())
            .await
            .with_context(|| format!("write tmp {}", tmp.display()))?;
        fs::rename(&tmp, &path)
            .await
            .with_context(|| format!("rename {} -> {}", tmp.display(), path.display()))?;
    }
    if let Some(override_path) = &redundant {
        retire_managed_network_override(override_path).await?;
    }
    Ok(changed || redundant.is_some())
}

/// Reload the user systemd manager. Required after any quadlet write
/// or removal so systemd picks up the generated `.service` translation.
pub async fn daemon_reload_user() -> Result<()> {
    // Bounded: a wedged user manager (e.g. a unit stuck "deactivating" while
    // podman hangs) could otherwise block daemon-reload indefinitely and freeze
    // any caller — notably uninstall teardown.
    let status = systemctl_user_status(&["daemon-reload"], Duration::from_secs(30))
        .await
        .context("systemctl --user daemon-reload")?;
    if !status.success() {
        return Err(anyhow!("systemctl --user daemon-reload exited {status}"));
    }
    Ok(())
}

/// Enable + start a quadlet-generated service. `enable --now` makes it
/// survive reboots and starts it immediately.
pub async fn enable_now(service: &str) -> Result<()> {
    // Quadlet-generated units cannot be `enable`d directly because the
    // .service file lives under /run, not /etc — `enable` would refuse
    // ("transient or generated"). The unit's `[Install] WantedBy` is
    // honoured at daemon-reload, so we just start it.
    let status = systemctl_user_status(&["start", service], QUADLET_START_TIMEOUT)
        .await
        .with_context(|| format!("systemctl --user start {service}"))?;
    if !status.success() {
        if wait_not_deactivating(service, Duration::from_secs(30)).await {
            let retry = systemctl_user_status(&["start", service], QUADLET_START_TIMEOUT)
                .await
                .with_context(|| format!("retry systemctl --user start {service}"))?;
            if retry.success() {
                return Ok(());
            }
            return Err(anyhow!(
                "systemctl --user start {service} exited {status}; retry exited {retry}"
            ));
        }
        return Err(anyhow!("systemctl --user start {service} exited {status}"));
    }
    Ok(())
}

/// Restart a generated Quadlet service after rewriting a known-bad unit.
pub async fn restart_service(service: &str) -> Result<()> {
    // `systemctl restart` hides the stop phase. On rootless Podman nodes a
    // generated unit can sit in deactivating while `podman rm -f` hangs, which
    // makes RPC/UI state look frozen. Split restart into bounded stop + start
    // so stop timeouts can be recovered with an app-scoped kill/reset.
    if let Err(err) = stop_service(service).await {
        tracing::warn!(
            service = %service,
            error = %err,
            "quadlet stop failed during restart; waiting for unit to settle before start"
        );
    }
    if !wait_not_deactivating(service, Duration::from_secs(120)).await {
        return Err(anyhow!(
            "systemctl --user restart {service} could not leave deactivating state"
        ));
    }
    enable_now(service).await
}

/// Stop a generated Quadlet service without removing its unit file.
pub async fn stop_service(service: &str) -> Result<()> {
    stop_service_with_timeout(service, QUADLET_STOP_TIMEOUT).await
}

/// Stop a user service, waiting up to `timeout` for a graceful stop before
/// force-killing the app-scoped unit. Slow-to-SIGTERM apps (bitcoin-core ~600s,
/// lnd ~330s) must not be SIGKILLed at the default 45s — that risks data
/// corruption — so the orchestrator passes the per-app grace here. Never waits
/// less than `QUADLET_STOP_TIMEOUT`.
pub async fn stop_service_with_timeout(service: &str, timeout: Duration) -> Result<()> {
    let name = service.strip_suffix(".service").unwrap_or(service);
    let body = fs::read_to_string(unit_dir().await?.join(format!("{name}.container")))
        .await
        .unwrap_or_default();
    let timeout = timeout.max(stop_wait_timeout(name, &body));
    match systemctl_user_status(&["stop", service], timeout).await {
        Ok(status) if status.success() => Ok(()),
        Ok(status) => Err(anyhow!("systemctl --user stop {service} exited {status}")),
        Err(err) => {
            tracing::warn!(
                service = %service,
                error = %err,
                "quadlet stop timed out/failed; killing app-scoped unit"
            );
            kill_and_reset_service(service).await?;
            if !wait_not_deactivating(service, Duration::from_secs(60)).await {
                return Err(anyhow!(
                    "systemctl --user stop {service} remained deactivating after app-scoped kill"
                ));
            }
            Ok(())
        }
    }
}

/// The command waiter must outlive both the container grace and systemd's
/// stop deadline. Restart/repair callers must not kill Bitcoin at 45 seconds.
fn stop_wait_timeout(name: &str, unit_body: &str) -> Duration {
    Duration::from_secs(stop_grace_from_unit(name, unit_body).saturating_add(30))
        .max(QUADLET_STOP_TIMEOUT)
}

fn stop_grace_from_unit(name: &str, unit_body: &str) -> u64 {
    directive_values(unit_body, "StopTimeout=")
        .last()
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or_else(|| archipelago_container::runtime::stop_grace_secs_for(name))
}

async fn systemctl_user_status(
    args: &[&str],
    timeout: Duration,
) -> Result<std::process::ExitStatus> {
    #[cfg(test)]
    {
        use std::os::unix::process::ExitStatusExt;
        let _ = (args, timeout);
        return Ok(std::process::ExitStatus::from_raw(0));
    }
    #[cfg(not(test))]
    {
        let mut cmd = Command::new("systemctl");
        cmd.arg("--user").args(args);
        cmd.kill_on_drop(true);
        tokio::time::timeout(timeout, cmd.status())
            .await
            .with_context(|| {
                format!(
                    "systemctl --user {} timed out after {}s",
                    args.join(" "),
                    timeout.as_secs()
                )
            })?
            .with_context(|| format!("spawn systemctl --user {}", args.join(" ")))
    }
}

async fn kill_and_reset_service(service: &str) -> Result<()> {
    let _ = systemctl_user_status(
        &["kill", "--kill-whom=all", "-s", "SIGKILL", service],
        Duration::from_secs(15),
    )
    .await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    let _ = systemctl_user_status(&["reset-failed", service], Duration::from_secs(15)).await;
    Ok(())
}

async fn wait_not_deactivating(service: &str, timeout: Duration) -> bool {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        let Ok(status) =
            systemctl_user_output(&["is-active", service], Duration::from_secs(5)).await
        else {
            return true;
        };
        let state = String::from_utf8_lossy(&status.stdout).trim().to_string();
        if state != "deactivating" && state != "activating" {
            return true;
        }
        if tokio::time::Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
}

async fn systemctl_user_output(args: &[&str], timeout: Duration) -> Result<std::process::Output> {
    #[cfg(test)]
    {
        let _ = (args, timeout);
        anyhow::bail!("Unit tests have no real user service manager");
    }
    #[cfg(not(test))]
    {
        let mut cmd = Command::new("systemctl");
        cmd.arg("--user").args(args);
        cmd.kill_on_drop(true);
        tokio::time::timeout(timeout, cmd.output())
            .await
            .with_context(|| {
                format!(
                    "systemctl --user {} timed out after {}s",
                    args.join(" "),
                    timeout.as_secs()
                )
            })?
            .with_context(|| format!("spawn systemctl --user {}", args.join(" ")))
    }
}

pub fn contains_stale_health_gate(unit_body: &str) -> bool {
    unit_body.contains("Notify=healthy")
        || unit_body.contains("TimeoutStartSec=600")
        || unit_body.contains("HealthCmd=nc -z")
}

pub fn health_cmd_changed(old_body: &str, new_body: &str) -> bool {
    directive_values(old_body, "HealthCmd=") != directive_values(new_body, "HealthCmd=")
        || directive_values(old_body, "HealthInterval=")
            != directive_values(new_body, "HealthInterval=")
        || directive_values(old_body, "HealthTimeout=")
            != directive_values(new_body, "HealthTimeout=")
        || directive_values(old_body, "HealthRetries=")
            != directive_values(new_body, "HealthRetries=")
}

/// A unit rewrite and a successful systemd restart are separate operations.
/// Keep the restart obligation across errors or a management-daemon restart.
pub struct RestartObligation {
    marker: PathBuf,
    pending: bool,
}

impl RestartObligation {
    pub async fn prepare(unit_path: &Path, newly_required: bool) -> Result<Self> {
        let marker = unit_path.with_extension("restart-pending");
        if newly_required {
            // Contents contain no manifest environment or credentials. sync_all
            // makes the obligation durable before the subsequent unit rename.
            let file = tokio::fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(false)
                .open(&marker)
                .await
                .context("record pending Quadlet restart")?;
            file.sync_all().await?;
            if let Some(parent) = marker.parent() {
                tokio::fs::File::open(parent).await?.sync_all().await?;
            }
        }
        let pending = tokio::fs::try_exists(&marker).await?;
        Ok(Self { marker, pending })
    }

    pub fn is_pending(&self) -> bool {
        self.pending
    }

    /// Call only after systemd accepted the replacement service successfully.
    pub async fn complete(self) -> Result<()> {
        if self.pending {
            tokio::fs::remove_file(&self.marker)
                .await
                .context("clear completed Quadlet restart")?;
            if let Some(parent) = self.marker.parent() {
                tokio::fs::File::open(parent).await?.sync_all().await?;
            }
        }
        Ok(())
    }
}

pub fn publish_ports_changed(old_body: &str, new_body: &str) -> bool {
    let old_ports = directive_values(old_body, "PublishPort=");
    let new_ports = directive_values(new_body, "PublishPort=");
    old_ports != new_ports
}

pub fn security_changed(old_body: &str, new_body: &str) -> bool {
    let security_args = |body: &str| {
        directive_values(body, "PodmanArgs=")
            .into_iter()
            .filter(|arg| arg.contains("--security-opt"))
            .collect::<Vec<_>>()
    };
    security_args(old_body) != security_args(new_body)
        || [
            "AddCapability=",
            "DropCapability=",
            "NoNewPrivileges=",
            "SeccompProfile=",
            "ReadOnly=",
            "User=",
        ]
        .iter()
        .any(|directive| {
            let mut old = directive_values(old_body, directive);
            let mut new = directive_values(new_body, directive);
            old.sort();
            new.sort();
            old != new
        })
}

pub fn network_aliases_changed(old_body: &str, new_body: &str) -> bool {
    let old_network = directive_values(old_body, "Network=");
    let new_network = directive_values(new_body, "Network=");
    let old_aliases = directive_values(old_body, "NetworkAlias=");
    let new_aliases = directive_values(new_body, "NetworkAlias=");
    old_network != new_network || old_aliases != new_aliases
}

/// These renderer changes affect the running container, not just metadata.
/// Route them through the orchestrator's backup/restart-obligation path so a
/// newly enforced limit or mount is not silently deferred to the next boot.
/// Preserve order: nested tmpfs destinations can depend on mount ordering.
/// A space-containing target is serialized as one double-quoted argv item.
pub fn resource_limits_and_tmpfs_changed(old_body: &str, new_body: &str) -> bool {
    fn relevant(body: &str) -> Vec<String> {
        directive_values(body, "PodmanArgs=")
            .into_iter()
            .filter(|arg| {
                let arg = arg.trim_start_matches('"');
                arg.starts_with("--memory=")
                    || arg.starts_with("--cpus=")
                    || arg.starts_with("--tmpfs=")
            })
            .collect()
    }
    relevant(old_body) != relevant(new_body)
}

pub fn exec_changed(old_body: &str, new_body: &str) -> bool {
    // Entrypoint= and Exec= together define what the container runs, so a drift
    // in either must recreate the container (e.g. when this renderer first
    // splits a folded `Exec=sh -lc ...` into `Entrypoint=sh` + `Exec=-lc ...`).
    directive_values(old_body, "ExecStartPre=") != directive_values(new_body, "ExecStartPre=")
        || directive_values(old_body, "Exec=") != directive_values(new_body, "Exec=")
        || directive_values(old_body, "Entrypoint=") != directive_values(new_body, "Entrypoint=")
}

fn directive_values(unit_body: &str, prefix: &str) -> Vec<String> {
    unit_body
        .lines()
        .filter_map(|line| line.trim().strip_prefix(prefix))
        .map(str::to_string)
        .collect()
}

/// Stop + remove a quadlet unit and its on-disk file. Best-effort:
/// errors stop only the destructive write at the failing step so a
/// partial removal doesn't leave a quadlet file pointing at a service
/// that systemd no longer knows about.
pub async fn disable_remove(unit_name: &str, dir: &Path) -> Result<()> {
    let svc = format!("{unit_name}.service");
    let path = dir.join(format!("{unit_name}.container"));
    let body = fs::read_to_string(&path).await.unwrap_or_default();
    let timeout = stop_wait_timeout(unit_name, &body);
    let grace = stop_grace_from_unit(unit_name, &body).to_string();
    // Stop first; ignore failure (unit may already be down). BOUNDED — on
    // rootless podman a generated unit can wedge in "deactivating" while
    // `podman rm -f` hangs underneath it, and an unbounded `systemctl stop`
    // would block the entire uninstall forever: the progress bar freezes and
    // the package entry is stranded in `Removing` (a ghost in My Apps that also
    // blocks reinstall). If the graceful stop times out, escalate to
    // SIGKILL + reset-failed so teardown always proceeds.
    if systemctl_user_status(&["stop", &svc], timeout)
        .await
        .is_err()
    {
        let _ = kill_and_reset_service(&svc).await;
    }
    if fs::try_exists(&path).await.unwrap_or(false) {
        match fs::remove_file(&path).await {
            Ok(()) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => return Err(err).with_context(|| format!("remove {}", path.display())),
        }
    }
    daemon_reload_user().await.ok();
    // Defensive: kill the actual container too, in case quadlet left it.
    // Bounded so a hung podman store can't re-introduce the stall this function
    // exists to avoid.
    let _ = tokio::time::timeout(
        timeout,
        Command::new("podman")
            .args(["rm", "-f", "--ignore", "--time", &grace, unit_name])
            .status(),
    )
    .await;
    Ok(())
}

/// Is the quadlet-generated service currently active?
pub async fn is_active(service: &str) -> bool {
    if cfg!(test) {
        return false;
    }
    Command::new("systemctl")
        .args(["--user", "is-active", "--quiet", service])
        .status()
        .await
        .map(|s| s.success())
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    #[test]
    fn filebrowser_prestart_credentials_are_a_required_runtime_change() {
        let unit = super::QuadletUnit {
            name: "filebrowser".into(),
            image: "registry.example/filebrowser:v2.63.23".into(),
            ..Default::default()
        };
        let rendered = unit.render();
        assert!(rendered.contains("ExecStartPre=/usr/bin/python3 /opt/archipelago/scripts/filebrowser-credentials.py --image registry.example/filebrowser:v2.63.23"));
        let old = rendered
            .lines()
            .filter(|line| !line.starts_with("ExecStartPre="))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(super::exec_changed(&old, &rendered));
        assert!(!super::exec_changed(&rendered, &rendered));
        let other = super::QuadletUnit {
            name: "other-app".into(),
            ..unit
        };
        assert!(!other.render().contains("filebrowser-credentials.py"));
    }
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn shutdown_grace_covers_container_systemd_and_caller() {
        for (name, grace) in [
            ("bitcoin-core", 600),
            ("bitcoin-knots", 600),
            ("lnd", 330),
            ("electrumx", 300),
            ("other", 30),
        ] {
            let unit = QuadletUnit {
                name: name.into(),
                ..Default::default()
            };
            let body = unit.render();
            assert!(body.contains(&format!("StopTimeout={grace}\n")));
            assert!(body.contains(&format!("TimeoutStopSec={}\n", grace + 15)));
            assert!(body.contains(&format!("podman stop --ignore --time={grace} --cidfile=")));
            assert_eq!(
                stop_wait_timeout(name, &body),
                Duration::from_secs(grace + 30)
            );
            // Legacy units have no StopTimeout directive yet.
            assert_eq!(stop_wait_timeout(name, ""), Duration::from_secs(grace + 30));
        }
    }

    #[test]
    fn custom_stop_grace_survives_render_and_restart_budget() {
        let manifest: AppManifest = serde_yaml::from_str(
            r#"
app:
  id: custom-db
  name: Custom database
  version: 1.0.0
  stop_grace_secs: 900
  container:
    image: example/db:1
"#,
        )
        .unwrap();
        let unit = QuadletUnit::from_manifest(&manifest, "custom-db");
        assert_eq!(unit.stop_grace_secs, Some(900));
        assert_eq!(
            stop_wait_timeout("custom-db", &unit.render()),
            Duration::from_secs(930)
        );
        assert_eq!(
            stop_wait_timeout("lnd", "StopTimeout=invalid"),
            Duration::from_secs(360)
        );
    }

    #[test]
    fn stop_grace_migration_does_not_request_an_execution_restart() {
        let unit = sample_unit();
        let new = unit.render();
        let old = new
            .lines()
            .filter(|line| {
                !line.starts_with("StopTimeout=")
                    && !line.starts_with("TimeoutStopSec=")
                    && !line.starts_with("ExecStop=")
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(!exec_changed(&old, &new));
        assert!(!publish_ports_changed(&old, &new));
        assert!(!network_aliases_changed(&old, &new));
        assert!(!health_cmd_changed(&old, &new));
    }

    #[test]
    fn actual_quadlet_generator_stops_before_forced_removal() {
        let generator = Path::new("/usr/lib/systemd/system-generators/podman-system-generator");
        if !generator.exists() {
            eprintln!(
                "Quadlet generator unavailable; run this regression on the Linux release host"
            );
            return;
        }
        let dir = tempdir().unwrap();
        let unit = QuadletUnit {
            name: "grace-test".into(),
            image: "localhost/test:latest".into(),
            stop_grace_secs: Some(600),
            ..Default::default()
        };
        std::fs::write(dir.path().join("grace-test.container"), unit.render()).unwrap();
        let output = std::process::Command::new(generator)
            .args(["--user", "--dryrun"])
            .env("QUADLET_UNIT_DIRS", dir.path())
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let generated = String::from_utf8_lossy(&output.stdout).to_string()
            + &String::from_utf8_lossy(&output.stderr);
        let stop = generated
            .find("ExecStop=/usr/bin/podman stop --ignore --time=600")
            .unwrap();
        let remove = generated.find("ExecStop=/usr/bin/podman rm ").unwrap();
        assert!(
            stop < remove,
            "Legacy container must stop gracefully before removal"
        );
        assert!(generated.contains("--stop-timeout 600"));
        assert!(generated.contains("TimeoutStopSec=615"));
    }

    #[test]
    fn render_emits_secret_env_by_reference_never_value() {
        let u = QuadletUnit {
            name: "t".into(),
            description: "t".into(),
            image: "img".into(),
            secret_env: vec![("DB_PASS".into(), "archy-env-app-db_pass".into())],
            labels: vec![("io.archipelago.secret-env-hash".into(), "abc123".into())],
            ..QuadletUnit::default()
        };
        let s = u.render();
        assert!(s.contains("Secret=archy-env-app-db_pass,type=env,target=DB_PASS"));
        assert!(s.contains("Label=io.archipelago.secret-env-hash=abc123"));
        // the secret VALUE never had a path into this unit — but guard the
        // env channel anyway: no Environment= line may mention the key
        assert!(!s.contains("Environment=DB_PASS"));
    }

    fn sample_unit() -> QuadletUnit {
        QuadletUnit {
            name: "archy-bitcoin-ui".into(),
            description: "Bitcoin RPC UI proxy".into(),
            image: "source.archipelago-foundation.org/lfg2025/bitcoin-ui:1.7.84-alpha".into(),
            network: NetworkMode::Host,
            user: Some("0:0".into()),
            memory_mb: Some(128),
            cap_drop_all: true,
            cap_add: vec![
                "CHOWN".into(),
                "DAC_OVERRIDE".into(),
                "NET_BIND_SERVICE".into(),
                "SETUID".into(),
                "SETGID".into(),
            ],
            bind_mounts: vec![BindMount {
                host: PathBuf::from("/var/lib/archipelago/bitcoin-ui/nginx.conf"),
                container: PathBuf::from("/etc/nginx/conf.d/default.conf"),
                read_only: true,
            }],
            extra_podman_args: vec![],
            depends_on: vec![],
            ..QuadletUnit::default()
        }
    }

    #[test]
    fn render_contains_required_directives() {
        let s = sample_unit().render();
        assert!(s.contains("[Container]"));
        assert!(s.contains("ContainerName=archy-bitcoin-ui"));
        assert!(
            s.contains("Image=source.archipelago-foundation.org/lfg2025/bitcoin-ui:1.7.84-alpha")
        );
        assert!(s.contains("Pull=never"));
        assert!(s.contains("Network=host"));
        assert!(s.contains("DropCapability=ALL"));
        assert!(s.contains("AddCapability=CHOWN"));
        assert!(s.contains("AddCapability=NET_BIND_SERVICE"));
        assert!(s.contains("PodmanArgs=--memory=128m"));
        assert!(s.contains(
            "Volume=/var/lib/archipelago/bitcoin-ui/nginx.conf:/etc/nginx/conf.d/default.conf:ro,Z"
        ));
        assert!(s.contains("[Service]"));
        assert!(s.contains("Restart=always"));
        assert!(s.contains("WantedBy=default.target"));
    }

    #[test]
    fn render_bridge_network_emits_network_name() {
        let mut u = sample_unit();
        u.network = NetworkMode::Bridge("archy-bitcoin-ui-net".into());
        let s = u.render();
        assert!(s.contains("Network=archy-bitcoin-ui-net"));
        assert!(!s.contains("Network=host"));
    }

    #[test]
    fn render_host_network_omits_publish_ports() {
        // Podman rejects PublishPort with Network=host (crash-loop exit 125).
        let mut u = sample_unit();
        u.network = NetworkMode::Host;
        u.ports = vec![(3000, 3000, "tcp".into(), String::new())];
        let s = u.render();
        assert!(s.contains("Network=host"));
        assert!(!s.contains("PublishPort"));
    }

    #[test]
    fn render_non_host_network_emits_publish_ports() {
        let mut u = sample_unit();
        u.network = NetworkMode::Bridge("archy-net".into());
        u.ports = vec![(3000, 3000, "tcp".into(), String::new())];
        let s = u.render();
        assert!(s.contains("PublishPort=0.0.0.0:3000:3000/tcp"));
    }

    #[test]
    fn unit_filename_and_service_name_are_consistent() {
        let u = sample_unit();
        assert_eq!(u.unit_filename(), "archy-bitcoin-ui.container");
        assert_eq!(u.service_name(), "archy-bitcoin-ui.service");
    }

    #[tokio::test]
    async fn confinement_profiles_render_and_invalid_changes_preserve_unit() {
        let dir = tempfile::tempdir().unwrap();
        let mut unit = sample_unit();
        unit.apparmor_profile = Some("archipelago-example".into());
        unit.seccomp_profile = Some("/etc/archipelago/seccomp/example.json".into());
        let rendered = unit.render();
        assert!(rendered.contains("--security-opt=apparmor=archipelago-example"));
        assert!(rendered.contains("SeccompProfile=/etc/archipelago/seccomp/example.json"));
        assert!(security_changed(&sample_unit().render(), &rendered));
        write_if_changed(&unit, dir.path()).await.unwrap();
        let before = fs::read(dir.path().join(unit.unit_filename()))
            .await
            .unwrap();
        for invalid in ["unconfined", "bad\nPodmanArgs=--privileged"] {
            unit.apparmor_profile = Some(invalid.into());
            assert!(write_if_changed(&unit, dir.path()).await.is_err());
            assert_eq!(
                fs::read(dir.path().join(unit.unit_filename()))
                    .await
                    .unwrap(),
                before
            );
        }
    }

    #[tokio::test]
    async fn write_if_changed_writes_first_time_then_noops() {
        let dir = tempdir().unwrap();
        let u = sample_unit();
        let changed = write_if_changed(&u, dir.path()).await.unwrap();
        assert!(changed, "first write must report changed");
        let on_disk = tokio::fs::read_to_string(dir.path().join(u.unit_filename()))
            .await
            .unwrap();
        assert!(on_disk.starts_with("# Generated by archipelago"));

        let changed2 = write_if_changed(&u, dir.path()).await.unwrap();
        assert!(!changed2, "second write with identical bytes must no-op");
    }

    #[tokio::test]
    async fn write_if_changed_rewrites_when_field_changes() {
        let dir = tempdir().unwrap();
        let mut u = sample_unit();
        write_if_changed(&u, dir.path()).await.unwrap();

        u.memory_mb = Some(256);
        let changed = write_if_changed(&u, dir.path()).await.unwrap();
        assert!(changed, "field change must trigger rewrite");
        let on_disk = tokio::fs::read_to_string(dir.path().join(u.unit_filename()))
            .await
            .unwrap();
        assert!(on_disk.contains("PodmanArgs=--memory=256m"));
    }

    #[tokio::test]
    async fn write_if_changed_atomic_rename_leaves_no_tmp() {
        let dir = tempdir().unwrap();
        write_if_changed(&sample_unit(), dir.path()).await.unwrap();
        let mut entries = tokio::fs::read_dir(dir.path()).await.unwrap();
        while let Some(e) = entries.next_entry().await.unwrap() {
            assert!(
                !e.file_name().to_string_lossy().ends_with(".tmp"),
                "atomic rename must leave no .tmp residue"
            );
        }
    }

    // ────────────────────────────────────────────────────────────────
    // Phase 3.1 backend renderer tests
    // ────────────────────────────────────────────────────────────────

    #[test]
    fn parse_memory_mib_recognises_common_forms() {
        assert_eq!(parse_memory_mib("1024"), Some(1024));
        assert_eq!(parse_memory_mib("512m"), Some(512));
        assert_eq!(parse_memory_mib("512M"), Some(512));
        assert_eq!(parse_memory_mib("2g"), Some(2048));
        assert_eq!(parse_memory_mib("2G"), Some(2048));
        assert_eq!(parse_memory_mib("1k"), None); // sub-MiB rejected
        assert_eq!(parse_memory_mib("garbage"), None);
        assert_eq!(parse_memory_mib(""), None);
        assert_eq!(parse_memory_mib(" 256m "), Some(256));
    }

    #[test]
    fn parse_memory_mib_accepts_iec_suffixes() {
        // Most manifests write limits as "4Gi" / "512Mi"; these used to be
        // dropped, leaving the quadlet with no memory cap at all.
        assert_eq!(parse_memory_mib("4Gi"), Some(4096));
        assert_eq!(parse_memory_mib("512Mi"), Some(512));
        assert_eq!(parse_memory_mib("2gi"), Some(2048));
        assert_eq!(parse_memory_mib("512Ki"), None);
        assert_eq!(parse_memory_mib("Gi"), None);
        assert_eq!(parse_memory_mib("4i"), None);
    }

    #[test]
    fn shell_join_quotes_only_when_needed() {
        assert_eq!(shell_join(&["bitcoind".into()]), "bitcoind");
        assert_eq!(
            shell_join(&["bitcoind".into(), "-server=1".into()]),
            "bitcoind -server=1"
        );
        // Whitespace forces quoting:
        assert_eq!(
            shell_join(&["bash".into(), "-c".into(), "echo hi".into()]),
            "bash -c \"echo hi\""
        );
        // Embedded quotes must escape:
        assert_eq!(shell_join(&[r#"say "hi""#.into()]), r#""say \"hi\"""#);
        assert_eq!(
            shell_join(&[
                "sh".into(),
                "-lc".into(),
                "if true; then\n  exec app;\nfi".into()
            ]),
            "sh -lc \"if true; then   exec app; fi\""
        );
    }

    #[test]
    fn apostrophes_survive_quadlet_argument_and_environment_parsing() {
        // A whitespace-free Node script reproduced this in a real Quadlet:
        // unquoted apostrophes were consumed by the parser, changing JS strings
        // into identifiers and preventing the app from starting.
        assert_eq!(
            shell_join(&["require('http')".into()]),
            "\"require('http')\""
        );
        assert_eq!(quote_environment("NAME=O'Brien"), "\"NAME=O'Brien\"");
    }

    #[test]
    fn quote_environment_quotes_values_with_spaces() {
        assert_eq!(
            quote_environment("BITCOIN_RPC_PASS=secret"),
            "BITCOIN_RPC_PASS=secret"
        );
        assert_eq!(
            quote_environment("RELAY_NAME=Archipelago Nostr Relay"),
            "\"RELAY_NAME=Archipelago Nostr Relay\""
        );
        assert_eq!(
            quote_environment("GREETING=say \"hi\""),
            "\"GREETING=say \\\"hi\\\"\""
        );
    }

    #[test]
    fn percent_is_escaped_for_systemd_specifiers() {
        // Regression: a bare `%s` in an Exec= line is a systemd specifier
        // (user's shell = /bin/bash) once quadlet copies it into the
        // generated ExecStart — bitcoind's rpc.conf came out as
        // `rpcuser=/bin/bash` and every RPC consumer got 401s.
        assert_eq!(
            shell_join(&["printf 'rpcuser=%s' \"$U\"".to_string()]),
            "\"printf 'rpcuser=%%s' \\\"$$U\\\"\""
        );
        assert_eq!(shell_join(&["--fmt=%h:%p".to_string()]), "--fmt=%%h:%%p");
        assert_eq!(quote_environment("FMT=%m"), "FMT=%%m");
    }

    #[test]
    fn restart_policy_emits_correct_systemd_string() {
        assert_eq!(RestartPolicy::Always.as_systemd(), "always");
        assert_eq!(RestartPolicy::OnFailure.as_systemd(), "on-failure");
    }

    #[test]
    fn render_bound_ports_prefix_the_bind_address() {
        // Bitcoin RPC hardening: the same host port published on loopback +
        // the archy-net gateway; an unbound port must render byte-identical
        // to the legacy form so existing units don't read as drifted.
        let u = QuadletUnit {
            name: "bitcoin-knots".into(),
            image: "registry/bitcoin-knots:latest".into(),
            network: NetworkMode::Bridge("archy-net".into()),
            ports: vec![
                (8332, 8332, "tcp".into(), "127.0.0.1".into()),
                (8332, 8332, "tcp".into(), "10.89.0.1".into()),
                (8333, 8333, "tcp".into(), String::new()),
            ],
            ..QuadletUnit::default()
        };
        let s = u.render();
        assert!(s.contains("PublishPort=127.0.0.1:8332:8332/tcp"));
        assert!(s.contains("PublishPort=10.89.0.1:8332:8332/tcp"));
        assert!(s.contains("PublishPort=0.0.0.0:8333:8333/tcp"));
        assert!(!s.contains("PublishPort=0.0.0.0:8332:8332/tcp"));
    }

    #[test]
    fn render_emits_backend_directives_when_set() {
        let u = QuadletUnit {
            name: "bitcoin-knots".into(),
            description: "Bitcoin Knots backend".into(),
            image: "registry/bitcoin-knots:latest".into(),
            network: NetworkMode::Bridge("archy-net".into()),
            cap_drop_all: true,
            cap_add: vec!["NET_BIND_SERVICE".into()],
            ports: vec![
                (8332, 8332, "tcp".into(), String::new()),
                (8333, 8333, "tcp".into(), String::new()),
            ],
            environment: vec![
                "BITCOIN_RPC_USER=archipelago".into(),
                "BITCOIN_RPC_PASS=secret".into(),
                "RELAY_NAME=Archipelago Nostr Relay".into(),
            ],
            devices: vec!["/dev/kvm".into()],
            add_hosts: vec![("host.archipelago".into(), "10.89.0.1".into())],
            entrypoint: Some(vec!["/usr/local/bin/bitcoind".into()]),
            command: vec!["-server=1".into(), "-rpcbind=0.0.0.0".into()],
            read_only_root: true,
            no_new_privileges: true,
            cpu_quota: Some(2),
            restart_policy: RestartPolicy::OnFailure,
            ..QuadletUnit::default()
        };
        let s = u.render();
        assert!(s.contains("PublishPort=0.0.0.0:8332:8332/tcp"));
        assert!(s.contains("PublishPort=0.0.0.0:8333:8333/tcp"));
        assert!(s.contains("Environment=BITCOIN_RPC_USER=archipelago"));
        assert!(s.contains("Environment=BITCOIN_RPC_PASS=secret"));
        assert!(s.contains("Environment=\"RELAY_NAME=Archipelago Nostr Relay\""));
        assert!(s.contains("AddDevice=/dev/kvm"));
        assert!(s.contains("AddHost=host.archipelago:10.89.0.1"));
        assert!(s.contains("ReadOnly=true"));
        assert!(s.contains("NoNewPrivileges=true"));
        assert!(s.contains("PodmanArgs=--cpus=2"));
        // Manifest entrypoint becomes a real Entrypoint= override (not folded
        // into Exec=), so the unit doesn't depend on the image's own ENTRYPOINT.
        assert!(s.contains("Entrypoint=/usr/local/bin/bitcoind"));
        assert!(s.contains("Exec=-server=1 -rpcbind=0.0.0.0"));
        assert!(s.contains("Restart=on-failure"));
        assert!(s.contains("Network=archy-net"));
    }

    #[test]
    fn render_skips_backend_directives_when_default() {
        // Companion-style unit: backend extension fields all defaulted.
        // Rendered bytes must not include any of the backend directives,
        // so existing companion units stay byte-identical to before.
        let s = sample_unit().render();
        assert!(!s.contains("PublishPort="));
        assert!(!s.contains("Environment="));
        assert!(!s.contains("AddDevice="));
        assert!(!s.contains("AddHost="));
        assert!(!s.contains("ReadOnly="));
        assert!(!s.contains("NoNewPrivileges="));
        assert!(!s.contains("Exec="));
        assert!(!s.contains("--cpus="));
        // Default RestartPolicy is Always — companions rely on this.
        assert!(s.contains("Restart=always"));
    }

    #[test]
    fn from_manifest_translates_a_typical_backend() {
        let yaml = r#"
app:
  id: bitcoin-knots
  name: Bitcoin Knots
  version: 1.0.0
  container:
    image: registry/bitcoin-knots:1.0
    network: archy-net
    entrypoint: ["/usr/local/bin/bitcoind"]
    custom_args: ["-server=1", "-rpcbind=0.0.0.0"]
  ports:
    - host: 8332
      container: 8332
      protocol: tcp
  volumes:
    - type: bind
      source: /var/lib/archipelago/bitcoin
      target: /home/bitcoin/.bitcoin
      options: []
  environment:
    - BITCOIN_NETWORK=mainnet
  devices: []
  resources:
    cpu_limit: 4
    memory_limit: 2g
  security:
    capabilities: ["NET_BIND_SERVICE"]
    readonly_root: true
    network_policy: isolated
"#;
        let m = AppManifest::parse(yaml).expect("manifest must parse");
        let u = QuadletUnit::from_manifest(&m, "bitcoin-knots");
        assert_eq!(u.name, "bitcoin-knots");
        assert_eq!(u.image, "registry/bitcoin-knots:1.0");
        assert!(matches!(u.network, NetworkMode::Bridge(ref n) if n == "archy-net"));
        assert_eq!(u.memory_mb, Some(2048));
        assert_eq!(u.cpu_quota, Some(4));
        assert!(u.read_only_root);
        assert!(u.no_new_privileges);
        assert_eq!(u.cap_add, vec!["NET_BIND_SERVICE"]);
        assert_eq!(
            u.ports,
            vec![(8332, 8332, "tcp".to_string(), String::new())]
        );
        assert_eq!(u.environment, vec!["BITCOIN_NETWORK=mainnet"]);
        assert_eq!(u.bind_mounts.len(), 1);
        assert_eq!(
            u.bind_mounts[0].host,
            PathBuf::from("/var/lib/archipelago/bitcoin")
        );
        assert!(!u.bind_mounts[0].read_only);
        assert_eq!(u.entrypoint, Some(vec!["/usr/local/bin/bitcoind".into()]));
        assert_eq!(u.command, vec!["-server=1", "-rpcbind=0.0.0.0"]);
        assert!(u
            .add_hosts
            .iter()
            .any(|(n, ip)| n == "host.archipelago" && ip == "10.89.0.1"));
        // Always, not OnFailure. Quadlet renders `--rm`, so OnFailure left a
        // cleanly-exited app both deleted and unrestarted — the vanishing
        // bitcoin-knots/electrumx bug. Do not relax this back.
        assert_eq!(u.restart_policy, RestartPolicy::Always);
    }

    #[test]
    fn from_manifest_uses_default_network_for_isolated_ports() {
        let yaml = r#"
app:
  id: searxng
  name: SearXNG
  version: 1.0.0
  container:
    image: searxng:latest
  ports:
    - host: 8888
      container: 8080
      protocol: tcp
  security:
    network_policy: isolated
    user: 977
"#;
        let m = AppManifest::parse(yaml).expect("manifest must parse");
        let s = QuadletUnit::from_manifest(&m, "searxng").render();

        assert!(s.contains("PublishPort=0.0.0.0:8888:8080/tcp"));
        assert!(!s.contains("Network=host"));
        assert!(s.contains("\nUser=977\n"));
    }

    #[test]
    fn portainer_catalog_network_repairs_same_node_routing_without_exposing_backend() {
        let manifest = AppManifest::parse(include_str!("../../../../apps/portainer/manifest.yml"))
            .expect("shipped Portainer manifest must parse");
        let new = QuadletUnit::from_manifest(&manifest, "portainer").render();
        assert!(new.contains("Network=slirp4netns\n"));
        assert!(!new.contains("NetworkAlias="));
        assert!(new.contains("PublishPort=127.0.0.1:9000:9000/tcp"));
        assert!(!new.contains("PublishPort=0.0.0.0"));
        // The upgrade changes networking only: retain both state mounts and the
        // existing rootless socket, without an app.ini or repository rewrite.
        assert!(new.contains("Volume=/var/lib/archipelago/portainer:/data"));
        assert!(new.contains("Volume=/var/lib/archipelago/portainer/compose:/data/compose"));
        assert!(new.contains("Volume=/run/user/1000/podman/podman.sock:/var/run/docker.sock"));
        let old = new.replace("Network=slirp4netns\n", "");
        assert!(network_aliases_changed(&old, &new));
        assert!(!network_aliases_changed(&new, &new));
        assert!(!publish_ports_changed(&old, &new));
    }

    #[test]
    fn from_manifest_slirp4netns_omits_network_alias() {
        let yaml = r#"
app:
  id: vaultwarden
  name: Vaultwarden
  version: 1.0.0
  container:
    image: registry/vaultwarden:1
    network: slirp4netns
  security:
    network_policy: isolated
"#;
        let m = AppManifest::parse(yaml).expect("manifest must parse");
        let s = QuadletUnit::from_manifest(&m, "vaultwarden").render();

        assert!(s.contains("Network=slirp4netns"));
        assert!(!s.contains("NetworkAlias="));
        assert!(!s.contains("--network-alias"));
    }

    #[test]
    fn npm_network_preserves_same_node_upstreams_without_aliases() {
        let m = AppManifest::parse(include_str!(
            "../../../../apps/nginx-proxy-manager/manifest.yml"
        ))
        .unwrap();
        let rendered = QuadletUnit::from_manifest(&m, "nginx-proxy-manager").render();
        assert_eq!(
            rendered
                .lines()
                .filter(|line| line.starts_with("Network="))
                .collect::<Vec<_>>(),
            vec!["Network=slirp4netns:allow_host_loopback=true,cidr=169.254.1.0/24"]
        );
        assert!(!rendered.contains("NetworkAlias="));
        assert!(!rendered.contains("--network-alias"));
    }

    #[test]
    fn from_manifest_pasta_omits_network_alias() {
        let yaml = r#"
app:
  id: nextcloud
  name: Nextcloud
  version: 1.0.0
  container:
    image: registry/nextcloud:1
    network: pasta
  security:
    network_policy: isolated
"#;
        let m = AppManifest::parse(yaml).expect("manifest must parse");
        let s = QuadletUnit::from_manifest(&m, "nextcloud").render();

        assert!(s.contains("Network=pasta"));
        assert!(!s.contains("NetworkAlias="));
        assert!(!s.contains("--network-alias"));
    }

    #[test]
    fn from_manifest_preserves_grafana_data_uid_and_volume_shape() {
        let yaml = r#"
app:
  id: grafana
  name: Grafana
  version: 10.2.0
  container:
    image: grafana/grafana:10.2.0
    data_uid: "472:472"
  volumes:
    - type: bind
      source: /var/lib/archipelago/grafana
      target: /var/lib/grafana
      options: [rw]
  resources:
    memory_limit: 1g
"#;
        let m = AppManifest::parse(yaml).unwrap();
        assert_eq!(m.app.container.data_uid.as_deref(), Some("472:472"));

        let u = QuadletUnit::from_manifest(&m, "grafana");
        assert_eq!(u.memory_mb, Some(1024));
        assert_eq!(u.bind_mounts.len(), 1);
        assert_eq!(
            u.bind_mounts[0].host,
            PathBuf::from("/var/lib/archipelago/grafana")
        );
        assert_eq!(
            u.bind_mounts[0].container,
            PathBuf::from("/var/lib/grafana")
        );
        assert!(!u.bind_mounts[0].read_only);
    }

    #[test]
    fn from_manifest_marks_ro_volumes_read_only() {
        let yaml = r#"
app:
  id: x
  name: X
  version: 1.0.0
  container:
    image: x:latest
  volumes:
    - type: bind
      source: /var/lib/archipelago/x-conf
      target: /etc/conf
      options: ["ro"]
"#;
        let m = AppManifest::parse(yaml).unwrap();
        let u = QuadletUnit::from_manifest(&m, "x");
        assert_eq!(u.bind_mounts.len(), 1);
        assert!(u.bind_mounts[0].read_only);
    }

    #[test]
    fn from_manifest_preserves_tmpfs_separately_from_bind_volumes() {
        let yaml = r#"
app:
  id: x
  name: X
  version: 1.0.0
  container:
    image: x:latest
  volumes:
    - type: tmpfs
      target: /tmp
      tmpfs_options: "rw,size=64m"
    - type: bind
      source: /var/lib/archipelago/x
      target: /data
      options: []
"#;
        let m = AppManifest::parse(yaml).unwrap();
        let u = QuadletUnit::from_manifest(&m, "x");
        // tmpfs is not a bind mount, but must survive into Podman's argv.
        assert!(u.render().contains("PodmanArgs=--tmpfs=/tmp:rw,size=64m\n"));
        assert_eq!(u.bind_mounts.len(), 1);
        assert_eq!(
            u.bind_mounts[0].host,
            PathBuf::from("/var/lib/archipelago/x")
        );
    }

    #[test]
    fn resource_limits_and_tmpfs_changes_require_guarded_runtime_migration() {
        let before = "[Container]\nImage=localhost/test:latest\n";
        for args in [
            "PodmanArgs=--memory=256m\n",
            "PodmanArgs=--cpus=2\n",
            "PodmanArgs=--tmpfs=/tmp:rw,size=32m\n",
            "PodmanArgs=\"--tmpfs=/scratch space:rw,size=32m\"\n",
        ] {
            let after = format!("{before}{args}");
            assert!(resource_limits_and_tmpfs_changed(before, &after));
            assert!(resource_limits_and_tmpfs_changed(&after, before));
            assert!(!resource_limits_and_tmpfs_changed(&after, &after));
        }
        assert!(resource_limits_and_tmpfs_changed(
            "PodmanArgs=--cpus=2\n",
            "PodmanArgs=--cpus=4\n"
        ));
        assert!(resource_limits_and_tmpfs_changed(
            "PodmanArgs=--memory=256m\nPodmanArgs=--tmpfs=/tmp:rw,size=32m\n",
            "PodmanArgs=--memory=512m\nPodmanArgs=--tmpfs=/tmp:rw,size=16m\n",
        ));
        assert!(!resource_limits_and_tmpfs_changed(
            before,
            &format!("{before}StopTimeout=600\nDescription=metadata\n")
        ));
    }

    #[tokio::test]
    async fn installed_legacy_resources_preserve_unit_bytes_and_restart_tracking() {
        use sha2::{Digest, Sha256};
        for (name, memory) in [("bitcoin-knots", "8Gi"), ("lnd", "1Gi"), ("gitea", "256Mi")] {
            let manifest = AppManifest::parse(&format!(
                "app:\n  id: {name}\n  name: Existing\n  version: 1.0.0\n  container:\n    image: localhost/pinned@sha256:{}\n  resources:\n    memory_limit: {memory}\n  volumes:\n    - type: tmpfs\n      target: /tmp\n      tmpfs_options: rw,size=16m\n", "a".repeat(64)
            )).unwrap();
            let requested = QuadletUnit::from_manifest(&manifest, name);
            assert!(requested.memory_mb.is_some());
            let mut legacy = requested.clone();
            legacy.memory_mb = None;
            legacy
                .extra_podman_args
                .retain(|arg| !arg.starts_with("--tmpfs="));
            let dir = tempfile::tempdir().unwrap();
            write_if_changed(&legacy, dir.path()).await.unwrap();
            let path = dir.path().join(legacy.unit_filename());
            let before = fs::read(&path).await.unwrap();
            // Repeated manager startups must retain the original recipe bytes.
            for _ in 0..3 {
                let mut passive = requested.clone();
                passive.adopt_legacy_resource_omissions(std::str::from_utf8(&before).unwrap());
                assert!(!resource_limits_and_tmpfs_changed(
                    std::str::from_utf8(&before).unwrap(),
                    &passive.render()
                ));
                assert!(!write_if_changed(&passive, dir.path()).await.unwrap());
                assert!(!RestartObligation::prepare(&path, false)
                    .await
                    .unwrap()
                    .is_pending());
                assert_eq!(
                    Sha256::digest(&before),
                    Sha256::digest(fs::read(&path).await.unwrap())
                );
            }
            // An explicit update still applies both supported resource fields.
            assert!(write_if_changed(&requested, dir.path()).await.unwrap());
            assert!(resource_limits_and_tmpfs_changed(
                std::str::from_utf8(&before).unwrap(),
                &requested.render()
            ));
            let mut subsequent = requested.clone();
            subsequent.memory_mb = Some(16384);
            subsequent.adopt_legacy_resource_omissions(&requested.render());
            assert_eq!(subsequent.memory_mb, Some(16384));
            assert!(resource_limits_and_tmpfs_changed(
                &requested.render(),
                &subsequent.render()
            ));
            let mut repair = legacy.clone();
            repair
                .ports
                .push((8080, 80, "tcp".into(), "127.0.0.1".into()));
            repair.adopt_legacy_resource_omissions(&legacy.render());
            assert!(publish_ports_changed(&legacy.render(), &repair.render()));
        }
    }

    #[test]
    fn installed_legacy_quadlet_actual_service_generation() {
        let generator = Path::new("/usr/lib/systemd/system-generators/podman-system-generator");
        assert!(
            generator.exists(),
            "installed-like qualification requires the actual Quadlet generator"
        );
        let manifest = AppManifest::parse(
            r#"
app:
  id: legacy-reconcile-fixture
  name: Installed legacy fixture
  version: 1.0.0
  container:
    image: localhost/reconcile-sleeper:1
    network: none
    entrypoint: ["/usr/bin/sleep"]
    custom_args: ["infinity"]
  resources:
    memory_limit: 128Mi
  volumes:
    - type: tmpfs
      target: /scratch
      tmpfs_options: rw,size=16m
"#,
        )
        .unwrap();
        let mut requested = QuadletUnit::from_manifest(&manifest, "legacy-reconcile-fixture");
        // The disposable fixture has no network namespace peers to alias.
        requested.network_aliases.clear();
        let mut legacy = requested.clone();
        legacy.memory_mb = None;
        legacy
            .extra_podman_args
            .retain(|arg| !arg.starts_with("--tmpfs="));
        let mut adopted = requested.clone();
        adopted.adopt_legacy_resource_omissions(&legacy.render());
        assert_eq!(legacy.render(), adopted.render());
        let mut resource_changed = requested.clone();
        resource_changed.memory_mb = Some(192);
        resource_changed.adopt_legacy_resource_omissions(&requested.render());
        let dir = tempdir().unwrap();
        let generate = |unit: &QuadletUnit| {
            std::fs::write(dir.path().join(unit.unit_filename()), unit.render()).unwrap();
            let output = std::process::Command::new(generator)
                .args(["--user", "--dryrun"])
                .env("QUADLET_UNIT_DIRS", dir.path())
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            String::from_utf8(output.stdout).unwrap()
        };
        let old_service = generate(&legacy);
        let adopted_service = generate(&adopted);
        // Quadlet's Go implementation iterates some option maps in random
        // order. Compare the service directives exactly and the known fixture
        // argv semantically, excluding diagnostic stderr (which contains PID).
        let canonical = |service: &str| {
            let mut lines = Vec::new();
            for line in service.lines() {
                if let Some(exec) = line.strip_prefix("ExecStart=") {
                    assert!(exec.contains("--entrypoint /usr/bin/sleep"));
                    assert!(exec.contains("--pull never"));
                    assert!(exec.ends_with("localhost/reconcile-sleeper:1 infinity"));
                    let mut tokens: Vec<_> = exec.split_whitespace().collect();
                    tokens.sort();
                    lines.push(tokens.join(" "));
                } else {
                    lines.push(line.to_string());
                }
            }
            assert!(service.contains("ExecStart="));
            lines
        };
        assert_eq!(canonical(&old_service), canonical(&adopted_service));
        assert!(!old_service.contains("--memory="));
        assert!(!old_service.contains("--tmpfs="));
        let updated_service = generate(&requested);
        assert!(updated_service.contains("--memory=128m"));
        assert!(updated_service.contains("--tmpfs=/scratch:rw,size=16m"));
        assert!(updated_service.contains("/usr/bin/sleep"));
        assert!(updated_service.contains(" infinity"));
        assert!(generate(&resource_changed).contains("--memory=192m"));
        // The disposable runtime consumes these exact Rust-rendered recipes;
        // no hand-written approximation is used for its lifecycle qualification.
        println!(
            "QUADLET_RUNTIME_FIXTURE:{}",
            serde_json::json!({
                "legacy": legacy.render(), "adopted": adopted.render(),
                "requested": requested.render(), "resource_changed": resource_changed.render(),
            })
        );
    }

    #[test]
    fn tmpfs_preserves_defaults_multiple_mounts_and_readonly_policy() {
        let mut m = AppManifest::parse(
            r#"
app:
  id: scratch-test
  name: Scratch
  version: 1.0.0
  container:
    image: localhost/test:latest
  volumes:
    - type: tmpfs
      target: /tmp
    - type: tmpfs
      target: /run/scratch
      tmpfs_options: ' rw, noexec, nosuid, size=32m, mode=1777 '
    - type: tmpfs
      target: /empty-options
      tmpfs_options: ' , '
"#,
        )
        .unwrap();
        for readonly in [false, true] {
            m.app.security.readonly_root = readonly;
            let u = QuadletUnit::from_manifest(&m, "scratch-test");
            let body = u.render();
            assert!(u.bind_mounts.is_empty());
            assert_eq!(u.extra_podman_args.len(), 3);
            assert!(body.contains("PodmanArgs=--tmpfs=/tmp\n"));
            assert!(body
                .contains("PodmanArgs=--tmpfs=/run/scratch:rw,noexec,nosuid,size=32m,mode=1777\n"));
            assert!(body.contains("PodmanArgs=--tmpfs=/empty-options\n"));
            assert_eq!(body.contains("ReadOnly=true"), readonly);
            assert_eq!(body, u.render());
        }
    }

    #[test]
    fn tmpfs_argv_quotes_spaces_and_literal_systemd_expansions() {
        let m = AppManifest::parse(
            r#"
app:
  id: scratch-test
  name: Scratch
  version: 1.0.0
  container:
    image: localhost/test:latest
  volumes:
    - type: tmpfs
      target: '/scratch %s $PATH --privileged'
      tmpfs_options: rw,size=16m
"#,
        )
        .unwrap();
        let body = QuadletUnit::from_manifest(&m, "scratch-test").render();
        assert!(
            body.contains("PodmanArgs=\"--tmpfs=/scratch %%s $$PATH --privileged:rw,size=16m\"\n")
        );
    }

    #[test]
    fn actual_quadlet_generator_preserves_tmpfs_when_available() {
        let generator = Path::new("/usr/lib/systemd/system-generators/podman-system-generator");
        if !generator.exists() {
            eprintln!("Quadlet generator unavailable; runtime translation NOT_RUN");
            return;
        }
        let m = AppManifest::parse(
            r#"
app:
  id: scratch-test
  name: Scratch
  version: 1.0.0
  container:
    image: localhost/test:latest
  security:
    readonly_root: true
  resources:
    memory_limit: 256Mi
  volumes:
    - type: tmpfs
      target: /tmp
      tmpfs_options: rw,noexec,nosuid,size=32m,mode=1777
"#,
        )
        .unwrap();
        let unit = QuadletUnit::from_manifest(&m, "scratch-test");
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join(unit.unit_filename()), unit.render()).unwrap();
        let output = std::process::Command::new(generator)
            .args(["--user", "--dryrun"])
            .env("QUADLET_UNIT_DIRS", dir.path())
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let generated = String::from_utf8_lossy(&output.stdout).to_string()
            + &String::from_utf8_lossy(&output.stderr);
        let start = generated
            .lines()
            .find(|l| l.starts_with("ExecStart="))
            .unwrap();
        assert!(
            start.contains("--tmpfs=/tmp:rw,noexec,nosuid,size=32m,mode=1777"),
            "{start}"
        );
        assert!(start.contains("--memory=256m"), "{start}");
        assert!(start.contains("--read-only"), "{start}");
        assert!(
            !start.contains("--volume"),
            "scratch must not bind host data: {start}"
        );
    }

    #[test]
    fn render_emits_health_directives_when_set() {
        let mut u = QuadletUnit::default();
        u.name = "lnd".into();
        u.image = "x:1".into();
        u.health = Some(HealthSpec {
            cmd: "probe-ready".into(),
            interval: "30s".into(),
            timeout: "5s".into(),
            retries: 3,
        });
        let s = u.render();
        assert!(s.contains("HealthCmd=probe-ready"));
        assert!(s.contains("HealthInterval=30s"));
        assert!(s.contains("HealthTimeout=5s"));
        assert!(s.contains("HealthRetries=3"));
        assert!(!s.contains("Notify=healthy"));
        assert!(!s.contains("TimeoutStartSec=600"));
        assert!(s.contains("TimeoutStartSec=0"));
    }

    #[test]
    fn render_skips_health_directives_when_absent() {
        // No health spec → no Notify=healthy and no HealthCmd. TimeoutStartSec=0
        // is a service-level baseline so dependency-waiting apps are not killed
        // by systemd before their app daemon binds.
        let s = sample_unit().render();
        assert!(!s.contains("HealthCmd="));
        assert!(!s.contains("Notify=healthy"));
        assert!(!s.contains("HealthRetries="));
        assert!(s.contains("TimeoutStartSec=0"));
        assert!(!s.contains("TimeoutStartSec=600"));
    }

    #[test]
    fn translate_health_check_handles_each_supported_type() {
        use archipelago_container::HealthCheck;
        let tcp = HealthCheck {
            container_command: None,
            check_type: "tcp".into(),
            endpoint: Some("localhost:10009".into()),
            path: None,
            interval: "30s".into(),
            timeout: "5s".into(),
            retries: 3,
        };
        assert!(translate_health_check(&tcp).is_none());

        let http = HealthCheck {
            container_command: None,
            check_type: "http".into(),
            endpoint: Some("localhost:8080".into()),
            path: Some("/health".into()),
            interval: "10s".into(),
            timeout: "3s".into(),
            retries: 5,
        };
        let h = translate_health_check(&http).expect("http must translate");
        assert_eq!(
            h.cmd,
            "if command -v wget >/dev/null 2>&1; then wget -q -T 3 -O /dev/null http://localhost:8080/health; elif command -v curl >/dev/null 2>&1; then curl -fsS -m 3 http://localhost:8080/health; elif command -v bash >/dev/null 2>&1; then bash -c 'exec 3<>/dev/tcp/localhost/8080'; else exit 0; fi"
        );

        // The /dev/tcp fallback must target the URL's host:port, with
        // scheme-default ports when the authority carries none.
        assert_eq!(
            health_url_host_port("http://localhost:8080/health"),
            ("localhost".to_string(), 8080)
        );
        assert_eq!(
            health_url_host_port("http://127.0.0.1/"),
            ("127.0.0.1".to_string(), 80)
        );
        assert_eq!(
            health_url_host_port("https://localhost/status"),
            ("localhost".to_string(), 443)
        );

        let cmdck = HealthCheck {
            container_command: None,
            check_type: "cmd".into(),
            endpoint: Some("/usr/local/bin/probe.sh".into()),
            path: None,
            interval: "60s".into(),
            timeout: "15s".into(),
            retries: 2,
        };
        let h = translate_health_check(&cmdck).expect("cmd must translate");
        assert_eq!(h.cmd, "/usr/local/bin/probe.sh");

        // Unknown type → None rather than emit a broken HealthCmd.
        let bad = HealthCheck {
            container_command: None,
            check_type: "exec".into(),
            endpoint: Some("foo".into()),
            path: None,
            interval: "30s".into(),
            timeout: "5s".into(),
            retries: 3,
        };
        assert!(translate_health_check(&bad).is_none());

        // TCP is skipped entirely for Quadlet units.
        let badtcp = HealthCheck {
            container_command: None,
            check_type: "tcp".into(),
            endpoint: Some("hostonly".into()),
            path: None,
            interval: "30s".into(),
            timeout: "5s".into(),
            retries: 3,
        };
        assert!(translate_health_check(&badtcp).is_none());
    }

    #[test]
    fn translate_health_check_http_does_not_double_prefix_scheme() {
        // Regression: on .228 2026-05-02 we shipped HealthCmds reading
        // `curl -fsS -m 5 http://http://localhost:8175/` because manifests
        // in the wild carry the scheme inside the endpoint string. Every
        // probe failed and the unit looped. Now we accept either form.
        use archipelago_container::HealthCheck;
        let with_scheme = HealthCheck {
            container_command: None,
            check_type: "http".into(),
            endpoint: Some("http://localhost:8175".into()),
            path: Some("/".into()),
            interval: "30s".into(),
            timeout: "5s".into(),
            retries: 3,
        };
        let h = translate_health_check(&with_scheme).expect("with-scheme must translate");
        assert!(h.cmd.contains("http://localhost:8175/"));
        assert!(!h.cmd.contains("http://http://"), "got: {}", h.cmd);

        let with_https = HealthCheck {
            container_command: None,
            check_type: "http".into(),
            endpoint: Some("https://example.local/health".into()),
            path: None,
            interval: "30s".into(),
            timeout: "5s".into(),
            retries: 3,
        };
        let h = translate_health_check(&with_https).expect("https must translate");
        // Endpoint already has /health → don't append the default "/".
        assert!(h.cmd.contains("https://example.local/health"));
    }

    #[test]
    fn translate_health_check_http_uses_manifest_timeout_for_helpers() {
        use archipelago_container::HealthCheck;
        let http = HealthCheck {
            container_command: None,
            check_type: "http".into(),
            endpoint: Some("localhost:3000".into()),
            path: Some("/api/health".into()),
            interval: "30s".into(),
            timeout: "30s".into(),
            retries: 5,
        };

        let h = translate_health_check(&http).expect("http must translate");
        assert!(h.cmd.contains("wget -q -T 30 "), "got: {}", h.cmd);
        assert!(h.cmd.contains("curl -fsS -m 30 "), "got: {}", h.cmd);
        assert_eq!(h.timeout, "30s");
        assert_eq!(h.retries, 5);
    }

    #[test]
    fn translate_health_check_podsteadr_uses_native_command_with_rootless_timeout() {
        let m =
            AppManifest::parse(include_str!("../../../../apps/podsteadr/manifest.yml")).unwrap();
        let check = m.app.health_check.as_ref().unwrap();
        assert_eq!(check.check_type, "http");
        assert_eq!(check.path.as_deref(), Some("/api/health"));
        let command = check.container_command.as_ref().unwrap();
        for dockerfile in [
            include_str!("../../../../docker/podsteadr/Dockerfile"),
            include_str!("../../../../apps/podsteadr/Dockerfile"),
        ] {
            let health = dockerfile
                .lines()
                .find(|line| line.starts_with("HEALTHCHECK "))
                .unwrap();
            assert_eq!(health.split_once(" CMD ").unwrap().1, command);
        }
        let rendered = QuadletUnit::from_manifest(&m, "podsteadr-app").render();
        assert!(rendered
            .lines()
            .any(|l| l == format!("HealthCmd={command}")));
        assert!(rendered.lines().any(|l| l == "HealthTimeout=150s"));
        assert!(rendered.lines().any(|l| l == "HealthInterval=30s"));
        assert!(rendered.lines().any(|l| l == "HealthRetries=3"));

        let mut invalid = m.clone();
        invalid.app.health_check.as_mut().unwrap().container_command = Some("probe\nother".into());
        assert!(invalid.validate().is_err());
    }

    #[test]
    fn from_manifest_picks_up_health_check() {
        let yaml = r#"
app:
  id: lnd
  name: LND
  version: 1.0.0
  container:
    image: x:1
  health_check:
    type: tcp
    endpoint: localhost:10009
    interval: 15s
    timeout: 4s
    retries: 5
"#;
        let m = AppManifest::parse(yaml).unwrap();
        let u = QuadletUnit::from_manifest(&m, "lnd");
        assert!(u.health.is_none());
        assert!(!u.render().contains("Notify=healthy"));
    }

    #[test]
    fn publish_ports_changed_detects_port_binding_drift() {
        let old = "[Container]\nPublishPort=9735:9735/tcp\nPublishPort=8080:8080/tcp\n";
        let new = "[Container]\nPublishPort=9735:9735/tcp\nPublishPort=18080:8080/tcp\n";
        assert!(publish_ports_changed(old, new));
        assert!(!publish_ports_changed(new, new));
    }

    #[test]
    fn from_manifest_appends_manifest_network_aliases_for_bridge() {
        let yaml = r#"
app:
  id: indeedhub-api
  name: IndeedHub API
  version: 1.0.0
  container:
    image: registry/indeedhub-api:1.0.0
    network: indeedhub-net
    network_aliases: [api]
  security:
    capabilities: []
    network_policy: isolated
"#;
        let m = AppManifest::parse(yaml).expect("manifest must parse");
        let u = QuadletUnit::from_manifest(&m, "indeedhub-api");
        assert!(matches!(u.network, NetworkMode::Bridge(ref n) if n == "indeedhub-net"));
        // Own name first, then the baked-in short alias the frontend nginx uses.
        assert_eq!(u.network_aliases, vec!["indeedhub-api", "api"]);
        let s = u.render();
        assert!(s.contains("NetworkAlias=api"));
        assert!(s.contains("PodmanArgs=--network-alias=api"));
    }

    #[test]
    fn network_aliases_changed_detects_service_discovery_drift() {
        let old = "[Container]\nNetwork=archy-net\n";
        let new = "[Container]\nNetwork=archy-net\nNetworkAlias=bitcoin-knots\n";
        assert!(network_aliases_changed(old, new));
        assert!(!network_aliases_changed(new, new));
    }

    #[tokio::test]
    async fn redundant_portainer_override_is_backed_up_and_retired_even_when_base_matches() {
        let dir = tempfile::tempdir().unwrap();
        let manifest =
            AppManifest::parse(include_str!("../../../../apps/portainer/manifest.yml")).unwrap();
        let unit = QuadletUnit::from_manifest(&manifest, "portainer");
        assert!(write_if_changed(&unit, dir.path()).await.unwrap());
        let path = dir
            .path()
            .join("portainer.container.d/archy-same-node-network.conf");
        fs::create_dir_all(path.parent().unwrap()).await.unwrap();
        let old = "[Container]\nNetwork=slirp4netns\n";
        fs::write(&path, old).await.unwrap();
        assert!(redundant_managed_network_override(&unit, dir.path())
            .await
            .unwrap()
            .is_some());
        assert!(write_if_changed(&unit, dir.path()).await.unwrap());
        assert!(!path.exists());
        assert_eq!(
            fs::read_to_string(path.with_extension("conf.retired"))
                .await
                .unwrap(),
            old
        );
        assert!(!write_if_changed(&unit, dir.path()).await.unwrap());
        assert_eq!(
            fs::read_to_string(dir.path().join("portainer.container"))
                .await
                .unwrap()
                .matches("Network=slirp4netns")
                .count(),
            1
        );
    }

    #[tokio::test]
    async fn network_override_migration_preserves_operator_customizations_and_failed_backups() {
        let dir = tempfile::tempdir().unwrap();
        let manifest =
            AppManifest::parse(include_str!("../../../../apps/portainer/manifest.yml")).unwrap();
        let mut unit = QuadletUnit::from_manifest(&manifest, "portainer");
        let path = dir
            .path()
            .join("portainer.container.d/archy-same-node-network.conf");
        fs::create_dir_all(path.parent().unwrap()).await.unwrap();
        for custom in [
            "[Container]\nNetwork=custom-net\n",
            "[Container]\nNetwork=slirp4netns\nEnvironment=OPERATOR_SETTING=1\n",
        ] {
            fs::write(&path, custom).await.unwrap();
            assert!(redundant_managed_network_override(&unit, dir.path())
                .await
                .unwrap()
                .is_none());
            write_if_changed(&unit, dir.path()).await.unwrap();
            assert_eq!(fs::read_to_string(&path).await.unwrap(), custom);
        }
        fs::write(&path, "[Container]\nNetwork=slirp4netns\n")
            .await
            .unwrap();
        unit.network = NetworkMode::Pasta;
        assert!(redundant_managed_network_override(&unit, dir.path())
            .await
            .unwrap()
            .is_none());
        unit.network = NetworkMode::Slirp4netns;
        fs::write(path.with_extension("conf.retired"), "different backup")
            .await
            .unwrap();
        assert!(write_if_changed(&unit, dir.path()).await.is_err());
        assert!(path.exists(), "failure must preserve the active override");
    }

    #[tokio::test]
    async fn failed_runtime_change_remains_pending_when_unit_already_matches() {
        let dir = tempfile::tempdir().unwrap();
        let unit = dir.path().join("portainer.container");
        tokio::fs::write(&unit, "[Container]\n").await.unwrap();
        let pending = RestartObligation::prepare(&unit, true).await.unwrap();
        assert!(pending.is_pending());
        tokio::fs::write(&unit, "[Container]\nNetwork=slirp4netns\n")
            .await
            .unwrap();
        // Simulate systemctl failure or daemon interruption after unit rewrite.
        drop(pending);
        let retry = RestartObligation::prepare(&unit, false).await.unwrap();
        assert!(
            retry.is_pending(),
            "matching unit must not discard failed restart"
        );
        retry.complete().await.unwrap();
        assert!(!RestartObligation::prepare(&unit, false)
            .await
            .unwrap()
            .is_pending());
    }

    #[tokio::test]
    async fn pending_runtime_change_errors_are_not_reported_as_success() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("missing/app.container");
        assert!(RestartObligation::prepare(&missing, true).await.is_err());
        let unit = dir.path().join("app.container");
        let pending = RestartObligation::prepare(&unit, true).await.unwrap();
        tokio::fs::remove_file(unit.with_extension("restart-pending"))
            .await
            .unwrap();
        assert!(pending.complete().await.is_err());
    }

    #[test]
    fn gitea_ssh_sandbox_capability_is_applied_as_a_runtime_change() {
        let manifest =
            AppManifest::parse(include_str!("../../../../apps/gitea/manifest.yml")).unwrap();
        manifest.validate().unwrap();
        let new = QuadletUnit::from_manifest(&manifest, "gitea").render();
        assert!(new.contains("AddCapability=SYS_CHROOT\n"));
        let old = new.replace("AddCapability=SYS_CHROOT\n", "");
        assert!(security_changed(&old, &new));
        assert!(!security_changed(&new, &new));
        assert!(!security_changed(
            "AddCapability=CHOWN\nAddCapability=SETUID\n",
            "AddCapability=SETUID\nAddCapability=CHOWN\n"
        ));
    }

    #[test]
    fn network_aliases_changed_detects_network_mode_drift() {
        let old = "[Container]\nNetwork=slirp4netns\n";
        let new = "[Container]\n";
        assert!(network_aliases_changed(old, new));
        assert!(!network_aliases_changed(new, new));
    }

    #[test]
    fn shell_join_escapes_dollars_for_container_runtime_expansion() {
        let rendered = shell_join(&["sh".into(), "-lc".into(), "echo ${BITCOIN_RPC_PASS}".into()]);
        assert!(rendered.contains("$${BITCOIN_RPC_PASS}"));
    }

    #[test]
    fn exec_changed_detects_command_drift() {
        let old = "[Container]\nExec=sh -lc \"echo ${BITCOIN_RPC_PASS}\"\n";
        let new = "[Container]\nExec=sh -lc \"echo $${BITCOIN_RPC_PASS}\"\n";
        assert!(exec_changed(old, new));
        assert!(!exec_changed(new, new));
    }

    #[test]
    fn health_cmd_changed_detects_probe_drift() {
        let old = "[Container]\nHealthCmd=curl -fsS http://localhost:8080/\n";
        let new = "[Container]\nHealthCmd=if command -v wget >/dev/null 2>&1; then wget -q -T 5 -O /dev/null http://localhost:8080/; elif command -v curl >/dev/null 2>&1; then curl -fsS -m 5 http://localhost:8080/; else exit 0; fi\n";
        assert!(health_cmd_changed(old, new));
        assert!(!health_cmd_changed(new, new));
    }

    #[test]
    fn health_cmd_changed_detects_probe_timing_drift() {
        let old = "[Container]\nHealthCmd=curl -fsS http://localhost:8080/\nHealthTimeout=5s\nHealthRetries=3\n";
        let new = "[Container]\nHealthCmd=curl -fsS http://localhost:8080/\nHealthTimeout=30s\nHealthRetries=5\n";
        assert!(health_cmd_changed(old, new));
        assert!(!health_cmd_changed(new, new));
    }

    #[test]
    fn from_manifest_renders_to_a_systemd_unit() {
        // End-to-end: parse a real-shape manifest, build the unit, render
        // the bytes, and assert the unit body contains the directives a
        // human would write by hand.
        let yaml = r#"
app:
  id: lnd
  name: LND
  version: 1.0.0
  container:
    image: registry/lnd:latest
    network: archy-net
  ports:
    - host: 10009
      container: 10009
      protocol: tcp
  volumes:
    - type: bind
      source: /var/lib/archipelago/lnd
      target: /root/.lnd
      options: []
  environment:
    - LND_NETWORK=mainnet
  resources:
    memory_limit: 1g
  security:
    capabilities: []
    network_policy: isolated
"#;
        let m = AppManifest::parse(yaml).unwrap();
        let body = QuadletUnit::from_manifest(&m, "lnd").render();
        assert!(body.contains("ContainerName=lnd"));
        assert!(body.contains("Image=registry/lnd:latest"));
        assert!(body.contains("Network=archy-net"));
        assert!(body.contains("NetworkAlias=lnd"));
        assert!(body.contains("PodmanArgs=--network-alias=lnd"));
        assert!(body.contains("PublishPort=0.0.0.0:10009:10009/tcp"));
        assert!(body.contains("Volume=/var/lib/archipelago/lnd:/root/.lnd:Z"));
        assert!(body.contains("Environment=LND_NETWORK=mainnet"));
        assert!(body.contains("PodmanArgs=--memory=1024m"));
        assert!(body.contains("AddHost=host.archipelago:10.89.0.1"));
        assert!(body.contains("DropCapability=ALL"));
        assert!(body.contains("NoNewPrivileges=true"));
        // A rendered backend unit must never carry on-failure again: paired
        // with quadlet's `--rm` it deletes a cleanly-stopped app and leaves it
        // deleted.
        assert!(body.contains("Restart=always"));
        assert!(!body.contains("Restart=on-failure"));
    }
}
