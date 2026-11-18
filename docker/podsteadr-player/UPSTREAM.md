# Podsteadr player image inputs

Canonical repository:
`nostr://npub1krldcq2laqxeslseue8uyk24vg6mhmv0ra6ldc52hyfwdx5azd8se5j65x/relay.ngit.dev/podsteadr-player`

The current production manifest requires the FIPS gateway and `/healthz` supplied
by `feat/container-fips-gateway`, commit
`403362fde58dab55f71fd95ec743ead449ad72e1`, tree
`81033aa47bf9b8e1793a317e3910178f6303a0c9`. Canonical main
`040d3a9838d41956c0953aaaf2a56a55dd963dba` lacks these files. The package selects
the exact gateway source; this does not claim that its proposal is merged or
that maintainer UI review has occurred.

The packaging recipe pins Node and unprivileged nginx indexes by digest,
retains npm's lockfile, and records source commit/tree in the image. Both pinned
base indexes support amd64 and arm64. The gateway is restricted to GET/HEAD,
public podcast feed paths on8095 and hash-addressed blobs on8098. It computes
FIPS addresses from checksum-verified npubs and strips cookies/authorization;
it is not a general-purpose proxy. Actual image startup, health and route
refusal tests remain required before registry/catalog admission.
