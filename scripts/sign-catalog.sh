#!/usr/bin/env bash
# One-step release-catalog signer.
#
#   Run:   bash scripts/sign-catalog.sh
#   Then:  paste your 24-word release master mnemonic, press Enter, then Ctrl-D.
#
# It signs releases/runtime-migration-v1/app-catalog.json in place and checks the signature was made
# by the expected release-root key. Your mnemonic is read from the terminal only
# (never stored, never in shell history, never passed to Claude).
set -euo pipefail

# Resolve catalog and validation helpers from this exact source checkout.
# The independently appointed prebuilt signer below remains unchanged.
REPO=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
ARCHITECTURE=x86_64
CATALOG=
while (($#)); do
  case "$1" in
    --architecture) ARCHITECTURE=${2:?missing architecture}; shift 2 ;;
    --catalog) CATALOG=${2:?missing catalog path}; shift 2 ;;
    *) echo "Usage: $0 [--architecture x86_64|aarch64] [--catalog PATH]" >&2; exit 2 ;;
  esac
done
case "$ARCHITECTURE" in
  x86_64) CATALOG=${CATALOG:-"$REPO/releases/runtime-migration-v1/app-catalog.json"} ;;
  aarch64) CATALOG=${CATALOG:-"$REPO/releases/app-catalog-arm64.json"} ;;
  *) echo "Unsupported catalog architecture" >&2; exit 2 ;;
esac
[[ "$CATALOG" == /* ]] || CATALOG="$REPO/$CATALOG"
EXPECTED_DID="did:key:z6Mkfu5LT8d4DjETtrkATvHh9Dvcbnr7zBCUwfau8Sw7DLWT"

if [[ "$(realpath -m "$CATALOG")" == "$REPO/releases/app-catalog.json" ]]; then
  echo "The legacy x86 catalog is reserved for pre-migration nodes" >&2
  exit 1
fi
# Use ONLY the prebuilt signer. If it isn't ready, stop cleanly — never compile
# here (compiling caused the earlier hangs). Claude builds it in the background.
BIN="/tmp/archy-sign-bin/release/archipelago"
if [[ ! -x "$BIN" ]]; then
  echo "⏳ The signer isn't ready yet — Claude is still building it."
  echo "   Wait until Claude says 'READY', then run this again. Nothing was changed."
  exit 0
fi
SIGN=("$BIN" ceremony sign "$CATALOG")

# Private testing apps must not become fleet-wide installation authority.
python3 -B - "$REPO/scripts" "$CATALOG" "$ARCHITECTURE" <<'PY'
import json, sys
sys.path.insert(0, sys.argv[1])
from release_payload import check_catalog
with open(sys.argv[2]) as stream:
    value = json.load(stream)
    check_catalog(value)
    if value.get('architecture', 'x86_64') != sys.argv[3]:
        raise ValueError('catalog architecture does not match requested signing target')
PY

# Preflight BEFORE asking for the mnemonic. Signing is the point of no return:
# a signed catalog is authoritative for every node, and its image refs override
# the on-disk manifests. If it names a registry host the deployed fleet does not
# trust, every install fails "not from a trusted registry" — so catch that here
# rather than after publication.
if ! python3 "$REPO/scripts/check-catalog-registry-trust.py" --repo "$REPO" --catalog "$CATALOG"; then
  echo
  echo "✋ Refusing to sign. Nothing was changed and your mnemonic was not requested."
  exit 1
fi
if [[ "$ARCHITECTURE" == aarch64 ]]; then
  # Platform inspection does not replace installed-app/release acceptance.
  python3 "$REPO/scripts/check-arm-catalog-images.py" "$CATALOG"
fi
echo

echo "════════════════════════════════════════════════════════════════"
echo "  Paste your 24-word release master mnemonic below, press Enter,"
echo "  then press Ctrl-D on a new line."
echo "════════════════════════════════════════════════════════════════"
"${SIGN[@]}"

# Verify the signature is present and made by the expected key.
echo
if grep -q "\"signed_by\": \"$EXPECTED_DID\"" "$CATALOG" \
   && grep -q '"signature":' "$CATALOG"; then
  echo "✅ SUCCESS — catalog signed by the correct release-root key."
  echo "   Tell Claude \"signed\" and it will commit + push for you."
else
  echo "❌ Something is off — the catalog is NOT signed by the expected key."
  echo "   Expected signer: $EXPECTED_DID"
  echo "   Do NOT commit. Check the mnemonic and re-run, or ask Claude."
  exit 1
fi
