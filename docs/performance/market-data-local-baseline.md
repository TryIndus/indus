# Market-data local MVP validation

## Result and scope

The load-testing MVP is implemented and validated for both transports. Each final
smoke run sent and durably reconciled **1,500 events**, with **zero missing,
unexpected or field-mismatched rows**. Both authenticated SSE routes delivered
events and reconnected using a cursor. These are correctness results, not confirmed
capacity limits or production acceptance.

The full capacity bracket, three-run confirmation, instrumentation overhead,
30-minute soak, variants, and live F1–F9 recovery matrix are deferred under the
revised MVP scope. No highest confirmed rate is claimed. `campaign.sh` and recovery
controls are experimental scaffolding; they have not completed end-to-end validation.

## Reproduce

Build the local images using `scripts/market-data-load/build.sh`, then run:

```bash
scripts/market-data-load/smoke.sh
```

The smoke command skips the quiet-host wait, runs two symbols at 50 events/s for
30 seconds per transport, and checks exact reconciliation, stock and slash-delimited
crypto delivery, cursor reconnects, and positive pipeline metrics. Its correctness
assertions are separate from the stricter performance verdict.

Final raw artifacts: `scripts/market-data-load/runs/smoke-20261102T204643Z/`, with
`postgres/` and `kafka/` subdirectories. They are gitignored and remain local.

## Correctness evidence

| Check | PostgreSQL direct | Kafka / Redpanda |
| --- | ---: | ---: |
| Scheduled events | 1500 | 1500 |
| Successful source sends | 1500 | 1500 |
| Durable PostgreSQL matches | 1500 | 1500 |
| Missing / unexpected / field mismatches | 0 / 0 / 0 | 0 / 0 / 0 |
| AAPL SSE deliveries | 756 | 1049 |
| BTC/USD SSE deliveries | 744 | 451 |
| Cursor reconnects, AAPL / BTC/USD | 2 / 2 | 1 / 1 |
| Bars / quotes | 2 / 1498 | 2 / 1498 |
| Unsent events | 0 | 0 |
| Performance verdict | FAIL | PASS |

The direct run's performance verdict failed because source lateness p99 was
78.44 ms, above the 50 ms threshold. Kafka's short plateau passed. The shared host
was busy, and earlier attempts also contained source scheduling stalls, execution
gaps and a Docker restart. Neither short run establishes a throughput limit.

All final runs exposed nonzero ingestion, publication, persistence, upstream-frame,
batch-size and publish-duration measurements. Queue capacity remained 256. Direct
fanout reported 1,500 rows and cursor 1,500; Kafka consumer persistence recorded
1,500 duration observations. Kafka group-lag snapshots were collected separately.

The earlier isolated observer challenge explicitly produced `slow_consumer`:
`scripts/market-data-load/runs/campaign-20261102T100358Z/postgres-observer-challenge/slow-observer.json`.
It used a separate two-symbol workload and is excluded from capacity comparisons.
Malformed and poison payload regeneration is unit-tested; the full live recovery
matrix is deferred.

## Observed smoke latencies

Milliseconds, from source successful-send ledger to database insert or observer
receipt. Event market timestamps are never used as latency clocks. These values
include shared-host interference and are not performance acceptance claims.

| Transport / path | Samples | p50 | p95 | p99 | Max |
| --- | ---: | ---: | ---: | ---: | ---: |
| postgres / insert | 1500 | 19.89 | 503.67 | 889.16 | 1003.44 |
| postgres / SSE | 1500 | 202.69 | 734.00 | 1085.58 | 1242.69 |
| kafka / insert | 1500 | 34.46 | 159.04 | 237.94 | 518.26 |
| kafka / SSE | 1500 | 18.69 | 137.56 | 217.82 | 325.07 |

Per-second send/insert counts and backlog inputs are in `reconcile.json`;
resources, journal lag and histogram bucket bounds are in `evidence.json`;
frame sizes and source lateness are in `source-summary.json`. Source-to-observer
and PostgreSQL clock probes are in `clock.json`. Kafka acknowledgements, durable
inserts and live delivery are distinct observations; Kafka fanout precedes the
database commit.

## Labels and implementation boundaries

- Environment: **laptop, shared**, Docker Desktop, Linux aarch64 VM, eight CPUs,
  4,106,604,544 bytes memory. This does not reproduce t3a AMD64, burst credits,
  EBS, RDS I/O or an availability-zone network.
- Profile: `prod-shaped`; target two CPUs / 1 GiB, PostgreSQL two CPUs / 1 GiB,
  source one CPU. Target affinity 0–1; source affinity 6. No injected DB latency.
- Source: seed 42, two symbols (`AAPL`, `BTC/USD`), uniform for direct and Zipf
  s=1.2 for Kafka, frame maximum 10, realistic minute-aligned bars. The achieved
  mix is reported above; the bar cap prevents maintaining a nominal 5% mix here.
- Observer: two normal authenticated streams. The separate gap challenge added
  one deliberately slow observer.
- PostgreSQL 17.10; Kafka tests use **Redpanda v25.2.1**, one partition per topic,
  `--smp=1 --memory=512M`. These are not MSK results.
- Service instrumentation commit: `9e30c0f`; unmodified baseline: `c03faf1`.
  Final smoke runs used harness code at `5e62cd9` plus the MVP orchestration patch
  committed with this report. Raw `compose-resolved.json`, image metadata and
  `mvp-orchestration.patch` preserve the run configuration and patch.
- Local service image content ID:
  `sha256:809cc331d610e6d525fea0c52560c9f8e3497382ed5ce326519311f2abc0286f`.
- Local mdload image content ID:
  `sha256:17122246c8a4892f46618623a337289d55f36a20b607046fc3b97443df735d57`.
  Local builds have image content IDs, rather than published registry manifests.
- Frame payload median: 139 bytes in the direct smoke and 138 bytes in Kafka;
  p99 279 and 141 bytes respectively. Full distributions and sample counts are
  in `source-summary.json`.

The checked-in optimized runtime and production GitOps configuration select
PostgreSQL transport. Live configuration was not inspected. Migrations and startup
maintenance create monthly partitions plus defaults, confirmed in the disposable
catalog; the handoff's default-only statement was inaccurate. The handoff's short
local JWT secret was replaced with a disposable value meeting the existing
32-byte minimum. No production validation or security rule was weakened.

## Verification and remaining work

Passed:

- Service formatting, Clippy with warnings denied, 29 library tests and six
  integration tests, including real disposable PostgreSQL and Redpanda; release
  image build and readiness. Service code is unchanged since that verification.
- Load crate formatting check, Clippy with warnings denied, six unit tests and
  the required disposable-PostgreSQL integration test. Coverage includes 100,000
  generated events per bar mode, deterministic IDs, valid constraints, ledger
  accounting, concurrent JSONL writes, all plateau thresholds, exact fault
  payload regeneration, duplicates, missing/unexpected rows, field corruption
  and a malformed final item.
- Both end-to-end MVP smoke paths, pipeline metric observations, shell syntax,
  ShellCheck, Compose configuration, documentation links and relative agent symlink.
- Test stacks and their data volumes removed; raw evidence and task-owned build
  caches preserved. No AWS access, production mutations, pushes or PRs occurred.

`scripts/verify-market-data.sh` was not invoked verbatim because host Cargo is
unavailable. Its Cargo steps ran in the pinned Rust container and its Compose
steps used `indus-mdload-verify`, without editing the verification script.
`bun run test:phase3` was not run in the narrowed MVP scope: it starts the unrelated
Rails, Temporal and object-storage platform, whose production boundaries did not
change here.

Deferred: capacity/overhead confirmation, complete distributions and resource
variants, soak, live F1–F9 matrix, full cross-service application verification,
and Phase 7 AWS work. The [runbook](../runbooks/market-data-load.md) contains the
unexecuted AWS plan and explicit authorization boundary.

Code-inspection candidates for later experiments are batching serialized direct
transactions while preserving journal order, pipelining Kafka deliveries within
transactions, batching contiguous consumer persistence/offset commits, and measuring
journal pagination above 4,000 rows/s. Poison-event admission/quarantine requires a
separate reliability design. None is implemented or claimed as a measured bottleneck.

The local branch `perf/market-data-load` depends on `perf/market-data-metrics`.
