# Fixture-only wrapper: same pinned upstream bytes, explicit qualified runtime UID.
# Caller must supply a full immutable local image ID with --pull=never.
ARG MEDIAMTX_BASE
FROM ${MEDIAMTX_BASE}
USER 1000:1000
