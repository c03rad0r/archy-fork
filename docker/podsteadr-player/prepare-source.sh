#!/usr/bin/env bash
set -euo pipefail
readonly SOURCE_COMMIT=403362fde58dab55f71fd95ec743ead449ad72e1
readonly SOURCE_TREE=81033aa47bf9b8e1793a317e3910178f6303a0c9
readonly SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
[[ $# == 2 ]] || { echo 'usage: prepare-source.sh SOURCE_GIT NEW_OUTPUT_DIR' >&2; exit 2; }
[[ ! -e "$2" ]] || { echo 'refusing existing output' >&2; exit 1; }
[[ "$(git -C "$1" rev-parse "$SOURCE_COMMIT^{tree}")" == "$SOURCE_TREE" ]] || { echo 'source tree mismatch' >&2; exit 1; }
mkdir "$2"
git -C "$1" archive "$SOURCE_COMMIT" | tar -x -C "$2"
cp "$SCRIPT_DIR/Dockerfile" "$2/Dockerfile.archipelago"
printf '%s\n' "$SOURCE_COMMIT" > "$2/.archipelago-source-commit"
printf '%s\n' "$SOURCE_TREE" > "$2/.archipelago-source-tree"
printf '.git\n**/node_modules\n.env\n**/.env\n' > "$2/.containerignore"
echo "prepared player $SOURCE_COMMIT"
