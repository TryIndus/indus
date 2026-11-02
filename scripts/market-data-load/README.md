# Market-data event pipeline measurements

This standalone Rust crate drives the real Alpaca WebSocket ingestion path. It
uses the service as a path dependency to calculate exact deterministic event IDs.
The local stack owns its Compose network, database, Redpanda topics and volumes.
Nothing here authorizes production access.

## MVP validation

Run `scripts/market-data-load/smoke.sh` after building the local images. It checks
30-second, two-symbol runs through PostgreSQL and Redpanda, exact durable
reconciliation, both SSE routes, and reconnects with a cursor. A smoke run is a
correctness check, not a capacity result. The extended campaign and recovery
scenarios remain experimental until a full campaign is completed.

See [the runbook](../../docs/runbooks/market-data-load.md) for prerequisites,
builds, configuration, safety limits and interpretation, and
[the local report](../../docs/performance/market-data-local-baseline.md) for results.

`mdload source` exposes `/stocks`, `/crypto`, `POST /stage`, `GET /status`,
`POST /stop`, and `POST /disconnect` on port 8090. `/stage` accepts a JSON `Plan`:
`rate`, `seconds`, `warmup`, `seed`, `symbols`, `hot`, `historical`, `bar_percent`,
`frame_max`, `fault`. Defaults are defined in `src/lib.rs`; the source chooses and
records the run's wall-clock epoch. Only one stage is accepted per source process.

`mdload observer` uses two authenticated streams; `collect` samples Prometheus
and PostgreSQL; `reconcile` compares the successful-send ledger to durable rows;
`report` evaluates the plateau rules. All take `MDLOAD_OUT`; database commands
require `DATABASE_URL`, and HTTP clients take `MDLOAD_TARGET`.

`send-times.bin` is little-endian unsigned 64-bit epoch nanoseconds, indexed by
sequence minus one. Zero means unsent. `frames.jsonl` identifies each connection's
sent sequences and frame time. `plan.json` fixes regeneration. Never use event
market timestamps as latency clocks. Raw results under `runs/` and local binaries
under `.build/` are ignored by Git.
