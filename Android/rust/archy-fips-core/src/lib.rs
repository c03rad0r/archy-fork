//! Embedded FIPS mesh node for the Archipelago companion app.
//!
//! The phone runs a real, leaf-only FIPS node in-process: Android's
//! `VpnService` owns the TUN fd (routing only `fd00::/8`, so normal traffic
//! never touches the tunnel) and bridges packets through [`fips::Node::enable_app_owned_tun`].
//! Peering is outbound-only — the pairing QR carries the node's npub and
//! transport endpoints, and FIPS nodes accept inbound peers without prior
//! registration, so no server-side enrollment step exists.
//!
//! The JNI surface (`jni_glue`, Android-only) is deliberately tiny and
//! JSON-over-strings, mirroring the myco / nostr-vpn embedding pattern:
//! `generateIdentity`, `deriveIdentity`, `start`, `stop`, `isRunning`.

#[cfg(all(feature = "stable-fips", feature = "experimental-usb"))]
compile_error!("Select stable-fips OR experimental-usb, not both");
#[cfg(not(any(feature = "stable-fips", feature = "experimental-usb")))]
compile_error!("A pinned FIPS implementation must be selected");
#[cfg(feature = "stable-fips")]
extern crate fips_stable as fips;
#[cfg(feature = "experimental-usb")]
extern crate fips_usb as fips;

pub mod backup;
pub mod mesh;
pub mod nostr;
mod tun_pump;

#[cfg(target_os = "android")]
mod jni_glue;
