# Market-data local baseline

Measurement is in progress; no throughput limit or production capacity claim is
established by this document yet. The local campaign uses a shared laptop and
Redpanda, not MSK. Raw run artifacts are kept under the ignored
`scripts/market-data-load/runs/` directory.

The implementation separates source socket writes, transport acknowledgements,
durable PostgreSQL inserts and observed SSE delivery. The completed report must
cite exact run directories, image IDs, commits, host/VM resources, achieved mix,
latency counts, backlog/resource curves, reconciliation and recovery outcomes.

The load branch `perf/market-data-load` depends on `perf/market-data-metrics`.
