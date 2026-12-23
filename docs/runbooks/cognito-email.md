# Cognito verification email

Indus uses Cognito signup and password-recovery codes in its own `/auth` screen. The code template is shared by signup confirmation and password recovery. Do not switch Cognito to its built-in confirmation links: they lead to Cognito-hosted pages, while the Indus code screen keeps the user in the application.

The Cognito app client has user-existence protection enabled. Cognito can return simulated code-delivery details for an unknown or disabled account, so a successful resend or recovery callback is not proof that an email was delivered. The browser uses conditional success copy for those paths. Never diagnose delivery by relying on that callback alone.

Cognito's verification template accepts one email body and does not expose a separate plain-text alternative. Keep the HTML readable without images and validate it in common mail clients before enabling the branded sender.

## Why SES

Cognito's default sender needs no setup but uses a shared address, has a low fixed daily quota, and gives no control over reputation or suppression. AWS does not recommend it for production volume. SES sends from `tryindus.ca`, is supported by Cognito directly, and adds no code to the signup path.

If AWS refuses SES production access, the alternative is Cognito's custom email sender trigger: a Lambda function that decrypts each code and sends it through another provider. It needs a KMS key, a provider credential, and monitoring, because a failure there stops signup. Do not build it while the SES request is open.

## Enable the branded sender

`production-email.auto.tfvars` holds two switches for the optimized profile and overrides the private `terraform.tfvars`. Each stage is a reviewed change to that file followed by an approved `apply`.

1. **Prepare the domain** (`enable_ses_sending_domain = true`). Update the optimized bootstrap Terraform role first. The apply creates the SES identity and publishes ownership, DKIM, monitoring-only DMARC, and custom MAIL FROM records in the existing public Route 53 zone. Cognito keeps its default sender. Check the result with `aws ses get-identity-verification-attributes`, `get-identity-dkim-attributes`, and `get-identity-mail-from-domain-attributes`, each with `--identities tryindus.ca --region us-east-1`.
2. **Get SES production access** in `us-east-1`, using the verified domain. Until then SES delivers only to verified addresses, so switching would stop codes reaching new users. Check that `aws sesv2 get-account --region us-east-1 --query ProductionAccessEnabled --output text` returns `True`.
3. **Switch the sender** (`enable_branded_cognito_email = true`). The workflow rejects this plan unless production access, DKIM, and MAIL FROM are all ready. The pool then sends the HTML code template from `Indus <notifications@tryindus.ca>`.

After deployment, complete signup, wrong-code, expired-code, resend, unconfirmed sign-in, and password-reset checks with a real mailbox that is not an SES verified identity. Check delivery time, inbox and spam placement, sender domain, and the email layout in desktop and mobile clients. Inspect the received message headers: SPF should pass for `bounce.tryindus.ca`, DKIM should pass for `tryindus.ca`, and DMARC should pass for the visible From domain. Confirm Rails accepts the account after verification. Authentication improves deliverability but does not guarantee inbox placement; use recipient feedback and reputation data to investigate any remaining spam classification.

## Production-access support review

Reply through AWS Support Center, not the notification email's no-reply address. If AWS closes the case while waiting for information, reopen it and provide the requested details together:

- Application URL, transactional signup-confirmation and password-recovery use cases, and an initial sending-volume estimate clearly identified as an estimate.
- Recipient source: users entering their own address during signup or requesting account recovery. These flows do not require a marketing mailing list.
- The actual bounce and complaint controls, checked in the target account and region. Inspect `aws sesv2 get-account --region us-east-1` for sending status, production access, and account-level suppression settings. Do not claim SNS notifications, alarms, or automated remediation exist unless verified.
- A sample matching `infra/optimized/terraform/environment/templates/cognito-verification.html`, with an illustrative code rather than a real account code.
- Identity verification status from `aws sesv2 get-email-identity --email-identity tryindus.ca --region us-east-1`. Distinguish a verified temporary email identity from domain, DKIM, and MAIL FROM verification.

Before switching Cognito, confirm suppression covers both hard bounces and complaints and establish who monitors SES reputation and handles delivery incidents. Stop sending to affected recipients and investigate elevated bounce or complaint rates. Keep the sender switch blocked until the production-access and domain-authentication preflight succeeds; a submitted support reply is not approval.

## Recovery

If branded delivery fails, set `enable_branded_cognito_email = false` in `production-email.auto.tfvars`, review the plan, and apply through the optimized workflow. Leave `enable_ses_sending_domain` on so the verified domain and its DNS records survive the rollback. This returns Cognito to its default sender and template without changing existing account states. Users with an unconfirmed account can request a new code from the Indus sign-in screen. Do not manually mark email addresses verified merely to bypass a delivery problem; Rails requires a verified email for API access.
