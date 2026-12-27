#!/usr/bin/env bash
# Build the two local images the load tools use. No host Rust toolchain is needed.
set -euo pipefail
root=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
cd "$root"

# Identifies the exact sources in an image, so a benchmark cannot report stale code.
source_id() {
  local id
  id="$(git rev-parse --short=12 HEAD:services/market-data)-$(git rev-parse --short=12 HEAD:scripts/market-data-load/src)"
  if [[ -n $(git status --porcelain -- services/market-data scripts/market-data-load/src scripts/market-data-load/Cargo.lock) ]]; then id="$id-dirty"; fi
  printf '%s\n' "$id"
}
if [[ ${1:-} == --source-id ]]; then source_id; exit 0; fi

id=$(source_id)
docker build --label "indus.source=$id" -t indus-mdload-market-data:local services/market-data
docker build --label "indus.source=$id" --build-arg "CARGO_BUILD_JOBS=${CARGO_BUILD_JOBS:-2}" \
  -t indus-mdload:local -f scripts/market-data-load/Dockerfile .
