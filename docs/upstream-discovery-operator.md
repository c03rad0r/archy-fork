# Upstream discovery for operator review

Run `scripts/watch-upstream-releases.py` on an operator machine with a private,
persistent `--state` path. `--interval-minutes 60` runs its bounded scan hourly
under a process supervisor; without that flag it makes one scan for an external
scheduler. Each scan checks at most four explicit `app.upstream` sources by
default and rotates through the remaining apps on later scans. `internal` and
`manual` sources are excluded.

The JSON output contains only newly observed release tags and published GitHub
advisory IDs. The mode-0600 state file retains last-seen IDs and a durable
`pending_review` queue. A failed or rate-limited source does not clear prior
observations. Do not place credentials in arguments or logs; if a GitHub token
is needed, provide it through the operator's private environment.

These notices are **untrusted review leads**. An upstream release or advisory
does not change an installed image, an app manifest, or the card's installable
Update button. Review the source, assess any affected versions and migrations,
build and verify the candidate, then publish a signed Archipelago catalog
entry through the normal release process. Only that reviewed catalog can
advertise an installable update. No automatic installation is enabled.
