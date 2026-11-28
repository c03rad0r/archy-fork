//! Confinement declarations shared by direct and Quadlet creation paths.
//! Profile installation is an administrator/image-build operation. The manager
//! never loads host policy, and a missing/unsupported profile must fail creation.
use crate::manifest::SecurityPolicy;
use anyhow::{ensure, Result};

pub const DEFAULT_SECCOMP_PROFILE: &str = "/usr/share/containers/seccomp.json";

pub fn validate_profiles(policy: &SecurityPolicy) -> Result<()> {
    if let Some(profile) = policy.apparmor_profile.as_deref() {
        ensure!(
            !profile.is_empty() && profile.len() <= 128 && profile != "unconfined"
                && profile.bytes().all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b)),
            "AppArmor profile must be a provisioned profile name; disabling confinement is not allowed"
        );
    }
    if let Some(profile) = policy.seccomp_profile.as_deref() {
        ensure!(
            profile == "default"
                || (profile.starts_with("/etc/archipelago/seccomp/")
                    && profile.ends_with(".json")
                    && profile.len() <= 256
                    && !profile.contains("..")
                    && profile
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"/_.-".contains(&b))
                    && profile
                        .trim_start_matches("/etc/archipelago/seccomp/")
                        .split('/')
                        .all(|part| !part.is_empty())),
            "Seccomp profile must be default or a provisioned /etc/archipelago/seccomp/*.json path"
        );
    }
    Ok(())
}

pub(crate) fn require_podman_apparmor(profile: &str, capability: &[u8]) -> Result<()> {
    match std::str::from_utf8(capability).map(str::trim) {
        Ok("true") => Ok(()),
        Ok("false") => anyhow::bail!("This app requires the AppArmor profile '{profile}'. The node's Podman runtime cannot enforce AppArmor. Use a runtime with AppArmor support and the required profile loaded."),
        _ => anyhow::bail!("Could not verify this Podman runtime's AppArmor support"),
    }
}

pub fn seccomp_profile_path(policy: &SecurityPolicy) -> &str {
    match policy.seccomp_profile.as_deref() {
        None | Some("default") => DEFAULT_SECCOMP_PROFILE,
        Some(path) => path,
    }
}

pub fn docker_security_args(policy: &SecurityPolicy) -> Result<Vec<String>> {
    validate_profiles(policy)?;
    let mut args = Vec::new();
    if let Some(uid) = policy.user {
        args.extend(["--user".into(), uid.to_string()]);
    }
    if policy.no_new_privileges {
        args.extend(["--security-opt".into(), "no-new-privileges=true".into()]);
    }
    if let Some(profile) = &policy.apparmor_profile {
        // Unlike custom profiles, docker-default is supplied by Docker itself.
        let profile = if profile == "default" {
            "docker-default"
        } else {
            profile
        };
        args.extend(["--security-opt".into(), format!("apparmor={profile}")]);
    }
    let profile = match policy.seccomp_profile.as_deref() {
        None | Some("default") => "builtin",
        Some(path) => path,
    };
    args.extend(["--security-opt".into(), format!("seccomp={profile}")]);
    Ok(args)
}

pub fn podman_security_fields(policy: &SecurityPolicy) -> Result<serde_json::Value> {
    validate_profiles(policy)?;
    let mut value = serde_json::json!({
        "privileged": false,
        "no_new_privileges": policy.no_new_privileges,
        "seccomp_policy": "default",
        "seccomp_profile_path": seccomp_profile_path(policy),
    });
    if let Some(uid) = policy.user {
        value["user"] = uid.to_string().into();
    }
    if let Some(profile) = &policy.apparmor_profile {
        value["apparmor_profile"] = profile.clone().into();
    }
    Ok(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn podman_apparmor_preflight_keeps_required_profiles_fail_closed() {
        for profile in ["default", "archipelago-app"] {
            assert!(require_podman_apparmor(profile, b"true\n").is_ok());
            let unsupported = require_podman_apparmor(profile, b"false\n").unwrap_err();
            assert!(unsupported.to_string().contains(profile));
            assert!(unsupported.to_string().contains("cannot enforce AppArmor"));
            assert!(require_podman_apparmor(profile, b"").is_err());
            assert!(require_podman_apparmor(profile, b"unknown").is_err());
        }
    }

    #[test]
    fn confinement_is_preserved_for_both_runtimes() {
        let policy: SecurityPolicy = serde_json::from_value(serde_json::json!({
            "apparmor_profile":"archipelago-example", "seccomp_profile":"/etc/archipelago/seccomp/example.json",
            "no_new_privileges":true, "user":977,
        })).unwrap();
        let podman = podman_security_fields(&policy).unwrap();
        assert_eq!(podman["apparmor_profile"], "archipelago-example");
        assert_eq!(
            podman["seccomp_profile_path"],
            "/etc/archipelago/seccomp/example.json"
        );
        assert_eq!(podman["privileged"], false);
        assert_eq!(podman["user"], "977");
        assert_eq!(podman["no_new_privileges"], true);
        let docker = docker_security_args(&policy).unwrap();
        assert!(docker.windows(2).any(|pair| pair == ["--user", "977"]));
        for required in [
            "apparmor=archipelago-example",
            "seccomp=/etc/archipelago/seccomp/example.json",
            "no-new-privileges=true",
        ] {
            assert!(docker.iter().any(|arg| arg == required));
        }
    }

    #[test]
    fn default_seccomp_is_explicit_and_disabling_or_injection_is_rejected() {
        let mut policy: SecurityPolicy = serde_json::from_str("{}").unwrap();
        assert_eq!(
            podman_security_fields(&policy).unwrap()["seccomp_profile_path"],
            DEFAULT_SECCOMP_PROFILE
        );
        assert!(docker_security_args(&policy)
            .unwrap()
            .contains(&"seccomp=builtin".to_owned()));
        for invalid in [
            "",
            "unconfined",
            "default\\nPrivileged=true",
            "../../unsafe",
            "profile,unconfined",
        ] {
            policy.apparmor_profile = Some(invalid.into());
            assert!(podman_security_fields(&policy).is_err());
            assert!(docker_security_args(&policy).is_err());
        }
        policy.apparmor_profile = None;
        for invalid in [
            "",
            "unconfined",
            "/tmp/profile.json",
            "/etc/archipelago/seccomp/../unsafe.json",
            "/etc/archipelago/seccomp/test.json\\nExec=bad",
        ] {
            policy.seccomp_profile = Some(invalid.into());
            assert!(podman_security_fields(&policy).is_err());
            assert!(docker_security_args(&policy).is_err());
        }
    }
}
