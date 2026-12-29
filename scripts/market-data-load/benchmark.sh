#!/usr/bin/env bash
# Repeatable capacity benchmark: run the speed test several times on the standard layout,
# then report the median, the spread and the exact conditions.
set -euo pipefail
root=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
dir="$root/scripts/market-data-load"

usage() {
  cat <<'USAGE'
Usage: scripts/market-data-load/benchmark.sh [options] [-- speedtest options]

  --transport postgres|kafka|both  Transports to measure (default: both)
  --runs N                         Runs per transport (default 3)
  --summarize DIR                  Rebuild summary.json and summary.md for a finished benchmark

Everything after -- goes to speedtest.sh, for example: -- --service-cpus 2
USAGE
}

transport=both runs=3 summarize=""
while (( $# )); do
  case $1 in
    --transport) transport=${2:?}; shift 2 ;;
    --runs) runs=${2:?}; shift 2 ;;
    --summarize) summarize=${2:?}; shift 2 ;;
    -h|--help) usage; exit 0 ;;
    --) shift; break ;;
    *) echo "Unknown option: $1" >&2; usage >&2; exit 64 ;;
  esac
done
case $transport in
  both) transports=(postgres kafka) ;;
  postgres|kafka) transports=("$transport") ;;
  *) echo "--transport must be postgres, kafka or both" >&2; exit 64 ;;
esac
if ! [[ $runs =~ ^[1-9][0-9]*$ ]]; then echo "--runs must be a whole number of at least 1" >&2; exit 64; fi

summary() {
  local out=$1
  # A run that aborted before writing its result counts as an invalid run.
  local run
  for run in "$out"/*/; do
    if [[ -f $run/speedtest.json ]]; then
      jq -c --arg run "$(basename "$run")" '. + {run: $run}' "$run/speedtest.json"
    else
      jq -nc --arg run "$(basename "$run")" '{run: $run, transport: ($run | sub("-[0-9]+$"; "")), ending: "no result was written"}'
    fi
  done | jq -s --slurpfile host "$out/host.json" -f "$dir/summary.jq" > "$out/summary.json"
  jq -r -f "$dir/summary-md.jq" "$out/summary.json" > "$out/summary.md"
  cat "$out/summary.md"
}

if [[ -n $summarize ]]; then summary "$(cd "$summarize" && pwd)"; exit 0; fi

if ! docker info >/dev/null 2>&1; then echo "Docker is not running. Start it and try again." >&2; exit 1; fi
source_id=$("$dir/build.sh" --source-id)
for image in indus-mdload:local indus-mdload-market-data:local; do
  built=$(docker image inspect --format '{{index .Config.Labels "indus.source"}}' "$image" 2>/dev/null || true)
  if [[ $built != "$source_id" ]]; then
    echo "$image is missing or was built from other sources. Run scripts/market-data-load/build.sh first." >&2; exit 1
  fi
done

out="$dir/runs/benchmark-$(date -u +%Y%m%dT%H%M%SZ)"
mkdir -p "$out"
if [[ $(uname) == Darwin ]]; then
  cpu=$(sysctl -n machdep.cpu.brand_string)
  caffeinate -i -w $$ &
else
  cpu=$(awk -F': *' '/model name/ {print $2; exit}' /proc/cpuinfo)
fi
dirty=false
if [[ $source_id == *-dirty ]]; then dirty=true; fi
jq -n --arg cpu "${cpu:-unknown}" --arg os "$(uname -sm)" --arg label "${MDLOAD_HOST_LABEL:-}" \
  --arg commit "$(git -C "$root" rev-parse HEAD)" --argjson dirty "$dirty" --argjson runs "$runs" \
  --arg options "$*" --argjson docker "$(docker info --format '{"cpus":{{.NCPU}},"memory_bytes":{{.MemTotal}}}')" \
  '{label:$label,cpu:$cpu,os:$os,docker:$docker,commit:$commit,uncommitted_changes:$dirty,requested_runs:$runs,speedtest_options:$options}' > "$out/host.json"

for name in "${transports[@]}"; do
  for ((run=1; run<=runs; run++)); do
    printf '\n=== %s, run %s of %s ===\n' "$name" "$run" "$runs"
    status=0
    MDLOAD_RUN_DIR="$out/$name-$run" "$dir/speedtest.sh" --transport "$name" --start-rate 50 "$@" || status=$?
    if (( status == 130 )); then exit 130; fi
    if [[ ! -d $out/$name-$run ]]; then echo "The speed test did not start." >&2; exit "$status"; fi
  done
done
echo
summary "$out"
printf '\nResults: %s\n' "$out"
jq -e 'all(.transports[]; .valid_runs == .runs)' "$out/summary.json" >/dev/null
