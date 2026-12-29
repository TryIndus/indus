#!/usr/bin/env bash
set -euo pipefail
root=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
dir="$root/scripts/market-data-load"
export COMPOSE_PROJECT_NAME=indus-mdload
export MDLOAD_TRANSPORT=${MDLOAD_TRANSPORT:-postgres}
export MDLOAD_PROFILE=${MDLOAD_PROFILE:-prod-shaped}
export MDLOAD_SYMBOLS=${MDLOAD_SYMBOLS:-$(docker run --rm indus-mdload:local symbols)}
export MDLOAD_RUN_DIR=${MDLOAD_RUN_DIR:-"$dir/runs/$(date -u +%Y%m%dT%H%M%SZ)-$MDLOAD_TRANSPORT"}
mkdir -p "$MDLOAD_RUN_DIR"
if [[ ${MDLOAD_BASELINE:-false} == true ]]; then touch "$MDLOAD_RUN_DIR/baseline-db-only"; fi
compose=(docker compose -p indus-mdload -f "$dir/compose.yaml")
if [[ $MDLOAD_TRANSPORT == kafka ]]; then compose+=(--profile kafka); fi
if [[ $MDLOAD_PROFILE == unconstrained ]]; then
  export MDLOAD_DB_CPUS=0 MDLOAD_DB_MEMORY=0 MDLOAD_SOURCE_CPUS=0 MDLOAD_TARGET_CPUS=0 MDLOAD_TARGET_MEMORY=0 MDLOAD_BROKER_CPUS=0
  export MDLOAD_SOURCE_CPUSET="" MDLOAD_TARGET_CPUSET=""
fi
cpus=$(docker info --format '{{.NCPU}}')
if (( cpus < 7 )); then export MDLOAD_SOURCE_CPUSET="" MDLOAD_TARGET_CPUSET=""; fi
cleanup() {
  if [[ -n ${sampler_pid:-} ]]; then kill "$sampler_pid" 2>/dev/null || true; wait "$sampler_pid" 2>/dev/null || true; fi
  if [[ -n ${fault_pid:-} ]]; then kill "$fault_pid" 2>/dev/null || true; fi
  curl -fsS -X POST http://127.0.0.1:28090/stop >/dev/null 2>&1 || true
  if [[ ${source_exported:-false} != true ]]; then
    "${compose[@]}" stop source >/dev/null 2>&1 || true
    local_source_id=$("${compose[@]}" ps -a -q source 2>/dev/null || true)
    if [[ -n $local_source_id ]]; then docker cp "$local_source_id:/run-output/." "$MDLOAD_RUN_DIR/" >/dev/null 2>&1 || true; fi
  fi
  "${compose[@]}" logs --no-color > "$MDLOAD_RUN_DIR/containers.log" 2>&1 || true
  "${compose[@]}" down -v --remove-orphans > "$MDLOAD_RUN_DIR/cleanup.log" 2>&1 || true
}
trap cleanup EXIT
trap 'exit 130' INT TERM
for port in 25432 29092 28081 28090 28474; do
  if lsof -nP -iTCP:"$port" -sTCP:LISTEN >/dev/null 2>&1; then echo "Port $port in use; leaving existing resources alone" >&2; trap - EXIT; exit 1; fi
done
free_kb=$(df -Pk "$root" | awk 'NR==2 {print $4}')
if (( free_kb < 10485760 )); then echo 'Disk below 10 GiB; not starting' >&2; exit 1; fi
# Noise gate: at most five minutes, then label the plateau noisy instead of claiming isolation.
load_value() { uptime | awk -F'load averages?: ' '{print $2}' | awk '{gsub(",","",$1); print $1}'; }
noise_deadline=$((SECONDS+${MDLOAD_NOISE_WAIT_SECONDS:-300}))
load=$(load_value)
while awk "BEGIN {exit !($load > 4)}" && (( SECONDS<noise_deadline )); do
  sleep 2
  load=$(load_value)
done
printf '%s\n' "$load" > "$MDLOAD_RUN_DIR/start-load.txt"
docker info --format '{{json .}}' > "$MDLOAD_RUN_DIR/docker-info.json"
docker system df > "$MDLOAD_RUN_DIR/docker-disk.txt"
git -C "$root" rev-parse HEAD > "$MDLOAD_RUN_DIR/commit.txt"
"${compose[@]}" config > "$MDLOAD_RUN_DIR/compose-resolved.yaml"
"${compose[@]}" config --format json > "$MDLOAD_RUN_DIR/compose-resolved.json"
docker image inspect indus-mdload:local "${MDLOAD_SERVICE_IMAGE:-indus-mdload-market-data:local}" > "$MDLOAD_RUN_DIR/images.json"
"${compose[@]}" up -d --wait postgres toxiproxy source
for ((attempt=0; attempt<30; attempt++)); do
  if curl -fsS http://127.0.0.1:28474/version >/dev/null; then break; fi
  sleep 1
done
curl -fsS -X POST http://127.0.0.1:28474/proxies -H 'Content-Type: application/json' -d '{"name":"database","listen":"0.0.0.0:5432","upstream":"postgres:5432"}' > "$MDLOAD_RUN_DIR/proxy.json"
if [[ $MDLOAD_TRANSPORT == kafka ]]; then
  "${compose[@]}" up -d --wait redpanda
  "${compose[@]}" run --rm redpanda-init
fi
"${compose[@]}" up -d market-data
for ((attempt=0; attempt<90; attempt++)); do
  # Readiness does not wait for the feeds, and events sent before they subscribe are lost.
  if curl -fsS http://127.0.0.1:28081/health/ready | jq -e '.upstream == "ready"' >/dev/null; then break; fi
  sleep 1
done
curl -fsS http://127.0.0.1:28081/health/ready > "$MDLOAD_RUN_DIR/ready.json"
jq -e '.upstream == "ready"' "$MDLOAD_RUN_DIR/ready.json" >/dev/null
"${compose[@]}" up -d observer collector
if [[ ${MDLOAD_SLOW_OBSERVER:-false} == true ]]; then
  "${compose[@]}" run -d --rm --name indus-mdload-slow-observer mdload slow-observer
fi
# Probe the three processes' shared wall clock; RTT bounds interpretation of skew.
"${compose[@]}" exec -T observer entrypoint clock
probe_start=$(date +%s)
curl -fsS http://127.0.0.1:28090/status > "$MDLOAD_RUN_DIR/clock-source.json"
"${compose[@]}" exec -T postgres psql -U mdload -d mdload -Atc 'SELECT extract(epoch FROM clock_timestamp())' > "$MDLOAD_RUN_DIR/clock-postgres.txt"
printf '%s %s\n' "$probe_start" "$(date +%s)" > "$MDLOAD_RUN_DIR/clock-host.txt"
rate=${MDLOAD_RATE:-50}; seconds=${MDLOAD_SECONDS:-60}; warmup=${MDLOAD_WARMUP:-0}
jq -n --argjson rate "$rate" --argjson seconds "$seconds" --argjson warmup "$warmup" --argjson hot "${MDLOAD_HOT:-false}" --argjson historical "${MDLOAD_HISTORICAL:-false}" --argjson frame_max "${MDLOAD_FRAME_MAX:-10}" --argjson symbols "${MDLOAD_SYMBOL_COUNT:-200}" --argjson bar_percent "${MDLOAD_BAR_PERCENT:-5}" --arg fault "${MDLOAD_FAULT:-}" '{symbols:$symbols,rate:$rate,seconds:$seconds,warmup:$warmup,hot:$hot,historical:$historical,frame_max:$frame_max,bar_percent:$bar_percent,fault:$fault}' > "$MDLOAD_RUN_DIR/request.json"
if [[ ${MDLOAD_LATENCY_MS:-0} != 0 ]]; then
 curl -fsS -X POST http://127.0.0.1:28474/proxies/database/toxics -H 'Content-Type: application/json' -d "{\"name\":\"baseline-latency\",\"type\":\"latency\",\"stream\":\"downstream\",\"attributes\":{\"latency\":$MDLOAD_LATENCY_MS}}" > "$MDLOAD_RUN_DIR/latency.json"
fi
curl -fsS -X POST http://127.0.0.1:28090/stage -H 'Content-Type: application/json' --data-binary "@$MDLOAD_RUN_DIR/request.json" > "$MDLOAD_RUN_DIR/stage.json"
# Keep the two-second host sampler independent of database safety checks.
resource_ids=()
while IFS= read -r container_id; do resource_ids+=("$container_id"); done < <("${compose[@]}" ps -q)
target_id=$("${compose[@]}" ps -q market-data)
resource_sampler() {
  local next_tick=$SECONDS sample remaining
  while true; do
    next_tick=$((next_tick+2))
    sample=$(date -u +%Y%m%dT%H%M%SZ)
    docker stats --no-stream --format '{{json .}}' "${resource_ids[@]}" > "$MDLOAD_RUN_DIR/stats-$sample.jsonl.tmp"
    mv "$MDLOAD_RUN_DIR/stats-$sample.jsonl.tmp" "$MDLOAD_RUN_DIR/stats-$sample.jsonl"
    printf '%s\n' "$MDLOAD_RUN_DIR/stats-$sample.jsonl" > "$MDLOAD_RUN_DIR/latest-stats-path.tmp"
    mv "$MDLOAD_RUN_DIR/latest-stats-path.tmp" "$MDLOAD_RUN_DIR/latest-stats-path"
    docker inspect --format '{"State":{{json .State}},"RestartCount":{{.RestartCount}}}' "$target_id" > "$MDLOAD_RUN_DIR/state-$sample.jsonl"
    uptime >> "$MDLOAD_RUN_DIR/host-load.txt"
    df -Pk "$root" >> "$MDLOAD_RUN_DIR/host-disk.txt"
    date +%s > "$MDLOAD_RUN_DIR/sampler-heartbeat.txt"
    remaining=$((next_tick-SECONDS))
    if (( remaining>0 )); then sleep "$remaining"; fi
  done
}
resource_sampler > "$MDLOAD_RUN_DIR/sampler.log" 2>&1 & sampler_pid=$!
started=$SECONDS; last_progress=$SECONDS; last_inserted=0; high_load_since=0; fault_pid=''
next_safety_tick=$SECONDS
fault=${MDLOAD_FAULT:-}
if [[ -n $fault ]]; then
  (
    sleep 10
    date -u +%FT%TZ > "$MDLOAD_RUN_DIR/fault-start.txt"
    case "$fault" in
      F1) curl -fsS -X POST http://127.0.0.1:28474/proxies/database -H 'Content-Type: application/json' -d '{"enabled":false}'; sleep 30; curl -fsS -X POST http://127.0.0.1:28474/proxies/database -H 'Content-Type: application/json' -d '{"enabled":true}' ;;
      F2) curl -fsS -X POST http://127.0.0.1:28474/proxies/database/toxics -H 'Content-Type: application/json' -d '{"name":"fault","type":"latency","stream":"downstream","attributes":{"latency":50}}'; sleep 60; curl -fsS -X DELETE http://127.0.0.1:28474/proxies/database/toxics/fault ;;
      F3) docker kill --signal KILL "$("${compose[@]}" ps -q market-data)"; "${compose[@]}" start market-data ;;
      F4) "${compose[@]}" restart market-data ;;
      F5) curl -fsS -X POST http://127.0.0.1:28090/disconnect ;;
      F6) "${compose[@]}" pause redpanda; sleep 30; "${compose[@]}" unpause redpanda ;;
      F7|F8|F9) : ;; # Source-owned scenarios are selected in the plan.
      *) echo "Unknown fault $fault" >&2; exit 1 ;;
    esac
    date -u +%FT%TZ > "$MDLOAD_RUN_DIR/fault-end.txt"
  ) > "$MDLOAD_RUN_DIR/fault.log" 2>&1 & fault_pid=$!
fi
while (( SECONDS-started < seconds+30 )); do
  next_safety_tick=$((next_safety_tick+2))
  if [[ $MDLOAD_TRANSPORT == kafka ]]; then
    "${compose[@]}" exec -T redpanda rpk group describe indus-mdload-writer -s > "$MDLOAD_RUN_DIR/kafka-lag-$(date +%s).txt" 2>&1 || true
  fi
  curl -fsS http://127.0.0.1:28090/status > "$MDLOAD_RUN_DIR/status.json" || true
  free_kb=$(df -Pk "$root" | awk 'NR==2 {print $4}')
  reason=''
  if (( free_kb < 10485760 )); then reason=disk_below_10GiB; fi
  volume_kb=$("${compose[@]}" exec -T postgres du -sk /var/lib/postgresql/data | awk '{print $1}')
  if (( volume_kb > 8388608 )); then reason=database_volume_above_8GiB; fi
  latest_stats=''
  if [[ -f "$MDLOAD_RUN_DIR/latest-stats-path" ]]; then latest_stats=$(cat "$MDLOAD_RUN_DIR/latest-stats-path"); fi
  max_mem=0
  if [[ -n $latest_stats ]]; then max_mem=$(jq -s '[.[] | select(.Name | contains("market-data")) | .MemPerc | rtrimstr("%") | tonumber] | max // 0' "$latest_stats"); fi
  if awk "BEGIN {exit !($max_mem > 90)}"; then reason=service_memory_above_90_percent; fi
  if [[ -f "$MDLOAD_RUN_DIR/metrics.jsonl" ]]; then
    last_metric=$(tail -1 "$MDLOAD_RUN_DIR/metrics.jsonl" | jq -r '.at_ns / 1000000000 | floor')
    if (( $(date +%s)-last_metric>30 )); then reason=telemetry_gap_above_30_seconds; fi
  elif (( SECONDS-started>30 )); then reason=telemetry_missing; fi
  inserted=$("${compose[@]}" exec -T postgres psql -U mdload -d mdload -Atc 'SELECT count(*) FROM market_data.consumed_events')
  sent=$(jq -r '.sent // 0' "$MDLOAD_RUN_DIR/status.json")
  if (( inserted > last_inserted )); then last_progress=$SECONDS; last_inserted=$inserted; fi
  if (( sent>inserted && SECONDS-last_progress>=15 )); then
    if [[ $fault == F9 ]]; then reason=expected_poison_stall; else reason=pipeline_stall; fi
  fi
  if [[ -f "$MDLOAD_RUN_DIR/sampler-heartbeat.txt" ]]; then
    last_resource=$(cat "$MDLOAD_RUN_DIR/sampler-heartbeat.txt")
    if (( $(date +%s)-last_resource>30 )); then reason=resource_telemetry_gap; fi
  elif (( SECONDS-started>30 )); then reason=resource_telemetry_missing; fi
  load=$(load_value)
  if awk "BEGIN {exit !($load > 12)}"; then
    if (( high_load_since==0 )); then high_load_since=$SECONDS; fi
    if (( SECONDS-high_load_since>60 )); then reason=host_overload; fi
  else high_load_since=0; fi
  if awk "BEGIN {exit !($load > 4)}"; then touch "$MDLOAD_RUN_DIR/host-noisy"; fi
  if [[ -n $reason ]]; then printf '%s\n' "$reason" > "$MDLOAD_RUN_DIR/abort.txt"; break; fi
  # The source's monotonic scheduler owns completion. Shell SECONDS is rounded.
  if jq -e '.running==false' "$MDLOAD_RUN_DIR/status.json" >/dev/null; then break; fi
  remaining=$((next_safety_tick-SECONDS))
  if (( remaining>0 )); then sleep "$remaining"; fi
done
if jq -e '.running==true' "$MDLOAD_RUN_DIR/status.json" >/dev/null && [[ ! -e "$MDLOAD_RUN_DIR/abort.txt" ]]; then
  printf '%s\n' source_completion_timeout > "$MDLOAD_RUN_DIR/abort.txt"
fi
curl -fsS -X POST http://127.0.0.1:28090/stop > "$MDLOAD_RUN_DIR/stopped.json"
if [[ -n $fault_pid ]]; then wait "$fault_pid"; fi
if [[ $fault == F9 && -f "$MDLOAD_RUN_DIR/abort.txt" ]]; then
  # Prove restart persistence before changing any run-owned broker state.
  "${compose[@]}" restart market-data
  for ((attempt=0; attempt<6; attempt++)); do
    sleep 5
    "${compose[@]}" exec -T postgres psql -U mdload -d mdload -Atc 'SELECT count(*) FROM market_data.consumed_events' >> "$MDLOAD_RUN_DIR/poison-after-restart.txt"
  done
  if [[ $MDLOAD_TRANSPORT == kafka ]]; then
    "${compose[@]}" stop market-data
    "${compose[@]}" exec -T redpanda rpk topic delete market.quotes.v1 --brokers redpanda:9092
    "${compose[@]}" exec -T redpanda rpk topic create market.quotes.v1 --partitions 1 --brokers redpanda:9092
    "${compose[@]}" start market-data
  fi
fi
# Wait for both the source outbox and durable inserts, not merely scheduled completion.
for ((attempt=0; attempt<60; attempt++)); do
  sleep 2
  curl -fsS http://127.0.0.1:28090/status > "$MDLOAD_RUN_DIR/status.json"
  sent=$(jq -r '.sent' "$MDLOAD_RUN_DIR/status.json")
  inserted=$("${compose[@]}" exec -T postgres psql -U mdload -d mdload -Atc 'SELECT count(*) FROM market_data.consumed_events')
  outbox=$(curl -fsS http://127.0.0.1:28090/status | jq -r '.outbox // -1')
  if (( sent==inserted && outbox==0 )); then break; fi
done
"${compose[@]}" stop source
docker cp "$("${compose[@]}" ps -a -q source):/run-output/." "$MDLOAD_RUN_DIR/"
source_exported=true
"${compose[@]}" run --rm mdload reconcile
missing=$(jq -r '.missing' "$MDLOAD_RUN_DIR/reconcile.json")
if (( missing>0 )); then
  # Outstanding at 120 seconds is not yet classified as lost.
  cp "$MDLOAD_RUN_DIR/reconcile.json" "$MDLOAD_RUN_DIR/outstanding-at-drain.json"
  for ((attempt=0; attempt<60; attempt++)); do sleep 5; done
  "${compose[@]}" run --rm mdload reconcile
fi
"${compose[@]}" stop collector observer
kill "$sampler_pid" 2>/dev/null || true
wait "$sampler_pid" 2>/dev/null || true
sampler_pid=''
"${compose[@]}" run --rm mdload report
printf 'Run: %s\n' "$MDLOAD_RUN_DIR"
