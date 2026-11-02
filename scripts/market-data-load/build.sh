#!/usr/bin/env bash
set -euo pipefail
root=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
cd "$root"
# Only local, task-owned images and cache volumes. Never install host Rust.
docker build -t indus-mdload-toolchain -f - . <<'DOCKERFILE'
FROM rust:1.96.0-bookworm
RUN apt-get update && apt-get install --yes --no-install-recommends cmake libcurl4-openssl-dev libssl-dev pkg-config && rm -rf /var/lib/apt/lists/*
RUN rustup component add clippy rustfmt
WORKDIR /workspace
DOCKERFILE
docker build -t indus-mdload-market-data:local services/market-data
docker build --target build -t indus-mdload-service-builder:local services/market-data
mkdir -p scripts/market-data-load/.build/baseline
git archive origin/main services/market-data/src | tar -x -C scripts/market-data-load/.build/baseline
cat > scripts/market-data-load/.build/baseline/Dockerfile <<'DOCKERFILE'
FROM indus-mdload-service-builder:local AS build
COPY services/market-data/src /workspace/src
RUN cargo clean --release -p indus-market-data && cargo build --locked --release
FROM indus-mdload-market-data:local
COPY --from=build /workspace/target/release/indus-market-data /usr/local/bin/indus-market-data
DOCKERFILE
# Baseline reuse is valid only while dependency/toolchain/migration inputs match.
for input in Cargo.toml Cargo.lock rust-toolchain.toml; do
  git show "origin/main:services/market-data/$input" | cmp - "services/market-data/$input"
done
if [[ -n $(git diff origin/main -- services/market-data/migrations services/market-data/Dockerfile) ]]; then
  echo 'Build baseline directly from origin/main: build inputs differ' >&2; exit 1
fi
docker build -t indus-mdload-baseline:local scripts/market-data-load/.build/baseline
docker run --rm --name indus-mdload-build \
  -v "$root:/workspace" \
  -v indus-mdload-registry:/usr/local/cargo/registry \
  -v indus-mdload-loadtarget:/workspace/scripts/market-data-load/target \
  -w /workspace/scripts/market-data-load -e CARGO_BUILD_JOBS=2 \
  indus-mdload-toolchain bash -c 'cargo build --locked --release && mkdir -p .build && cp target/release/mdload .build/mdload'
docker build -t indus-mdload:local -f scripts/market-data-load/Runtime.Dockerfile scripts/market-data-load/.build
