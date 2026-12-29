#!/usr/bin/env bash
# Correctness check for both transports; these short runs cannot establish capacity.
set -euo pipefail
dir=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
smoke_root="$dir/runs/smoke-$(date -u +%Y%m%dT%H%M%SZ)"
mkdir -p "$smoke_root"
for transport in postgres kafka; do
  run_dir="$smoke_root/$transport"
  hot=false
  if [[ $transport == kafka ]]; then hot=true; fi
  MDLOAD_TRANSPORT=$transport MDLOAD_RUN_DIR="$run_dir" \
    MDLOAD_NOISE_WAIT_SECONDS=0 MDLOAD_RATE=50 MDLOAD_SECONDS=30 MDLOAD_WARMUP=0 \
    MDLOAD_SYMBOL_COUNT=2 MDLOAD_SYMBOLS=AAPL,BTC/USD MDLOAD_HOT=$hot \
    "$dir/run.sh" > "$smoke_root/$transport.log" 2>&1
  jq -e '.sent>0 and .missing==0 and .unexpected==0 and .field_mismatches==0 and .observer_symbols.AAPL>0 and .observer_symbols["BTC/USD"]>0 and .cursor_reconnects.AAPL>0 and .cursor_reconnects["BTC/USD"]>0' "$run_dir/reconcile.json" >/dev/null
  last_metrics=$(tail -1 "$run_dir/metrics.jsonl" | jq -r '.text')
  required_metrics=(market_ingested_events_total market_published_events_total market_persisted_events_total market_upstream_frames_total market_publish_duration_seconds_count market_publish_batch_size_count market_ingest_queue_capacity)
  if [[ $transport == postgres ]]; then required_metrics+=(market_journal_fanout_rows_total market_journal_cursor); else required_metrics+=(market_consume_persist_duration_seconds_count); fi
  for metric in "${required_metrics[@]}"; do
    printf '%s\n' "$last_metrics" | awk -v metric="$metric" '$1==metric && $2>0 {found=1} END {exit !found}'
  done
  printf '%s: exact durable reconciliation, both symbols and cursor reconnects verified; performance verdict %s\n' "$transport" "$(jq -r '.verdict' "$run_dir/plateau.json")"
done
printf 'Smoke artifacts: %s\n' "$smoke_root"
