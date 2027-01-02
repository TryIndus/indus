#!/usr/bin/env bash
# One-command speed test: start one local stack, ramp the event rate until the pipeline
# stops keeping up, then print the sustained limit, latency, bottleneck and a data check.
set -euo pipefail
root=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
dir="$root/scripts/market-data-load"

usage() {
  cat <<'USAGE'
Usage: scripts/market-data-load/speedtest.sh [options]

  --transport postgres|kafka  Event transport to test (default: postgres, as production)
  --generator-only            Measure the load generator alone against a null consumer
  --service-cpus N            Dedicated cores for market-data (default 1)
  --db-cpus N                 Dedicated cores for PostgreSQL (default 1)
  --unconstrained             Remove CPU pinning and all limits (not comparable across machines)
  --db-latency-ms N           Add N ms of service-to-database latency (approximates RDS)
  --start-rate N              First step in events/s (default 200)
  --max-rate N                Highest rate to try (default 50000)
  --step-seconds N            Seconds per step (default 15)
  --confirm-seconds N         Seconds the final rate must hold (default 90)
  --prefill N                 Store N earlier events first, so indexes have a realistic size (default 0)
  --p99-ms N                  Schedule-to-commit p99 limit for a step to pass (default 1000)
  --hot                       Zipf hot-symbol mix instead of uniform
  --max-minutes N             Stop ramping after N minutes (default 15)

The standard layout gives market-data, PostgreSQL, the Kafka broker and the load tools
separate cores, so the test needs 4 cores by default and never shares one between them.
USAGE
}

transport=postgres generator_only=false profile=standard latency=0 service_cpus=1 db_cpus=1 prefill=0
while (( $# )); do
  case $1 in
    --transport) transport=${2:?}; shift 2 ;;
    --generator-only) generator_only=true; shift ;;
    --service-cpus) service_cpus=${2:?}; shift 2 ;;
    --db-cpus) db_cpus=${2:?}; shift 2 ;;
    --unconstrained) profile=unconstrained; shift ;;
    --db-latency-ms) latency=${2:?}; shift 2 ;;
    --start-rate) export MDLOAD_START_RATE=${2:?}; shift 2 ;;
    --max-rate) export MDLOAD_MAX_RATE=${2:?}; shift 2 ;;
    --step-seconds) export MDLOAD_STEP_SECONDS=${2:?}; shift 2 ;;
    --confirm-seconds) export MDLOAD_CONFIRM_SECONDS=${2:?}; shift 2 ;;
    --prefill) prefill=${2:?}; shift 2 ;;
    --p99-ms) export MDLOAD_P99_MS=${2:?}; shift 2 ;;
    --hot) export MDLOAD_HOT=true; shift ;;
    --max-minutes) export MDLOAD_MAX_MINUTES=${2:?}; shift 2 ;;
    -h|--help) usage; exit 0 ;;
    *) echo "Unknown option: $1" >&2; usage >&2; exit 64 ;;
  esac
done
if [[ $transport != postgres && $transport != kafka ]]; then echo "--transport must be postgres or kafka" >&2; exit 64; fi
if ! [[ $latency =~ ^[0-9]+$ ]]; then echo "--db-latency-ms must be a whole number" >&2; exit 64; fi
if ! [[ $service_cpus =~ ^[1-9][0-9]*$ && $db_cpus =~ ^[1-9][0-9]*$ ]]; then
  echo "--service-cpus and --db-cpus must be whole numbers of at least 1" >&2; exit 64
fi
if ! [[ $prefill =~ ^(0|[1-9][0-9]*)$ ]]; then echo "--prefill must be a whole number" >&2; exit 64; fi
min_free_gb=${MDLOAD_MIN_FREE_GB:-10}
if ! [[ $min_free_gb =~ ^[1-9][0-9]*$ ]]; then echo "MDLOAD_MIN_FREE_GB must be a whole number of at least 1" >&2; exit 64; fi
min_free_kb=$((min_free_gb * 1048576))

if ! docker info >/dev/null 2>&1; then echo "Docker is not running. Start Docker Desktop and try again." >&2; exit 1; fi
for image in indus-mdload:local indus-mdload-market-data:local; do
  if ! docker image inspect "$image" >/dev/null 2>&1; then
    echo "Missing local image $image. Build it first: scripts/market-data-load/build.sh" >&2; exit 1
  fi
done
for port in 25432 29092 28081 28090 28474; do
  if lsof -nP -iTCP:"$port" -sTCP:LISTEN >/dev/null 2>&1; then
    echo "Port $port is in use; stop that process or stack first (this script will not touch it)." >&2; exit 1
  fi
done
free_kb=$(df -Pk "$root" | awk 'NR==2 {print $4}')
# A stored event takes about 1 KiB with its indexes and journal entry.
if (( free_kb < min_free_kb + prefill )); then
  echo "Less than $(( (min_free_kb + prefill) / 1048576 )) GiB of disk free; not starting." >&2; exit 1
fi

export COMPOSE_PROJECT_NAME=indus-mdload
export MDLOAD_TRANSPORT=$transport MDLOAD_PROFILE=$profile MDLOAD_LATENCY_MS=$latency MDLOAD_GENERATOR_ONLY=$generator_only
export MDLOAD_SYMBOLS=${MDLOAD_SYMBOLS:-$(docker run --rm indus-mdload:local symbols)}
suffix=$transport
if [[ $generator_only == true ]]; then suffix=generator; fi
export MDLOAD_RUN_DIR=${MDLOAD_RUN_DIR:-"$dir/runs/speedtest-$(date -u +%Y%m%dT%H%M%SZ)-$suffix"}
if [[ $MDLOAD_RUN_DIR != /* || -e $MDLOAD_RUN_DIR ]]; then
  echo "MDLOAD_RUN_DIR must be an absolute path that does not exist yet" >&2; exit 64
fi
mkdir -p "$MDLOAD_RUN_DIR"

cpus=$(docker info --format '{{.NCPU}}')
if [[ $profile == unconstrained ]]; then
  export MDLOAD_DB_CPUS=0 MDLOAD_DB_MEMORY=0 MDLOAD_SOURCE_CPUS=0 MDLOAD_TARGET_CPUS=0 MDLOAD_TARGET_MEMORY=0 MDLOAD_BROKER_CPUS=0
  export MDLOAD_TARGET_CPUSET="" MDLOAD_DB_CPUSET="" MDLOAD_BROKER_CPUSET="" MDLOAD_SOURCE_CPUSET="" MDLOAD_TOOL_CPUSET="" MDLOAD_PROXY_CPUSET=""
  export MDLOAD_TARGET_CPU_BUDGET=$cpus MDLOAD_DB_CPU_BUDGET=$cpus
else
  # Cores in order: market-data, PostgreSQL, Kafka broker, load tools.
  needed=$((service_cpus + db_cpus + 2))
  if (( cpus < needed )); then
    echo "This layout needs $needed CPUs and Docker has $cpus. Use a larger machine or fewer dedicated cores." >&2; exit 1
  fi
  export MDLOAD_TARGET_CPUS=$service_cpus MDLOAD_DB_CPUS=$db_cpus MDLOAD_BROKER_CPUS=1 MDLOAD_SOURCE_CPUS=1
  export MDLOAD_TARGET_CPU_BUDGET=$service_cpus MDLOAD_DB_CPU_BUDGET=$db_cpus
  export MDLOAD_TARGET_CPUSET="0-$((service_cpus - 1))"
  export MDLOAD_DB_CPUSET="$service_cpus-$((service_cpus + db_cpus - 1))"
  export MDLOAD_BROKER_CPUSET=$((service_cpus + db_cpus))
  tools=$((service_cpus + db_cpus + 1))
  export MDLOAD_SOURCE_CPUSET=$tools MDLOAD_TOOL_CPUSET=$tools MDLOAD_PROXY_CPUSET=$tools
fi
# The latency proxy sits in the database path only when latency was asked for.
export MDLOAD_DB_HOST=postgres
if (( latency > 0 )); then export MDLOAD_DB_HOST=toxiproxy; fi

compose=(docker compose -p indus-mdload -f "$dir/compose.yaml")
if [[ $transport == kafka ]]; then compose+=(--profile kafka); fi
if [[ $generator_only == true ]]; then compose+=(--profile sink); fi

# shellcheck disable=SC2317,SC2329 # invoked by the EXIT trap
cleanup() {
  if [[ -n ${sampler_pid:-} ]]; then kill "$sampler_pid" 2>/dev/null || true; wait "$sampler_pid" 2>/dev/null || true; fi
  "${compose[@]}" logs --no-color > "$MDLOAD_RUN_DIR/containers.log" 2>&1 || true
  "${compose[@]}" down -v --remove-orphans > "$MDLOAD_RUN_DIR/cleanup.log" 2>&1 || true
}
trap cleanup EXIT
trap 'exit 130' INT TERM

echo "Starting the local stack ($transport, $profile)…"
docker info --format '{{json .}}' > "$MDLOAD_RUN_DIR/docker-info.json"
git -C "$root" rev-parse HEAD > "$MDLOAD_RUN_DIR/commit.txt"
"${compose[@]}" config > "$MDLOAD_RUN_DIR/compose-resolved.yaml"
docker image inspect indus-mdload:local indus-mdload-market-data:local > "$MDLOAD_RUN_DIR/images.json"
"${compose[@]}" up -d --wait postgres toxiproxy source > "$MDLOAD_RUN_DIR/startup.log" 2>&1
for ((attempt=0; attempt<30; attempt++)); do
  if curl -fsS http://127.0.0.1:28474/version >/dev/null 2>&1; then break; fi
  sleep 1
done
curl -fsS -X POST http://127.0.0.1:28474/proxies -H 'Content-Type: application/json' \
  -d '{"name":"database","listen":"0.0.0.0:5432","upstream":"postgres:5432"}' > "$MDLOAD_RUN_DIR/proxy.json"
if (( latency > 0 )); then
  curl -fsS -X POST http://127.0.0.1:28474/proxies/database/toxics -H 'Content-Type: application/json' \
    -d "{\"name\":\"db-latency\",\"type\":\"latency\",\"stream\":\"downstream\",\"attributes\":{\"latency\":$latency}}" > "$MDLOAD_RUN_DIR/latency.json"
fi
if [[ $generator_only == true ]]; then
  "${compose[@]}" up -d sink >> "$MDLOAD_RUN_DIR/startup.log" 2>&1
  sleep 2
else
  if [[ $transport == kafka ]]; then
    "${compose[@]}" up -d --wait redpanda >> "$MDLOAD_RUN_DIR/startup.log" 2>&1
    "${compose[@]}" run --rm redpanda-init >> "$MDLOAD_RUN_DIR/startup.log" 2>&1
  fi
  start_service() {
    "${compose[@]}" up -d market-data >> "$MDLOAD_RUN_DIR/startup.log" 2>&1
    for ((attempt=0; attempt<90; attempt++)); do
      # Readiness does not wait for the feeds, and events sent before they subscribe are lost.
      if curl -fsS http://127.0.0.1:28081/health/ready 2>/dev/null > "$MDLOAD_RUN_DIR/ready.json" \
        && jq -e '.upstream == "ready"' "$MDLOAD_RUN_DIR/ready.json" >/dev/null; then return; fi
      sleep 1
    done
    echo "market-data did not become ready; see $MDLOAD_RUN_DIR/containers.log" >&2; exit 1
  }
  start_service
  if (( prefill > 0 )); then
    # The service has created the schema. It stays down meanwhile, so it does not stream these rows.
    echo "Storing $prefill earlier events…"
    "${compose[@]}" stop market-data >> "$MDLOAD_RUN_DIR/startup.log" 2>&1
    chunk=1000000
    for ((first=1; first<=prefill; first+=chunk)); do
      last=$((first + chunk - 1)); if (( last > prefill )); then last=$prefill; fi
      "${compose[@]}" exec -T postgres psql -q -U mdload -d mdload -v ON_ERROR_STOP=1 \
        -v first="$first" -v last="$last" -v total="$prefill" -v transport="$transport" -v symbols="$MDLOAD_SYMBOLS" \
        < "$dir/prefill.sql" >> "$MDLOAD_RUN_DIR/startup.log" 2>&1
    done
    "${compose[@]}" exec -T postgres psql -q -U mdload -d mdload -v ON_ERROR_STOP=1 \
      -c 'VACUUM (ANALYZE)' -c 'CHECKPOINT' >> "$MDLOAD_RUN_DIR/startup.log" 2>&1
    start_service
  fi
fi

# Container stats feed the live display; the watchdog stops the source on unsafe conditions.
abort() {
  printf '%s\n' "$1" > "$MDLOAD_RUN_DIR/abort.txt"
  curl -fsS -X POST http://127.0.0.1:28090/stop >/dev/null 2>&1 || true
}
sampler() {
  local ids sample free mem
  while true; do
    ids=$("${compose[@]}" ps -q 2>/dev/null | tr '\n' ' ')
    # shellcheck disable=SC2086
    sample=$(docker stats --no-stream --format '{{json .}}' $ids 2>/dev/null \
      | jq -c --argjson at "$(date +%s)" '{at:$at,name:.Name,cpu:((.CPUPerc|rtrimstr("%")|tonumber)? // 0),mem:((.MemPerc|rtrimstr("%")|tonumber)? // 0)}' 2>/dev/null || true)
    if [[ -n $sample ]]; then printf '%s\n' "$sample" >> "$MDLOAD_RUN_DIR/stats.jsonl"; fi
    free=$(df -Pk "$root" | awk 'NR==2 {print $4}')
    if (( free < min_free_kb )); then abort "host disk fell below $min_free_gb GiB"; fi
    mem=$(printf '%s\n' "$sample" | jq -s '[.[] | select(.name | contains("market-data")) | .mem] | max // 0' 2>/dev/null || echo 0)
    if awk "BEGIN {exit !($mem > 90)}"; then abort "market-data memory above 90% of its limit"; fi
    sleep 1
  done
}
sampler > "$MDLOAD_RUN_DIR/sampler.log" 2>&1 & sampler_pid=$!

set +e
"${compose[@]}" run --rm -T speedtest 2>&1 | tee "$MDLOAD_RUN_DIR/speedtest.log"
status=${PIPESTATUS[0]}
set -e
exit "$status"
