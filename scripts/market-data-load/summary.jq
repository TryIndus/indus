# Input: one speedtest.json object per run. A run counts only if it found a sustained rate
# and every event it sent was stored.
def median: sort | if length == 0 then null
  elif length % 2 == 1 then .[length / 2 | floor]
  else (.[length / 2 - 1] + .[length / 2]) / 2 end;
def valid: .max_sustained != null and .drained == true and .unaccounted == 0 and .generator_only != true;
{
  host: $host[0],
  transports: (group_by(.transport) | map(
    . as $all | map(select(valid)) as $ok | ($ok | map(.max_sustained)) as $m | {
      transport: $all[0].transport,
      runs: ($all | length),
      valid_runs: ($ok | length),
      stored_per_s: {median: ($m | map(.stored_per_s) | median), min: ($m | map(.stored_per_s) | min), max: ($m | map(.stored_per_s) | max)},
      p99_ms_median: ($m | map(.latency_ms.p99) | median),
      stored_per_s_per_service_core_median: ($m | map(.stored_per_s_per_service_core | values) | median),
      serial_commits_per_s_median: ($ok | map(.calibration.serial_commits_per_s | values) | median),
      stored_per_serial_commit_median: ($m | map(.stored_per_serial_commit | values) | median),
      hold_seconds: ($m | map(.hold_seconds) | min),
      events_sent: ($ok | map(.sent) | add),
      environment: $all[0].environment,
      bottlenecks: ($ok | map(.first_failure.bottleneck | values) | unique),
      endings: ($all | map({run, ending, valid: valid}))
    }))
}
