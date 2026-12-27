FROM rust:1.96.0-bookworm AS build
RUN apt-get update && apt-get install --yes --no-install-recommends cmake libcurl4-openssl-dev libssl-dev pkg-config && rm -rf /var/lib/apt/lists/*
WORKDIR /workspace
COPY services/market-data services/market-data
COPY scripts/market-data-load scripts/market-data-load
ARG CARGO_BUILD_JOBS=2
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/workspace/scripts/market-data-load/target \
    CARGO_BUILD_JOBS=$CARGO_BUILD_JOBS cargo build --locked --release --manifest-path scripts/market-data-load/Cargo.toml \
    && cp scripts/market-data-load/target/release/mdload /usr/local/bin/mdload
FROM debian:bookworm-slim
RUN apt-get update && apt-get install --yes --no-install-recommends ca-certificates && rm -rf /var/lib/apt/lists/*
COPY --from=build /usr/local/bin/mdload /usr/local/bin/mdload
ENTRYPOINT ["mdload"]
