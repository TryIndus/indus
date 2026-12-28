def n: if . == null then "n/a" else (. * 100 | round / 100 | if . >= 10 then round else . end | tostring) end;
def name: if . == "kafka" then "Kafka to PostgreSQL" else "PostgreSQL direct" end;
. as $root |
"# Market-data capacity benchmark",
"",
"- Machine: \(if .host.label == "" then "" else "\(.host.label), " end)\(.host.cpu), \(.host.os), Docker with \(.host.docker.cpus) CPUs and \(.host.docker.memory_bytes / 1073741824 | n) GiB",
"- Commit: `\(.host.commit)`\(if .host.uncommitted_changes then " with uncommitted changes" else "" end)",
"- Extra options: \(if .host.speedtest_options == "" then "none" else "`\(.host.speedtest_options)`" end)",
"",
"| Transport | Valid runs | Stored events/s, median | Range | p99 ms | Events/s per service core used | Events per serial commit | Service / database cores | Events stored before the test |",
"| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |",
(.transports[] | "| \(.transport | name) | \(.valid_runs)/\(.runs) | \(.stored_per_s.median | n) | \(.stored_per_s.min | n) to \(.stored_per_s.max | n) | \(.p99_ms_median | n) | \(.stored_per_s_per_service_core_median | n) | \(.stored_per_serial_commit_median | n) | \(.environment.target_cpus // "?") / \(.environment.db_cpus // "?") | \(.environment.prefilled_events // 0) |"),
"",
(.transports[] | . as $t | "\(.transport | name):",
  (if (.bottlenecks | length) > 0 then "- Likely bottleneck: \(.bottlenecks | join("; "))" else empty end),
  (.endings[] | "- \(.run): \(.ending)\(if .valid then "" else " (not counted)" end)"),
  (if .valid_runs >= 3 and .valid_runs == .runs and ($t.environment.profile == "standard") and ($root.host.uncommitted_changes | not) then
    "- Citable: sustained \(.stored_per_s.median | n) events/s stored (median of \(.runs) runs, each confirmed for \(.hold_seconds | n) s) at p99 \(.p99_ms_median | n) ms, with every one of \(.events_sent) sent events stored, starting from \(.environment.prefilled_events // 0) stored events."
  else "- Not citable: needs at least three runs of committed code on the standard layout, all valid." end),
  "")
