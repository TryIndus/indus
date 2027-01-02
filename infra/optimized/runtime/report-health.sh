#!/usr/bin/env bash
# Sends one reading of production health to CloudWatch, where missing readings also raise the alarm.
# So this script reports only what it measured, and says nothing about what it could not reach.
set -uo pipefail

release_dir="${RELEASE_DIR:-/opt/indus-optimized}"
region="${AWS_REGION:?AWS_REGION is required}"

metric() { printf '{"MetricName":"%s","Unit":"%s","Value":%s}' "$1" "$2" "$3"; }

host="$(sed -n 's/^INDUS_HOSTNAME=//p' "$release_dir/release.env")"
# This goes through the proxy and its certificate to the API and database, without leaving the host.
site_down=1
if curl --fail --silent --output /dev/null --max-time 10 --resolve "$host:443:127.0.0.1" "https://$host/readyz"; then
  site_down=0
fi
readings="$(metric SiteDown Count "$site_down")"

service_metrics="$(timeout 15 docker compose --project-directory "$release_dir" --env-file "$release_dir/release.env" \
  exec -T market-data curl --fail --silent --max-time 5 http://127.0.0.1:8081/metrics)"
value() { awk -v name="$1" '$1 == name { printf "%d", $2 }' <<<"$service_metrics"; }
last_stored="$(value market_last_stored_timestamp_seconds)"
feeds="$(value market_feeds_disconnected)"
if [[ -n "$last_stored" ]]; then
  age=$(($(date +%s) - last_stored))
  readings+=",$(metric PriceAge Seconds "$((age > 0 ? age : 0))")"
fi
if [[ -n "$feeds" ]]; then
  readings+=",$(metric PriceFeedsDisconnected Count "$feeds")"
fi

aws cloudwatch put-metric-data --region "$region" --namespace Indus/Optimized --metric-data "[$readings]"
