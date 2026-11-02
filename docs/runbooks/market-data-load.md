# Local market-data capacity and recovery

## MVP scope

The MVP covers the synthetic source, authenticated observer, samplers, successful-send
ledger, exact reconciliation, report generation, and isolated PostgreSQL/Redpanda
operation. Run `scripts/market-data-load/smoke.sh` for short correctness checks of
both transports. Smoke tests bypass the quiet-host wait and do not establish
performance acceptance. These use two symbols at 50 events/s for 30 seconds and require
stock/crypto delivery and reconnects with a cursor.

The long campaign, confirmed throughput limits, soak, overhead measurement, and
live F1–F9 recovery matrix are deferred. `campaign.sh` and fault controls are
experimental scaffolding, not a validated capacity claim. See the
[local validation report](../performance/market-data-local-baseline.md).

## Boundary and prerequisites

Run only in the `indus-system-validation` implementation worktree. Do not use the
user's default Compose project, existing development volumes, deployed secrets,
`/run/indus-optimized`, or any AWS, Terraform, Kubernetes, Helm or Argo command.
No branches or results are pushed. The load branch depends on the metrics branch.

The checked-in optimized runtime and production GitOps configuration select
PostgreSQL transport. The optimized Terraform test pins a t3a.medium host and
db.t4g.micro database. These are checked-in configuration facts, not a live-state
inventory. Local results describe a shared laptop and Docker VM, not production.

Docker Desktop must run; start with `open -a Docker` if needed and wait at most
three minutes for `docker info`. Record VM CPU/RAM, `docker system df`, host disk,
commit SHAs and image IDs for each plateau. Keep at least 10 GiB host disk free.
The local ports 25432, 29092, 28081, 28090 and 28474 must be unused. Never stop
another project's containers to free a port.

Do not install host Rust. Build a local toolchain image from the service Dockerfile's
Rust 1.96.0 Bookworm build recipe, adding `rustup component add clippy rustfmt`.
Mount this worktree at `/workspace`, and use only `indus-mdload-` prefixed registry
and target volumes. Limit compilation concurrency on the 4 GiB Docker VM.

## Build and verify

From the repository root, with the local toolchain image named
`indus-mdload-toolchain`:

```bash
docker build -t indus-mdload-market-data:local services/market-data
docker build -t indus-mdload:local -f scripts/market-data-load/Dockerfile .
```

For lower disk use, build `mdload` with the pinned toolchain and named target
volume, copy the release binary to `scripts/market-data-load/.build/mdload`, then:

```bash
docker build -t indus-mdload:local \
  -f scripts/market-data-load/Runtime.Dockerfile \
  scripts/market-data-load/.build
```

Run `cargo fmt --all -- --check`, `cargo clippy --locked --all-targets -- -D warnings`
and `cargo test --locked` inside the container, from the load crate directory.
`TEST_DATABASE_URL` must identify an isolated disposable PostgreSQL. The integration
test creates a uniquely named database on that instance and drops only that database.
It fails when the variable or database is unavailable. It never skips silently.

Run the service cargo checks from `scripts/verify-market-data.sh` inside the pinned
container. Run that script's Compose steps with
`COMPOSE_PROJECT_NAME=indus-mdload-verify`, after checking ports 15432, 19092 and
18081. Network-attached test containers use `postgres:5432` and `redpanda:9092`.
Do not change the verification script to use a host toolchain or the default project.

## Single plateau

```bash
MDLOAD_TRANSPORT=postgres MDLOAD_RATE=50 MDLOAD_SECONDS=60 \
  scripts/market-data-load/run.sh
MDLOAD_TRANSPORT=kafka MDLOAD_RATE=50 MDLOAD_SECONDS=60 \
  scripts/market-data-load/run.sh
```

Default resource profile `prod-shaped`: target 2 CPUs / 1 GiB; PostgreSQL 2 CPUs /
1 GiB, 256 MiB shared buffers and 100 connections; source 1 CPU; Redpanda 1 CPU,
512 MiB internal memory. On an eight-CPU VM the target uses cores 0–1 and source
core 6. With fewer than seven CPUs affinity is omitted and recorded. An
`unconstrained` comparison removes CPU/memory limits and affinity.
These limits cannot reproduce burst credits, EBS, RDS I/O or network behavior.

For the observer challenge only, set `MDLOAD_SLOW_OBSERVER=true`,
`MDLOAD_SYMBOL_COUNT=2`, `MDLOAD_SYMBOLS=AAPL,BTC/USD`, and a sufficient hot-symbol
rate to fill socket buffers during its 30-second read pause. Keep this challenge
separate from capacity plateaus. It saves an explicit slow-consumer gap result.

Other variables: `MDLOAD_HOT=true`, `MDLOAD_FRAME_MAX=1` or `50`,
`MDLOAD_HISTORICAL=true`, `MDLOAD_BAR_PERCENT=50`, `MDLOAD_LATENCY_MS=1`,
`MDLOAD_WARMUP=30`, `MDLOAD_PROFILE=unconstrained`, and `MDLOAD_FAULT=F1`…`F9`.
Use F6 only with Kafka. Toxiproxy latency applies to downstream database traffic;
it is an artificial local delay, not a measurement of RDS.

`MDLOAD_RUN_DIR` must be an absolute, new directory under the ignored `runs/` path.
Each plateau starts a fresh stack and removes only its own project's volumes on
exit. Preserve artifacts before any manual cleanup. A completed stage stops
scheduling, allows the source outbox to drain, then reconciles after at most
120 seconds. Outstanding rows get another five minutes before final reconciliation.

## Campaign and interpretation

Build an image of unmodified `origin/main` with the same pinned compiler and release
settings. Set `MDLOAD_BASELINE_IMAGE` to it and run
`scripts/market-data-load/campaign.sh`. The baseline is classified from database
reconciliation and resources; new journal metrics are unavailable on that image.
Compare the baseline and instrumented throughput, and report overhead above 5%.

Run direct before Kafka. Correctness at 50 events/s must reconcile exactly for
uniform and hot distributions. Verify stock/crypto observer delivery, reconnect
with `Last-Event-ID`, and an explicitly forced slow-consumer gap before capacity.
The ramp uses 100, 250, 500, 1k, 2k, 4k, 8k, 16k and 32k events/s, with 30 seconds
warm-up and 90 seconds hold. Stop at first failure, bisect to a 10% bracket, then
confirm the passing rate three times for five minutes. Step down 10% if confirmation
fails. Run both distributions, the resource/latency/frame/bar variants, and a
30-minute soak at 70% of the confirmed rate. Repeat a noisy plateau once.

A passing plateau requires sent and durable rates at least 98%, no unsent events,
source lateness p99 below 50 ms, second-half backlog slope below 1% of offered rate,
insert p99 below one second, direct journal lag p99 below two seconds (or stable
Kafka consumer lag), no restarts/OOM, target memory below 80%, exact reconciliation,
and telemetry gaps at most five seconds. A source above 85% CPU invalidates the
measurement. Give it another core or label the source limit. Missing evidence fails
closed; do not turn unavailable telemetry into a passing value.

Hard aborts stop scheduling and preserve results: target memory above 90%, no
insert progress for 15 seconds with backlog, host disk below 10 GiB, database volume
above 8 GiB, telemetry gap above 30 seconds, or host load above 12 for 60 seconds.
A reconciliation discrepancy stops further normal stages. F9's expected stall is
recorded as the fault result. Never disable durability, auth or constraints.

Recovery runs at half the confirmed rate, one fault at a time: F1 database disabled
30 seconds; F2 50 ms database delay 60 seconds; F3 SIGKILL and restart; F4 graceful
restart; F5 source disconnect; F6 broker pause 30 seconds; F7 duplicate frames;
F8 malformed frame; F9 constraint poison. Preserve the fault timeline and both
post-drain checks. For F9 verify persistence across a restart before recreating
only the run-owned quotes topic in Kafka mode. Recreating it intentionally loses
unconsumed records; quantify them against the ledger.

Reports distinguish source sends, Kafka acknowledgements, durable inserts and
observed SSE delivery. A send ledger records successful socket writes, not provider
acknowledgements. Quote/bar event IDs come from the real parser. Reconciliation
checks all IDs and samples quote fields at 1%, plus every bar. Compare latency sample
counts and explain missing observer coverage. Say “highest passing rate tested”
unless a failure brackets the limit. No user-capacity or production-capacity claims.

## Cleanup and stop conditions

`run.sh` traps exit and runs `docker compose -p indus-mdload ... down -v` for its
own stack. The verify project is removed separately with its explicit project name.
Never prune Docker or remove another project's resources. Keep the raw runs.
If Docker cannot start, an external build dependency fails, 50 events/s cannot be
reconciled after two hours of debugging, or disk remains below 10 GiB after removing
only run-owned disposable resources, write `scripts/market-data-load/runs/STATUS.md`
and stop with the exact blocker and completed verification.

## Decisions made during execution

- The service migrations and startup maintenance create monthly partitions plus
  defaults. Local catalog inspection confirms this layout; the handoff's default-only
  statement is superseded by the checked-in implementation and measured catalog.
- The observed Docker VM has eight CPUs and 4,106,604,544 bytes RAM. Record this
  actual limit, rather than the host's 8 GiB RAM, in every local result.
- Source ledgers are written to the run-owned Linux Docker volume, then exported
  after source shutdown. This removes host-bind I/O from the generator, while VM
  pauses can still invalidate runs. Observer and sampler artifacts remain host-bound.
- The source uses one central millisecond scheduler for both feeds. Sequence-indexed
  timestamps include zeros for unsent events, so failed socket writes cannot become
  expected durable events. Frame ledgers retain explicit sequences per connection.
- Host resource sampling runs on its own two-second deadline, independently of
  database safety checks; reports validate metric and resource coverage gaps.
- Stage completion follows the source's monotonic scheduler. The shell's rounded
  `SECONDS` clock is only a safety timeout; it must not cut off the last events.
  A truncated normal schedule without an abort is invalid.
- Realistic bars are capped by symbol/minute; exhausted bar opportunities become
  quotes. Report the achieved event mix rather than asserting 5% at high rates.
- Low-disk local builds may reuse the pinned build stage and dependency cache when
  compiling unmodified baseline sources; compiler, Cargo.lock and release settings
  stay identical. Remove only run-owned disposable build volumes when needed.

- The handoff's literal local HS256 secret is shorter than the service's 32-byte
  minimum. Use `indus-mdload-disposable-secret-32bytes` in the source stack and
  observer; retain the authentication boundary unchanged.

## Phase 7 — prepared, not executed

Each following action needs explicit user authorization at that time. No AWS
inventory, pricing request, deployment or campaign is performed by this local work.

1. Read-only inventory: confirm live transport, service image digest, host/RDS
   classes and CloudWatch availability, using no secret values in the report.
2. Choose an isolated temporary EC2 target and RDS database matching those classes,
   with the source on a separate instance. Alternatively obtain a specifically
   approved window using a separate database. Never use the live database or stream.
   Prepare a regional estimate before authorization: hours × (two EC2 hourly prices
   + RDS hourly price) + provisioned storage + I/O + logs + transfer. A provisional
   planning allowance is $30 for an eight-hour campaign; this is a budget placeholder,
   not a retrieved price quote. Confirm actual pricing and a hard budget first.
3. Authorize the identical confirmation, soak and selected recovery stages. Record
   CPUCreditBalance for t3a/t4g, database I/O, commit latency and network timing.
4. Teardown checklist: stop synthetic traffic, export evidence, remove only temporary
   instances/databases, snapshots, disks, security groups and logs authorized for the
   campaign, verify no billable campaign resources remain, and record completion.
5. Add separately labelled AWS results next to the local baseline. Never point a
   live service at this source or inject synthetic prices into production data.
