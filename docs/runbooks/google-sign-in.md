# Google sign-in

The web app shows "Sign in with Google" only when it is built with the Cognito hosted domain. Until then, `/auth` opens the password form.

The Google client secret lives in Cognito and Google only. It is not in Terraform, because Terraform would copy it into state and into the plan file that the infrastructure workflow uploads.

## Set up

`<hosted-domain>` is the `identity.hosted_ui` Terraform output, such as `https://indus-optimized-<account-id>.auth.us-east-1.amazoncognito.com`.

1. **Google Cloud Console.** Configure the OAuth consent screen for external users with the `openid`, `email`, and `profile` scopes only. Create an OAuth client of type "Web application" with:
   - Authorized JavaScript origin: `<hosted-domain>`
   - Authorized redirect URI: `<hosted-domain>/oauth2/idpresponse`

   Copy the client secret when Google shows it, because it may not be shown again.
2. **Cognito console.** Open the user pool, then Social and external providers, and add Google with the client ID and secret. Use the scopes `profile email openid`. Map `email` to `email`, `email_verified` to `email_verified`, and `name` to `name`. Rails rejects users whose email is not verified, so the `email_verified` mapping is required.
3. **Terraform.** Dispatch `optimized-infrastructure` with `apply`. This lets the web client use Google. It fails if step 2 has not been done.
4. **Web app.** Set the variable `OPTIMIZED_COGNITO_HOSTED_UI` in the GitHub environment `optimized-production` to `<hosted-domain>`, then publish and deploy the application.
5. **Test it.** Sign in with a Google account, open a stock, sign out, and cancel one attempt at Google to check that `/auth` explains it. The consent screen can still be in testing: Google's test-user list and seven-day expiry do not apply to an app that asks only for these three scopes.
6. **Publish the consent screen.** Google needs the privacy policy to be live first, so do this after step 4. On the Branding page, set the home page to `https://tryindus.ca` and the privacy policy to `https://tryindus.ca/privacy`, then publish the app on the Audience page.

`/privacy` states what Indus stores and which providers receive it. Update it in the same change as any new data collection, provider, or Google scope. Google requires it to stay linked from the home page.

## Turn it off

Clear `OPTIMIZED_COGNITO_HOSTED_UI`, then publish and deploy. Password sign-in is unaffected. Users who only signed in with Google cannot reach their account until it is back.
