# Local low-disk build: build binaries with the pinned toolchain and named caches first.
FROM debian:bookworm-slim
RUN apt-get update && apt-get install --yes --no-install-recommends ca-certificates curl && rm -rf /var/lib/apt/lists/*
ARG BINARY=mdload
COPY ${BINARY} /usr/local/bin/entrypoint
ENTRYPOINT ["entrypoint"]
