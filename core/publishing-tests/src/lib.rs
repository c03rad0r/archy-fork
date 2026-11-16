//! Focused harness compiling the production publishing and interface sources.
//! Run only with ARCHY_TEST_PACKAGE=archipelago-publishing-tests through the
//! isolated backend runner. This crate is never included in shipped artifacts.
//!
//! A protected host transport is deliberately unavailable here. Its adapters
//! refuse every operation, so source sharing cannot accidentally fall back to
//! privileged host commands. Real transport integration remains in the main
//! archipelago isolated suite.
#[path = "../../archipelago/src/host_fips_facts.rs"]
pub(crate) mod fips_facts;
#[path = "../../archipelago/src/fips/iface.rs"]
pub mod fips_iface;
#[path = "../../archipelago/src/fips/protected_owner.rs"]
pub(crate) mod fips_protected_owner;
pub mod fips {
    pub use crate::fips_iface as iface;
    pub(crate) mod config {
        pub(crate) use crate::fips_protected_owner as protected_owner;
    }
}
// iface.rs is included at crate root, so its sibling service adapter lives here.
pub(crate) mod service {
    pub(crate) async fn public_facts() -> anyhow::Result<crate::fips_facts::Facts> {
        anyhow::bail!("focused publishing harness has no host observation transport")
    }
}
pub(crate) mod host_access {
    pub(crate) fn installed() -> bool {
        true
    }
    pub(crate) mod capabilities {
        pub(crate) enum Operation {
            WebsitePorts { mask: u32 },
        }
    }
    pub(crate) async fn execute(_: capabilities::Operation) -> anyhow::Result<Vec<u8>> {
        anyhow::bail!("focused publishing harness has no privileged host transport")
    }
}
#[path = "../../archipelago/src/publishing/mod.rs"]
pub mod publishing;

#[cfg(test)]
mod boundary_tests {
    #[tokio::test]
    async fn missing_host_authority_is_never_success_or_legacy_fallback() {
        assert!(crate::host_access::installed());
        assert!(crate::fips_iface::fips0_ula_observed().await.is_err());
        assert!(crate::fips_protected_owner::startup_policy().await.is_err());
        assert!(crate::host_access::execute(
            crate::host_access::capabilities::Operation::WebsitePorts { mask: 1 }
        )
        .await
        .is_err());
    }
}
