FIPS diagnostics for the Companion performance proposal

The patch fips-stale-lan-reproducer.patch applies to upstream jmcorgan/fips
v0.5.3, commit f4a5b4a8e61e340e6be7551608109a5c399f8353. It is a diagnostic,
not a patch to the shipping dependency. No upstream submission is implied.

Apply in a separate upstream checkout, then run:
  cargo test --lib archy_lost_lan_peer_blocks_live_anchor_return_until_remote_cleanup --locked

Observed: one test passed in 2.46 seconds. It creates three loopback nodes and
empty temporary ACL files (does not change host FIPS configuration). The phone
loses its direct server edge but retains a route through the anchor. Replies
still choose the stale server-side direct edge. Session establishment succeeds
only after removing that edge remotely. Cleanup is simulated rather than
waiting thirty seconds, so the test is not a wall-clock handover benchmark.

This explains why faster Android network callbacks alone cannot guarantee fast
handover. Do not lower authenticated liveness thresholds blindly or remove a
remote peer merely because a packet arrived along a different path. A production
fix needs authenticated path migration or tested multipath failover on both
ends. Preserve this failure case when evaluating upstream transport changes.

The config compatibility patch verifies the generated node YAML through the
same pinned upstream parser, including legacy-key normalization, zero extra
lookup suppression, LAN rendezvous and handshake pacing. Apply it separately
and run cargo test --lib archy_generated_node_config_keeps_current_lookup_defaults --locked.
