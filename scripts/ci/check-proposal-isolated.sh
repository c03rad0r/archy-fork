#!/usr/bin/env bash
# Trusted worker entry point: install/review separately from the proposal it tests.
# A watcher may invoke this script; it never posts results or changes host services.
set -euo pipefail
input=${1:?usage: check-proposal-isolated.sh SOURCE_COMMIT_REPO NEW_RESULT_DIRECTORY}
result=${2:?new result directory required}
phase=${ARCHY_CI_PHASE:-all}
case "$phase" in all|frontend|backend) ;; *) echo 'invalid CI phase' >&2; exit 2 ;; esac
node_image=${ARCHY_CI_NODE_IMAGE:?immutable Node 22 Bookworm image required}
rust_image=${ARCHY_CI_RUST_IMAGE:?immutable Rust compiler and runtime-fixture image required}
runner=${ARCHY_CI_TRUSTED_TEST_RUNNER:?separately reviewed isolation runner required}
for image in "$node_image" "$rust_image"; do
    [[ $image =~ ^sha256:[0-9a-f]{64}$ ]] || { echo 'CI images must use immutable image IDs' >&2; exit 2; }
done
input=$(realpath "$input")
runner=$(realpath "$runner")
[[ -x $runner && $runner != "$input/"* ]] || { echo 'never execute a proposal-supplied host runner' >&2; exit 2; }
[[ ! -e $result ]] || { echo 'preserve prior evidence: result directory already exists' >&2; exit 2; }
commit=$(git -C "$input" rev-parse HEAD)
[[ $commit =~ ^[0-9a-f]{40}$ ]] || exit 2
[[ -z $(git -C "$input" status --porcelain --untracked-files=all) ]] || { echo 'source must be clean' >&2; exit 2; }
mkdir -m 700 -p "$result"
result=$(realpath "$result")
# A worktree .git pointer cannot resolve inside the container. Carry standalone
# metadata without hardlinks or object alternates into the disposable source.
git clone --quiet --no-local --no-checkout "$input" "$result/source"
git -C "$result/source" checkout --quiet --detach "$commit"
[[ $(git -C "$result/source" rev-parse --absolute-git-dir) = "$result/source/.git" ]]
[[ ! -e $result/source/.git/objects/info/alternates ]]
printf '%s\n' "$commit" > "$result/commit"
printf '%s\n%s\n' "$node_image" "$rust_image" > "$result/images"
sha256sum "$runner" > "$result/trusted-runner.sha256"
printf 'phase=%s\nstate=running\n' "$phase" > "$result/status"
mkdir -m 700 "$result/cargo-home" "$result/package-cache"
printf '[build]\njobs = 1\nincremental = false\n' > "$result/cargo-home/config.toml"
frontend=not-run
backend=not-run
if [[ $phase = all || $phase = frontend ]]; then
    frontend=0
    timeout --signal=TERM --kill-after=30s 5400 podman run --rm \
        --cpus=4 --memory=4g --pids-limit=1024 --cap-drop=all \
        --security-opt=no-new-privileges --read-only --network=pasta \
        --tmpfs /tmp:rw,size=512m --tmpfs /root:rw,size=128m \
        --env npm_config_cache=/package-cache/npm --env COREPACK_HOME=/package-cache/corepack \
        --env XDG_CACHE_HOME=/package-cache/xdg --env XDG_DATA_HOME=/package-cache/data \
        --volume "$result/package-cache:/package-cache:rw,Z" \
        --volume "$result/source:/workspace:rw,Z" --workdir /workspace/neode-ui \
        "$node_image" bash -c 'set -e; node -e '\''if (+process.versions.node.split(".")[0] !== 22) process.exit(1)'\''; npx --yes --package npm@11.11.0 npm --version; npx --yes --package npm@11.11.0 npm ci --no-audit --no-fund; node scripts/prepare-native-aiui.mjs; npm run type-check; node --test scripts/tests/*.node-test.mjs; npm test -- --pool=forks --maxWorkers=2; npm run build' \
        > "$result/frontend.log" 2>&1 || frontend=$?
    git -C "$result/source" diff --exit-code >> "$result/frontend.log" 2>&1 || frontend=1
fi
if [[ $phase = all || $phase = backend ]]; then
    backend=0
    timeout --signal=TERM --kill-after=30s 5400 podman run --rm \
        --cpus=4 --memory=5g --pids-limit=2048 --cap-drop=all \
        --security-opt=no-new-privileges --read-only --network=pasta \
        --tmpfs /tmp:rw,size=512m --tmpfs /root:rw,size=128m \
        --env CARGO_HOME=/cargo-home --volume "$result/cargo-home:/cargo-home:rw,Z" \
        --volume "$result/source:/workspace:rw,Z" --workdir /workspace "$rust_image" \
        bash -c 'cargo fmt --manifest-path core/Cargo.toml --all -- --check && cargo clippy --manifest-path core/Cargo.toml --workspace --all-features --bins --lib --locked -- -A warnings -D clippy::disallowed_methods' \
        > "$result/backend-lint.log" 2>&1 || backend=$?
    if ((backend == 0)); then
        for package in archipelago archipelago-publishing-tests archipelago-container; do
            code=0
            ARCHY_TEST_ISOLATOR=podman ARCHY_TEST_REPO="$result/source" \
            ARCHY_TEST_IMAGE="$rust_image" ARCHY_TEST_CARGO_HOME="$result/cargo-home" \
            ARCHY_TEST_PACKAGE="$package" ARCHY_TEST_CPUS=4 ARCHY_TEST_MEMORY=5g ARCHY_TEST_THREADS=2 \
                timeout --signal=TERM --kill-after=30s 3600 "$runner" \
                > "$result/$package.log" 2>&1 || code=$?
            printf '%s\n' "$code" > "$result/$package.status"
            ((code == 0)) || backend=$code
        done
    fi
fi
printf 'phase=%s\nfrontend=%s\nbackend=%s\nstate=finished\n' "$phase" "$frontend" "$backend" > "$result/status"
# No unavailable kernel guard, skipped package or partial phase is a full pass.
case "$phase" in
    all) [[ $frontend = 0 && $backend = 0 ]] ;;
    frontend) [[ $frontend = 0 ]] ;;
    backend) [[ $backend = 0 ]] ;;
esac
