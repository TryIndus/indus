#!/usr/bin/env bash
# Refuses a saved plan that switches Cognito to SES before SES can deliver to every user.
set -euo pipefail

plan_json="${1:?usage: check-email-sender.sh <plan.json>}"
domain=tryindus.ca

# An absent user pool makes jq -e fail, which stops the apply.
senders="$(jq -er '.resource_changes[] | select(.address == "aws_cognito_user_pool.this") | .change
  | [(.before, .after) | .email_configuration[0].email_sending_account // "COGNITO_DEFAULT"] | join(" ")' "$plan_json")"
read -r before after <<< "$senders"

if [ "$after" = COGNITO_DEFAULT ]; then
  echo 'Cognito uses its default sender in this plan.'
  exit 0
elif [ "$after" != DEVELOPER ]; then
  echo "Unexpected Cognito sender in saved plan: $after" >&2
  exit 1
elif [ "$before" = DEVELOPER ]; then
  echo 'Cognito already sends through SES.'
  exit 0
fi

require() {
  local description="$1" expected="$2" actual="$3"
  if [ "$actual" != "$expected" ]; then
    echo "$description is required before switching Cognito to SES (found: $actual)." >&2
    exit 1
  fi
}

access="$(aws sesv2 get-account --region "$AWS_REGION" --query ProductionAccessEnabled --output text)"
require 'SES production access' True "$access"
dkim="$(aws ses get-identity-dkim-attributes --region "$AWS_REGION" --identities "$domain" --query "DkimAttributes.\"$domain\".DkimVerificationStatus" --output text)"
require "Verified DKIM for $domain" Success "$dkim"
mail_from="$(aws ses get-identity-mail-from-domain-attributes --region "$AWS_REGION" --identities "$domain" --query "MailFromDomainAttributes.\"$domain\".MailFromDomainStatus" --output text)"
require "Verified MAIL FROM for $domain" Success "$mail_from"
echo 'SES is ready for the Cognito sender switch.'
