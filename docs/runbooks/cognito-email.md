# Cognito verification email

Indus uses Cognito signup and password-recovery codes in its own `/auth` screen. The code template is shared by signup confirmation and password recovery. Do not switch Cognito to its built-in confirmation links: they lead to Cognito-hosted pages, while the Indus code screen keeps the user in the application.

The Cognito app client has user-existence protection enabled. Cognito can return simulated code-delivery details for an unknown or disabled account, so a successful resend or recovery callback is not proof that an email was delivered. The browser uses conditional success copy for those paths. Never diagnose delivery by relying on that callback alone.

Cognito's verification template accepts one email body and does not expose a separate plain-text alternative. Keep the HTML readable without images and validate it in common mail clients before enabling the branded sender.

## Roll out the SES sender

Cognito's default sender works without setup, but it uses a shared address and a low daily quota. SES sends from `notifications@tryindus.ca` and needs AWS approval first.

1. **Set up the domain.** Apply the bootstrap Terraform locally so the workflow role gains its SES permissions, then dispatch `optimized-infrastructure` with `apply`. This publishes the SES ownership, DKIM, and DMARC records. Cognito keeps its default sender.
2. **Get production access.** Reply to the SES request in AWS Support Center (`us-east-1`), reopening it if AWS closed it. Give the site URL, what is sent (signup and password-recovery codes only), an estimated volume, that recipients enter their own address, how bounces and complaints are suppressed, and a sample with a made-up code. Claim only controls you have checked in the account.
3. **Switch the sender.** Set `enable_branded_cognito_email = true` in `infra/optimized/terraform/environment/production-email.auto.tfvars`, merge, and dispatch `apply`. The workflow refuses while SES is in its sandbox, because new users would not receive codes.
4. **Test it.** Sign up and reset a password with a mailbox that is not verified in SES. Check that both codes arrive outside spam, that DKIM and DMARC pass in the headers, and that the new account can sign in.

If AWS refuses production access, the fallback is Cognito's custom email sender trigger, which sends codes through another provider from a Lambda function.

## Roll back

Set `enable_branded_cognito_email = false` in the same file and apply. Cognito returns to its default sender; the domain records stay. Users with an unconfirmed account can request a new code from the sign-in screen. Do not manually mark email addresses verified to bypass a delivery problem; Rails requires a verified email for API access.
