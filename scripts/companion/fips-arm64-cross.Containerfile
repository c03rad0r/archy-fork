FROM docker.io/library/rust:1.98.1-bookworm

RUN dpkg --add-architecture arm64 \
    && apt-get update \
    && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
       clang cmake pkg-config libclang-dev protobuf-compiler \
       gcc-aarch64-linux-gnu g++-aarch64-linux-gnu \
       libssl-dev:amd64 libssl-dev:arm64 \
       libdbus-1-dev:arm64 libudev-dev:arm64 \
    && rm -rf /var/lib/apt/lists/*

RUN rustup target add --toolchain 1.98.1 aarch64-unknown-linux-gnu
