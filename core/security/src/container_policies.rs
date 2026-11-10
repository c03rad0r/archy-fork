// AppArmor/SELinux policy generator for containers
// Creates security profiles for each containerized app

use anyhow::{bail, ensure, Result};
use std::path::PathBuf;
use tokio::fs;

pub struct ContainerPolicyGenerator {
    policies_dir: PathBuf,
}

impl ContainerPolicyGenerator {
    pub fn new(policies_dir: PathBuf) -> Self {
        Self { policies_dir }
    }

    /// Generate AppArmor profile for a container
    pub async fn generate_apparmor_profile(
        &self,
        app_id: &str,
        capabilities: &[String],
        readonly: bool,
    ) -> Result<PathBuf> {
        ensure!(
            !app_id.is_empty()
                && app_id.len() <= 128
                && app_id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b)),
            "Invalid AppArmor application name"
        );
        ensure!(
            capabilities.iter().all(|cap| !cap.is_empty()
                && cap.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')),
            "Invalid AppArmor capability name"
        );
        let profile_path = self.policies_dir.join(format!("{}.apparmor", app_id));

        let mut profile = String::from("# AppArmor profile for Archipelago container\n");
        profile.push_str(&format!(
            "profile archipelago-{} flags=(attach_disconnected,mediate_deleted) {{\n",
            app_id
        ));

        // Base includes
        profile.push_str("  #include <abstractions/base>\n");

        // Capabilities
        for cap in capabilities {
            profile.push_str(&format!(
                "  capability {},\n",
                cap.to_ascii_lowercase().trim_start_matches("cap_")
            ));
        }

        // Filesystem access
        if readonly {
            profile.push_str("  deny / rw,\n");
            profile.push_str(&format!("  /var/lib/archipelago/{} rw,\n", app_id));
        } else {
            profile.push_str("  / r,\n");
            profile.push_str(&format!("  /var/lib/archipelago/{} rw,\n", app_id));
        }

        // Network
        profile.push_str("  network,\n");

        profile.push_str("}\n");

        fs::write(&profile_path, profile).await?;
        Ok(profile_path)
    }

    /// Loading host policy does not attach it to an existing container. Never
    /// report successful confinement from a parser invocation; use the manifest
    /// create/Quadlet paths after an administrator provisions the reviewed policy.
    pub async fn apply_profile(
        &self,
        _container_name: &str,
        _profile_path: &PathBuf,
    ) -> Result<()> {
        bail!("AppArmor confinement must be attached at container creation; provision the reviewed host profile and recreate through the manifest runtime")
    }
}
