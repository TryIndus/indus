#!/usr/bin/env bash
# Sequential campaign. Every plateau owns a fresh database; source and target never share CPU sets.
set -euo pipefail
dir=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
campaign="$dir/runs/campaign-$(date -u +%Y%m%dT%H%M%SZ)"
mkdir -p "$campaign"
run_plateau() {
  local label=$1 rate=$2 duration=$3 warmup=$4
  export MDLOAD_RUN_DIR="$campaign/$MDLOAD_TRANSPORT-$label"
  MDLOAD_RATE=$rate MDLOAD_SECONDS=$duration MDLOAD_WARMUP=$warmup "$dir/run.sh" > "$MDLOAD_RUN_DIR.log" 2>&1
  if [[ -e "$MDLOAD_RUN_DIR/abort.txt" ]]; then
    if [[ $(cat "$MDLOAD_RUN_DIR/abort.txt") == disk_below_10GiB ]]; then exit 1; fi
  fi
  if [[ -z ${MDLOAD_FAULT:-} ]] && ! jq -e '.missing==0 and .unexpected==0 and .field_mismatches==0' "$MDLOAD_RUN_DIR/reconcile.json" >/dev/null; then
    echo "Reconciliation discrepancy: $MDLOAD_RUN_DIR" >&2; exit 1
  fi
  if [[ -f "$MDLOAD_RUN_DIR/host-noisy" ]]; then
    export MDLOAD_RUN_DIR="$MDLOAD_RUN_DIR-noise-repeat"
    MDLOAD_RATE=$rate MDLOAD_SECONDS=$duration MDLOAD_WARMUP=$warmup "$dir/run.sh" > "$MDLOAD_RUN_DIR.log" 2>&1
  fi
  jq -r '.verdict' "$MDLOAD_RUN_DIR/plateau.json"
}
ramp() {
  local label=$1 start=$2
  last_pass=50; first_fail=0
  for rate in 100 250 500 1000 2000 4000 8000 16000 32000; do
    if (( rate<start )); then continue; fi
    verdict=$(run_plateau "$label-ramp-$rate" "$rate" 120 30)
    if [[ $verdict == INVALID ]]; then
      # Give a saturated source a second core; target CPU assignment is unchanged.
      export MDLOAD_SOURCE_CPUS=2 MDLOAD_SOURCE_CPUSET=6-7
      verdict=$(run_plateau "$label-ramp-$rate-source-repeat" "$rate" 120 30)
    fi
    if [[ $verdict == INVALID ]]; then
      printf '%s %s %s generator-limited\n' "$MDLOAD_TRANSPORT" "$label" "$rate" >> "$campaign/generator-limits.txt"
      break
    fi
    if [[ $verdict == PASS ]]; then last_pass=$rate; else first_fail=$rate; break; fi
  done
}
confirm() {
  local label=$1
  if (( last_pass==0 )); then return 1; fi
  while (( first_fail>0 && (first_fail-last_pass)*100>last_pass*10 )); do
    rate=$(((last_pass+first_fail)/2))
    verdict=$(run_plateau "$label-bisect-$rate" "$rate" 120 30)
    if [[ $verdict == PASS ]]; then last_pass=$rate; else first_fail=$rate; fi
  done
  while true; do
    good=true
    for repeat in 1 2 3; do
      verdict=$(run_plateau "$label-confirm-$last_pass-$repeat" "$last_pass" 300 0)
      if [[ $verdict != PASS ]]; then good=false; break; fi
    done
    if [[ $good == true ]]; then break; fi
    last_pass=$((last_pass*90/100))
    if (( last_pass<1 )); then return 1; fi
  done
  printf '%s %s %s %s\n' "$MDLOAD_TRANSPORT" "$label" "$last_pass" "$first_fail" >> "$campaign/limits.txt"
}
# Unmodified origin/main is built separately and selected here for the mandatory overhead baseline.
: "${MDLOAD_BASELINE_IMAGE:?build the unmodified origin/main image first}"
for MDLOAD_TRANSPORT in postgres kafka; do
  export MDLOAD_TRANSPORT MDLOAD_HOT=false
  export MDLOAD_SERVICE_IMAGE="$MDLOAD_BASELINE_IMAGE" MDLOAD_BASELINE=true
  for MDLOAD_HOT in false true; do
    export MDLOAD_HOT
    verdict=$(run_plateau "baseline-correctness-$MDLOAD_HOT" 50 60 0)
    if [[ $verdict != PASS ]]; then echo "Baseline correctness did not pass" >&2; exit 1; fi
  done
  export MDLOAD_HOT=false
  # Baseline images have no new cursor metrics. Database-only classification is explicit in reports.
  ramp baseline 100
  printf '%s baseline %s %s\n' "$MDLOAD_TRANSPORT" "$last_pass" "$first_fail" >> "$campaign/limits.txt"
  export MDLOAD_SERVICE_IMAGE=indus-mdload-market-data:local MDLOAD_BASELINE=false
  for MDLOAD_HOT in false true; do
    export MDLOAD_HOT
    correctness=$(run_plateau "correctness-$MDLOAD_HOT" 50 60 0)
    if [[ $correctness != PASS ]]; then echo "Correctness did not pass" >&2; exit 1; fi
    if ! jq -e '.observer_symbols.AAPL>0 and .observer_symbols["BTC/USD"]>0 and .cursor_reconnects.AAPL>0 and .cursor_reconnects["BTC/USD"]>0' "$campaign/$MDLOAD_TRANSPORT-correctness-$MDLOAD_HOT/reconcile.json" >/dev/null; then
      echo "Both observer symbols and cursor reconnects are required" >&2; exit 1
    fi
  done
  # A separate observer challenge is not included in capacity comparisons.
  MDLOAD_SLOW_OBSERVER=true MDLOAD_SYMBOL_COUNT=2 MDLOAD_SYMBOLS=AAPL,BTC/USD MDLOAD_HOT=true run_plateau observer-challenge 1000 60 0 > /dev/null
  if ! jq -e '.slow_consumer_gap==true' "$campaign/$MDLOAD_TRANSPORT-observer-challenge/slow-observer.json" >/dev/null; then
    echo "Slow-observer challenge needs investigation" >&2; exit 1
  fi
  uniform_confirmed=100
  for MDLOAD_HOT in false true; do
    export MDLOAD_HOT
    start=100
    if [[ $MDLOAD_HOT == true ]]; then start=$((uniform_confirmed/2)); fi
    ramp "$MDLOAD_HOT" "$start"
    confirm "$MDLOAD_HOT"
    confirmed=$last_pass
    if [[ $MDLOAD_HOT == false ]]; then uniform_confirmed=$confirmed; fi
    MDLOAD_SECONDS=1800 run_plateau "soak-$MDLOAD_HOT" "$((confirmed*70/100))" 1800 0 > /dev/null
  done
  export MDLOAD_HOT=false
  MDLOAD_PROFILE=unconstrained ramp unconstrained 100
  MDLOAD_LATENCY_MS=1 ramp latency-1ms 100
  MDLOAD_FRAME_MAX=1 ramp frame-1 100
  MDLOAD_FRAME_MAX=50 ramp frame-50 100
  MDLOAD_HISTORICAL=true MDLOAD_BAR_PERCENT=50 ramp historical-bars 100
  for fault in F1 F2 F3 F4 F5 F6 F7 F8 F9; do
    if [[ $fault == F6 && $MDLOAD_TRANSPORT != kafka ]]; then continue; fi
    MDLOAD_FAULT=$fault run_plateau "$fault" "$((confirmed/2))" 100 0 > /dev/null
  done
done
