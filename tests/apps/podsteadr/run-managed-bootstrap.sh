#!/usr/bin/env bash
# Exact-image managed-layout qualification; synthetic owned volumes only.
set -euo pipefail
repo=$(cd "$(dirname "${BASH_SOURCE[0]}")/../../.." && pwd)
image=${PODSTEADR_FIXTURE_IMAGE:?Immutable local image ID required}
[[ "$image" =~ ^(sha256:)?[a-f0-9]{64}$ ]] || exit 2
report=${1:?New evidence directory required}
mkdir -m 700 "$report"
name="archy-podsteadr-managed-$(date +%s)-$$"
volume="$name-data"
printf '%s\n' "$image" > "$report/image.id"
printf '%s\n' "$name" "$volume" > "$report/owned-resources.txt"
common=(--pull=never --network=none --http-proxy=false --read-only --cap-drop=all
 --security-opt=no-new-privileges --cpus=1 --memory=512m --memory-swap=512m
 --pids-limit=128 --tmpfs /tmp:rw,nosuid,nodev,size=32m)
cleanup() {
 result=$?; trap - EXIT
 if podman container exists "$name"; then
   podman logs "$name" > "$report/server.log" 2>&1 || true
   podman stop --time 5 "$name" > "$report/final-stop.log" 2>&1 || true
 fi
 printf '%s\n' "$result" > "$report/exit-code"
 # Preserve volume/container and all failures for review; never remove user data.
 exit "$result"
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM
[[ $(podman image inspect "$image" --format '{{.Config.User}}') == 1000:1000 ]]
podman volume create "$volume" > "$report/volume.txt"
# Reproduce MediaMTX dependency ordering: empty recordings owned by root in the
# shared data parent, then map the parent to the application's container UID.
# Start with an empty host-like directory. Podman initializes named-volume
# ownership from the image user; explicitly establish dependency ownership first.
podman run --rm "${common[@]}" --user 0:0 --cap-add CHOWN \
 --volume "$volume:/data:nocopy" --entrypoint node "$image" --input-type=module -e '
 import fs from "node:fs";
 fs.chownSync("/data",0,0);
 fs.mkdirSync("/data/recordings",{mode:0o755});
 fs.chmodSync("/data",0o755); fs.chownSync("/data",1000,1000);
'
owner=$(podman run --rm "${common[@]}" --entrypoint node "$image" --input-type=module -e \
 'import {getPublicKey} from "nostr-tools/pure";console.log(getPublicKey(new Uint8Array(32).fill(1)))')
[[ "$owner" =~ ^[a-f0-9]{64}$ ]]
podman run -d --name "$name" "${common[@]}" --volume "$volume:/data" \
 --tmpfs /run/archipelago-provider:rw,nosuid,nodev,noexec,size=8m,mode=1777 \
 --env PODSTEADR_MANAGED_BOOTSTRAP=1 --env "PODSTEADR_ADMIN_PUBKEYS=$owner" \
 --env PUBLIC_URL=http://127.0.0.1:8095 --env NOSTR_RELAYS= \
 --env MEDIAMTX_API_URL=http://127.0.0.1:9997 \
 --env BLOSSOM_URL_DEFAULT=http://127.0.0.1:8098 "$image" > "$report/container.id"
health() {
 for _ in $(seq 1 40); do
  if timeout 3 podman exec "$name" node -e 'fetch("http://127.0.0.1:8095/api/health").then(r=>process.exit(r.ok?0:1)).catch(()=>process.exit(1))' >/dev/null 2>&1; then
   podman healthcheck run "$name"; return
  fi
  sleep 0.25
 done
 return 1
}
health
# Use the same host-side podman cp as the manager hook, including its resulting
# ownership and mode; do not normalize these inside the fixture.
podman cp "$repo/neode-ui/public/nostr-provider.js" "$name:/run/archipelago-provider/nostr-provider.js"
podman exec "$name" node dist/install-provider.js > "$report/provider-import.txt"
snapshot() {
 podman exec "$name" node --input-type=module -e '
 import fs from "node:fs";import {createHash} from "node:crypto";
 const key="/data/config/server-nostr-key",marker="/data/config/identity-established.json";
 const info=fs.statSync(key); if(info.uid!==1000||(info.mode&0o777)!==0o600)throw Error("Key ownership");
 const provider=fs.readFileSync("/data/nostr-provider.js");
 const expected=fs.readFileSync("/app/.archipelago-provider-sha256","utf8").trim();
 const hash=b=>createHash("sha256").update(b).digest("hex");
 if(hash(provider)!==expected)throw Error("Provider mismatch");
 const response=await fetch("http://127.0.0.1:8095/nostr-provider.js");
 if(!response.ok||hash(Buffer.from(await response.arrayBuffer()))!==expected)throw Error("Served provider mismatch");
 console.log(JSON.stringify({keyInode:info.ino,keyHash:hash(fs.readFileSync(key)),marker:JSON.parse(fs.readFileSync(marker,"utf8")),providerHash:expected}));
 '
}
snapshot > "$report/before.json"
podman stop --time 5 "$name" > "$report/stop.txt"
[[ $(podman inspect "$name" --format '{{.State.ExitCode}}') == 0 ]]
# Simulate the key-to-marker crash gap and later lost-key state only in this
# stopped, owned fixture. Preserve the original inode through both checks.
podman run --rm "${common[@]}" --volume "$volume:/data" --entrypoint node "$image" --input-type=module -e '
 import fs from "node:fs";import {createHash} from "node:crypto";
 import {loadServerKey,managedBootstrapFromImage} from "./dist/services/server-key.js";
 const key="/data/config/server-nostr-key",marker="/data/config/identity-established.json",held=key+".qualification-held";
 const hash=p=>createHash("sha256").update(fs.readFileSync(p)).digest("hex");
 const before=hash(key),inode=fs.statSync(key).ino,managed=managedBootstrapFromImage();
 fs.unlinkSync(marker);loadServerKey("/data",managed);
 if(hash(key)!==before||fs.statSync(key).ino!==inode||!fs.existsSync(marker))throw Error("Marker repair changed identity");
 fs.renameSync(key,held);
 try {
  let refused=false;try{loadServerKey("/data",managed)}catch{refused=true}
  if(!refused||fs.existsSync(key)||hash(held)!==before)throw Error("Lost-key protection failed");
 } finally {if(!fs.existsSync(key))fs.renameSync(held,key)}
 console.log("PASS: marker repaired from same key; established key loss refused without regeneration");
' > "$report/managed-loss-protection.txt"
podman start "$name" > "$report/restart.txt"
health
snapshot > "$report/after.json"
cmp "$report/before.json" "$report/after.json"
printf '%s\n' 'PASS: managed dependency layout, USER1000, atomic provider import, served hash, clean stop and restart identity preservation' > "$report/result.txt"
