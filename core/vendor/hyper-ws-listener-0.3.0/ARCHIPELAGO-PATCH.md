# HTTP/1-only websocket adapter

Source: published crates.io `hyper-ws-listener` 0.3.0,
https://crates.io/crates/hyper-ws-listener/0.3.0 (MIT; see LICENSE).

The vendored Rust source is unchanged. Only Cargo.toml changes the Hyper
features from `full` to `server`, `http1`, `runtime`. This adapter performs
HTTP/1 upgrades and does not implement HTTP/2 extended CONNECT. Disabling the
unused feature removes h2 0.3 (RUSTSEC-2026-0258); active HTTP/2 clients use the
patched h2 0.4 line through reqwest/hyper 1. Preserve this feature boundary when
updating the adapter. Original published metadata is retained in Cargo.toml.orig.
