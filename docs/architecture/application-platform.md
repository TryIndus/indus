# Application Platform Architecture

## Boundaries

### React web application

`apps/web` owns presentation, navigation, accessibility, and browser session handling. It uses runtime-validating Zod wire schemas aligned with OpenAPI and a small API client to call Rails. The independently generated TypeScript client remains a deterministic contract artifact, but is not compiled into the SPA because its generated implementation conflicts with the application's stricter compiler rules. The browser contains no business authorization rules, provider credentials, Gemini configuration, or direct database access. Live market data is delivered through the Rust streaming service.

### Rails platform API

`apps/platform-api` owns users, favorites, portfolios, positions, reports, audit records, idempotency, quotas, and the transactional outbox. Controllers authenticate a caller, policies authorize the requested resource, and database constraints preserve durable invariants. Tenant-owned queries are scoped before lookup so an identifier from another tenant is indistinguishable from a missing resource.

Idempotency records live for 24 hours, and the outbox process deletes expired ones every hour. Reads that reach the market data provider share a limit of 120 a minute per person.

Rails also owns two provider boundaries:

- The fundamentals interface preserves current Yahoo Finance behavior behind normalized application types. Indus symbols use a slash for crypto pairs (`BTC/USD`) and a dot for share classes (`BRK.B`); `YahooSymbol` translates them at the adapter, so provider spellings must not reach new code.
- `/v1/market/bars/:symbol` returns price bars for a chart range and pages back with `before`; a 404 on a page means the start of available history. `/v1/market/history/:symbol` keeps its original daily-close response for clients released before it.
- Valuation metrics the provider omits are derived from price, share count, and reported earnings. The market-cap estimate is published only when it agrees with the provider's last reported P/E, because share counts do not always describe the quoted security (`TSM`, `BRK.B`).
- `ModelGateway` exposes provider-neutral tasks, prompt versions, structured results, usage, and errors. The Gemini adapter is the only initial model implementation and receives its token only from server configuration.

### Contracts

`contracts/openapi` is the source of truth for browser-facing HTTP behavior. `contracts/protobuf` contains versioned event envelopes and domain events used by Kafka and Temporal workflows. Generated clients are reproducible outputs; CI rejects stale generated files and incompatible contract changes.

## Authentication

Authentication is an explicit adapter boundary rather than controller-specific token parsing. Rails validates Cognito bearer tokens through issuer, audience, signature, expiry, and JWKS checks, then maps the immutable subject to an application user.

Users sign in with Google or a password. Google sign-in goes through the Cognito hosted domain with an authorization code and PKCE, and ends in the same Cognito session as a password sign-in. Cognito does not merge a Google user with a password user who has the same email, so they are separate Indus accounts. See [Google sign-in setup](../runbooks/google-sign-in.md).

The React application keeps signup confirmation and password recovery on Indus. Cognito issues and checks short-lived email codes; users can resend a confirmation code and resume an unfinished signup from sign-in. The optional SES-backed Cognito email configuration sends an Indus-branded code template from the environment's verified domain. It is enabled only after SES sending access and domain verification have been checked in that environment; the default Cognito sender remains the rollback path. See [Cognito email operations](../runbooks/cognito-email.md).

Test-only authentication is available only in the Rails test environment. Development and production fail closed when their configured verifier is unavailable or ambiguous. Authorization remains a separate Pundit decision after authentication.

## Write reliability

Retried writes require an `Idempotency-Key`. Rails stores the key, caller, request fingerprint, and completed response. Reusing a key with a different payload is rejected. Domain events are inserted into the outbox in the same database transaction as the owning record; the outbox publisher delivers them to Kafka and records delivery without introducing a database/broker dual write.

Audit events record actor, action, resource, outcome, correlation ID, and bounded metadata. Tokens, credentials, full prompts, and provider payloads are never audit fields.

## Model gateway

The gateway selects a server-configured model by task. Prompt templates, structured output schemas, server-side evidence allowlists, timeouts, and quotas are application-owned and versioned independently from the Gemini adapter. Citations must exactly match one of the bounded evidence records supplied by the server; provider-specific response objects never leave the adapter. Normalized errors distinguish authentication, quota, timeout, safety rejection, malformed output, and upstream availability so callers can apply bounded retry behavior.

Each task has a main and a fallback Gemini model, set in `Models::GeminiAdapter` and overridable with `GEMINI_MODEL`, `GEMINI_FALLBACK_MODEL`, and `GEMINI_REPORT_MODEL`. The adapter tries the fallback when the main model is overloaded, out of quota, or too slow. When both are overloaded, chat, briefs, and explanations retry within a bounded window, for a worst-case response time of about 45 seconds, and then return a retryable error. Report retries are handled by the report job.

Chat and explanation requests wait on the model outside any database transaction. They first reserve their idempotency key, and a repeat of the same request receives a conflict until the first one finishes. A failed request frees its key. Each API process admits at most five of these requests at once and three per person, which reserves the remaining threads for other requests. Requests over the limit receive a five-second `Retry-After` and consume no quota.

Metric explanations use only public fundamentals, so Rails stores each answer for one hour in the Redis-compatible store that Sidekiq uses (Valkey in the optimized runtime) and serves it to every user. The key combines the prompt version, the symbol, and the exact list of metrics. An answer is stored only when every requested figure was available. Reading a stored answer has its own, larger limit, and if the store is unavailable the model is asked instead. The browser also keeps an answer for 15 minutes. Chat and reports are not shared.

Live model calls are not part of deterministic CI. Fixture-backed contract tests and golden evaluations cover request construction, output validation, safety failures, timeouts, and malformed responses. Workload identity injects the personal Gemini token from Secrets Manager without rebuilding an image.

## Local topology

The default Compose profile starts PostgreSQL and Redis on loopback-only ports with isolated named volumes. The optional `application` profile builds Rails and React containers and exposes them only on loopback. Local credentials are disposable development values and must never be reused outside this Compose project.

Kafka, Temporal, and the Rust service run alongside the application profile. Managed AWS services use the same contracts as local adapters.

## Deployment boundary

Application and infrastructure deployment workflows run only from `main` and target only production. The staging Terraform and GitOps configuration stays in the repository and CI validates it, but no workflow deploys it.

## Rollback

For local recovery, stop the affected Compose profile and remove only disposable data volumes when necessary. Production rollback uses traffic, image, workflow, and forward-only database controls. Never restore a shared database by checking out an older migration.

## Database connectivity

Aurora remains private and TLS-required. Terraform database access modes retain RDS Proxy by default, allow direct private connectivity to be prepared alongside it, and remove the proxy only after runtime-secret clients have moved. `DATABASE_URL` in Secrets Manager is authoritative; GitOps endpoint metadata does not rewrite runtime credentials. See [AWS cost reductions](../runbooks/aws-cost-reductions.md) for connection-capacity checks, deployment sequencing, and rollback.

## AWS architecture diagram

![AWS architecture and staged database access](aws-architecture.png)

The [diagram source](aws-architecture.py) shows proxy mode as the default database access mode, direct access as a supported alternative, and Kafka as a service dependency. Render from the repository root with Graphviz installed and `diagrams==0.25.1`: `python docs/architecture/aws-architecture.py`. The diagram describes the main infrastructure configuration; deployment state must be checked against the AWS account.
