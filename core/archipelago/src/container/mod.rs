pub(crate) mod app_admin;
pub mod app_catalog;
pub mod app_gate_config;
pub mod bitcoin_ui;
pub mod boot_reconciler;
pub mod companion;
pub mod data_manager;
mod deployed_release;
pub mod dev_orchestrator;
pub mod docker_packages;
pub mod filebrowser;
pub mod ghost_reaper;
pub mod hooks;
pub mod image_policy;
pub mod image_versions;
pub mod lnd;
pub mod migration_backup;
pub mod node_catalog;
pub mod npm;
pub mod prod_orchestrator;
pub mod quadlet;
pub mod registration_pin;
pub mod registry;
pub mod secrets;
pub mod traits;
pub mod ui_detection;
pub mod version_config;

pub use boot_reconciler::{BootReconciler, DEFAULT_INTERVAL as RECONCILER_DEFAULT_INTERVAL};
pub use dev_orchestrator::DevContainerOrchestrator;
pub use docker_packages::DockerPackageScanner;
pub use prod_orchestrator::ProdContainerOrchestrator;
pub use traits::ContainerOrchestrator;

mod staged_update;

pub(crate) mod update_transaction;

pub(crate) mod supervised_runtime;
pub(crate) mod supervised_update;
