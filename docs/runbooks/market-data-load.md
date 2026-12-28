# Market-data capacity benchmark

## What it answers

How many market events per second the pipeline stores durably, on a stated amount of
hardware. A synthetic Alpaca-compatible feed drives the real `market-data` service, which
writes to a real PostgreSQL, either directly or through Kafka (Redpanda locally).

| Command | Use |
| --- | --- |
| `scripts/market-data-load/build.sh` | Build the two local images. Run it again after code changes. |
| `scripts/market-data-load/benchmark.sh` | Repeated runs with a median, a range and a citable line. |
| `scripts/market-data-load/speedtest.sh` | One run with live output. |
| `scripts/market-data-load/smoke.sh` | Correctness check at 50 events/s with field-by-field reconciliation. |

Only Docker, `jq` and Bash are needed. Everything runs in the `indus-mdload` Compose
project, which is removed with its volumes on exit. Never point the feed at a live
service or database, and never run it on a host that serves production.

## Standard conditions

A throughput number means nothing without its hardware, so each run uses the same layout:

| Container | Dedicated cores | Memory limit |
| --- | ---: | ---: |
| `market-data` | 1 | 1 GiB |
| PostgreSQL 17.10, default durability, 256 MiB shared buffers | 1 | 1 GiB |
| Redpanda v25.2.1, one partition per topic (Kafka runs only) | 1 | 512 MiB for the broker |
| Load feed and controller | 1 | none |

No two rows share a core, so Docker needs at least 4 CPUs; the script refuses to start
with fewer. The service talks to PostgreSQL directly unless `--db-latency-ms` is set.
The workload is 200 symbols, stocks and cryptocurrency, mostly quotes, with a fixed seed.

Three figures make results comparable:

- **Stored events per second** on that layout, the headline figure.
- **Events per second per service core used**, from the average CPU the service consumed.
- **Events per serial commit.** Before the ramp, one connection commits single rows for five
  seconds. Dividing by that rate removes most of the difference between fast and slow disks.

`--prefill N` stores N earlier events before the ramp, so every run starts with indexes of a
realistic size instead of an empty database. The GitHub workflow uses 10 million. State the
number with the result: writes can slow down as tables grow, and an empty database hides it.

To see whether more hardware helps, repeat with `--service-cpus 2` or `--db-cpus 2` on a
machine with enough cores. An unchanged result means the limit is not CPU.

## Where to run it

**On GitHub.** Add the `benchmark` label to a pull request, or start **Market-data
benchmark** from the Actions tab once the workflow is on `main`. It never starts by itself.
The result is on the run's summary page and in its artifact. Hosted runners are shared
virtual machines, so read the range as well as the median.

**On a local machine.** Close other heavy programs first and leave the machine alone
during the run. The script needs 10 GiB of free disk (`MDLOAD_MIN_FREE_GB` changes this), plus about
1 GiB for each million pre-filled events.

```bash
scripts/market-data-load/build.sh
scripts/market-data-load/benchmark.sh
```

**On a cloud machine.** Use a temporary Linux instance with at least 4 vCPUs that is not
burstable, install Docker and `jq`, clone the repository and run the same two commands.
Set `MDLOAD_HOST_LABEL` to the instance type so that the report names it. Copy
`scripts/market-data-load/runs/` off the instance before terminating it.

A single speed test takes about 6 to 15 minutes, so the default six runs can take over an hour.

## How a speed test decides

1. The rate doubles from `--start-rate` until a step fails or `--max-rate` is reached. Each
   step lasts `--step-seconds` (default 15), and its first seconds are ignored.
2. A step passes when the feed sent at least 97% of the rate, the database stored at least
   97% of what was sent, the backlog grew by no more than 3% of the events sent, p99 latency
   stayed under `--p99-ms` (default 1000), and there were no retries, reconnects,
   rejections, duplicates or restarts.
3. A failed step is repeated once after the backlog drains, so one noisy second cannot end
   the test.
4. The tool narrows the gap between the best pass and the first failure to 10%, then
   confirms the rate by holding it for `--confirm-seconds` (default 90). At high write rates
   PostgreSQL checkpoints about every 30 seconds and slows down each time, which a short
   step can miss. If the rate does not hold, the tool steps down 10% and tries again, up to
   10 times.
5. After a final drain it compares events sent with events stored. An event counts as stored
   only when it has both an identity row and a quote or bar. Event IDs are unique, so any
   difference is an unaccounted event.

Latency runs from a quote's scheduled send time to the commit timestamp of the transaction
that stored it, so it includes the feed, the queue, the transport and every insert.
PostgreSQL takes that timestamp just before the final log flush, so one flush is not included;
`calibration.serial_commits_per_s` in `speedtest.json` shows how long a flush takes.
About 200 rows a second are sampled. The likely bottleneck is inferred from container CPU
and queue depth; it is a pointer, not a profile. Each step also records batch sizes, blocks
read and write-ahead log bytes per event; the last should stay flat as tables grow. If the feed itself falls short, the run
says so and the result is a lower bound. `--generator-only` measures the feed alone.

## Quoting a result

`summary.md` marks a result citable only when there were at least three runs on the
standard layout, on committed code, and every run confirmed a rate and stored every event
it sent. Quote it with its transport and hardware. It is a benchmark of this pipeline with
synthetic data, not traffic that production has served.

## Safety

The scripts check ports 25432, 29092, 28081, 28090 and 28474 and free disk before starting.
A run stops itself if free disk falls below the limit or service memory exceeds 90%.
`Ctrl+C` stops the run and removes its containers and volumes. Results stay in
`scripts/market-data-load/runs/`, which Git ignores.

## Audited single rate

`run.sh` holds one rate and reconciles every event ID, every bar and a sample of quote
fields against a ledger of successful sends:

```bash
MDLOAD_TRANSPORT=postgres MDLOAD_RATE=50 MDLOAD_SECONDS=60 scripts/market-data-load/run.sh
```

It uses its own resource defaults (2 CPUs each for the service and PostgreSQL), so do not
compare its figures with the benchmark. `smoke.sh` wraps it for both transports and also
checks authenticated SSE delivery and reconnects with a cursor.

## Tests

Continuous integration runs ShellCheck, formatting, Clippy and the tests for the load
tools in the **Rust market data** job. The integration test needs `TEST_DATABASE_URL` for a
disposable PostgreSQL; it creates its own database, drops it, and fails rather than skips
when the server is missing.
