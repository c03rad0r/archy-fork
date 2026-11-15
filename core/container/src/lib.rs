pub mod bitcoin_simulator;
pub mod health_monitor;
mod image_identity;
pub mod image_verify;
pub mod manifest;
pub mod podman_client;
pub mod port_manager;
pub mod runtime;
pub mod security_options;

pub use bitcoin_simulator::{BitcoinSimulationMode, BitcoinSimulator};
pub use health_monitor::HealthMonitor;
pub use manifest::{
    AppCredentials, AppInterface, AppManifest, BuildConfig, ContainerConfig, CredentialItem,
    Dependency, DerivedEnv, GeneratedCert, GeneratedFile, GeneratedSecret, HealthCheck, HookStep,
    HostCopy, HostFacts, LifecycleHooks, ManifestError, ResolvedSource, ResourceLimits, SecretEnv,
    SecretGenKind, SecretsProvider, SecurityPolicy, Volume,
};
pub use podman_client::{
    image_uses_insecure_registry, ContainerState, ContainerStatus, PodmanClient,
};
pub use port_manager::{PortError, PortManager};
pub use runtime::{AutoRuntime, ContainerRuntime, DockerRuntime, PodmanRuntime};

// Test the production image reference parser through the isolated container harness.
#[cfg(test)]
#[path = "../../archipelago/src/container/image_versions.rs"]
mod image_versions;

// Compile the production credential boundary in the existing isolated harness.
#[cfg(test)]
extern crate self as archipelago_container;
#[cfg(test)]
#[path = "../../archipelago/src/api/rpc/package/qortal_credentials.rs"]
mod qortal_credentials;
