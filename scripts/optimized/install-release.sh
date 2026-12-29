#!/usr/bin/env bash
set -euo pipefail

release_dir=/opt/indus-optimized
runtime_dir=/run/indus-optimized
release_file="${1:?release manifest path is required}"
region="${AWS_REGION:?AWS_REGION is required}"
umask 077

reconcile_monitoring() {
  local setting
  if ! setting="$(aws ssm get-parameter --region "$region" --name /indus-optimized/supplementary-monitoring --query Parameter.Value --output text)"; then
    echo "could not read supplementary monitoring setting; keeping the current agent state" >&2
    return 1
  fi
  case "$setting" in
    true)
      /opt/aws/amazon-cloudwatch-agent/bin/amazon-cloudwatch-agent-ctl \
        -a fetch-config -m ec2 -s -c file:/opt/aws/amazon-cloudwatch-agent/etc/indus-optimized.json
      ;;
    false)
      systemctl disable --now amazon-cloudwatch-agent.service
      ;;
    *)
      echo "invalid supplementary monitoring setting; keeping the current agent state" >&2
      return 1
      ;;
  esac
}
if [[ "${2:-}" == "--reconcile-monitoring" ]]; then
  reconcile_monitoring
  exit 0
fi

[[ "$release_file" == "$release_dir"/* ]] || { echo "release manifest must be under $release_dir" >&2; exit 1; }
for key in PLATFORM_API_IMAGE RESEARCH_WORKER_IMAGE MARKET_DATA_IMAGE WEB_IMAGE INDUS_HOSTNAME; do
  value="$(grep -E "^${key}=" "$release_file" | cut -d= -f2-)"
  [[ -n "$value" && "$value" != replace-* ]] || { echo "missing $key" >&2; exit 1; }
done
for key in PLATFORM_API_IMAGE RESEARCH_WORKER_IMAGE MARKET_DATA_IMAGE WEB_IMAGE; do
  value="$(grep -E "^${key}=" "$release_file" | cut -d= -f2-)"
  [[ "$value" =~ @sha256:[0-9a-f]{64}$ ]] || { echo "$key must be digest pinned" >&2; exit 1; }
done

install -d -m 0700 "$runtime_dir"
available_kib="$(df -Pk "$release_dir" | awk 'NR == 2 { print $4 }')"
[[ "$available_kib" =~ ^[0-9]+$ && "$available_kib" -ge 5242880 ]] || { echo "need at least 5 GiB free disk" >&2; exit 1; }
memory_kib="$(awk '/MemTotal:/ { print $2 }' /proc/meminfo)"
[[ "$memory_kib" =~ ^[0-9]+$ && "$memory_kib" -ge 1835008 ]] || { echo "need at least 1.75 GiB memory" >&2; exit 1; }
# Live prices refuse every user unless both services expect the same Cognito client.
check_cognito_client() {
  local directory="$1" api market
  api="$(sed -n 's/^COGNITO_CLIENT_ID=//p' "$directory/platform-api.env" | tr -d "\"'\r")"
  market="$(sed -n 's/^MARKET_JWT_AUDIENCE=//p' "$directory/market-data.env" | tr -d "\"'\r")"
  [[ -n "$api" && "$api" == "$market" ]] || { echo "MARKET_JWT_AUDIENCE must equal COGNITO_CLIENT_ID in the runtime secrets" >&2; return 1; }
}
# Prints nothing unless every service is running and passes its health check, so neither a
# crash-looping worker nor a service that cannot do its work passes as released.
running_services() {
  local service id state
  local states=""
  for service in valkey platform-api sidekiq platform-outbox market-data web-proxy; do
    id="$(docker compose --project-directory "$release_dir" --env-file "$release_dir/release.env" ps --all --quiet "$service")"
    [[ -n "$id" ]] || return 0
    state="$(docker inspect --format '{{.State.Status}} {{.RestartCount}}{{if .State.Health}} {{.State.Health.Status}}{{end}}' "$id")"
    [[ "$state" =~ ^running\ [0-9]+(\ healthy)?$ ]] || return 0
    states+="$service $state;"
  done
  echo "$states"
}
# An older market-data image refuses to start once a newer one has migrated the database. So the
# previous manifest is restored with the market-data image that works.
restore_previous_release() {
  local directory="$1" id health image
  image="$(grep '^MARKET_DATA_IMAGE=' "$directory/release.env")"
  id="$(docker compose --project-directory "$directory" --env-file "$directory/release.env" ps --all --quiet market-data)"
  health=""
  if [[ -n "$id" ]]; then
    health="$(docker inspect --format '{{if .State.Health}}{{.State.Health.Status}}{{end}}' "$id")"
  fi
  install -m 0600 "$directory/previous-release.env" "$directory/release.env"
  if [[ "$health" == healthy ]]; then
    sed -i.bak "s|^MARKET_DATA_IMAGE=.*|$image|" "$directory/release.env"
    rm -f "$directory/release.env.bak"
    echo "kept the new market-data image, which is healthy" >&2
  fi
}
# Every release leaves about 0.8 GB of images, and releases stop when less than 5 GiB is free. The
# current and previous releases stay, so going back does not depend on the registry.
remove_old_images() {
  local directory="$1" manifest image id keep=" "
  for manifest in "$directory/release.env" "$directory/previous-release.env"; do
    [[ -f "$manifest" ]] || continue
    while IFS= read -r image; do
      id="$(docker image inspect --format '{{.Id}}' "$image" 2>/dev/null)" || continue
      keep+="$id "
    done < <(sed -n 's/^[A-Z_]*_IMAGE=//p' "$manifest")
  done
  # Without a known release to keep, something is wrong and nothing is removed.
  [[ "$keep" != " " ]] || return 0
  docker image ls --no-trunc --format '{{.ID}} {{.Repository}}' | sort -u | while read -r id image; do
    [[ "$image" == */indus-optimized/* && "$keep" != *" $id "* ]] || continue
    # Docker refuses to remove an image that a container still uses.
    docker image rm "$id" >/dev/null 2>&1 || true
  done
}
refresh_secrets() {
  for secret in platform-api market-data research-worker; do
    arn_file="$release_dir/${secret}.secret-arn"
    [[ -f "$arn_file" ]] || { echo "missing secret ARN mapping for $secret" >&2; exit 1; }
    temporary_file="$runtime_dir/$secret.env.next"
    aws secretsmanager get-secret-value --region "$region" --secret-id "$(<"$arn_file")" --query SecretString --output text > "$temporary_file"
    [[ -s "$temporary_file" ]] || { echo "empty runtime secret for $secret" >&2; exit 1; }
    chmod 0600 "$temporary_file"
    mv "$temporary_file" "$runtime_dir/$secret.env"
  done
}
refresh_secrets
if ! reconcile_monitoring; then
  echo "continuing the application release without changing optional monitoring" >&2
fi
if [[ "${2:-}" == "--refresh-secrets" ]]; then
  exit 0
fi
check_cognito_client "$runtime_dir"

registry="$(grep '^PLATFORM_API_IMAGE=' "$release_file" | cut -d= -f2- | cut -d/ -f1)"
aws ecr get-login-password --region "$region" | docker login --username AWS --password-stdin "$registry"
if [[ "$release_file" != "$release_dir/release.env" ]]; then
  install -m 0600 "$release_file" "$release_dir/release.env"
fi
install -m 0644 "$release_dir/indus-optimized.service" /etc/systemd/system/indus-optimized.service
install -m 0644 "$release_dir/indus-health-report.service" "$release_dir/indus-health-report.timer" /etc/systemd/system/
systemctl daemon-reload
systemctl enable --now indus-health-report.timer
docker compose --project-directory "$release_dir" --env-file "$release_dir/release.env" config >/dev/null
docker compose --project-directory "$release_dir" --env-file "$release_dir/release.env" pull
systemctl enable indus-optimized.service
systemctl restart indus-optimized.service
ready=false
for attempt in {1..15}; do
  before="$(running_services)"
  sleep 20
  if [[ -n "$before" && "$before" == "$(running_services)" ]]; then
    ready=true
    break
  fi
done
if [[ "$ready" != true ]]; then
  echo "optimized release did not keep every service running" >&2
  if [[ -f "$release_dir/previous-release.env" ]]; then
    restore_previous_release "$release_dir"
    systemctl restart indus-optimized.service
  fi
  exit 1
fi
remove_old_images "$release_dir" || echo "could not remove old images" >&2
