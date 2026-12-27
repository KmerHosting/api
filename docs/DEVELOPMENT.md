# Development guide

The details behind the [README](../README.md): architecture, configuration, scripts, CI and deployment.

## Get started

Explore the API in the interactive documentation:

[api.kmerhosting.com/docs](https://api.kmerhosting.com/docs)

## Authentication

For server-to-server integrations, send a KmerHosting API key. Remote MCP clients use the user-scoped OAuth access token issued by KmerHosting Dashboard.

```bash
export KMERHOSTING_API_KEY="kh_live_..."

curl https://api.kmerhosting.com/v1/services \
  -H "Authorization: Bearer $KMERHOSTING_API_KEY"
```

Keep API keys on your server. Never use them in browser code, mobile apps, repositories or logs. OAuth tokens are short-lived, user-scoped and revocable from the admin console.

## Available resources

- Account: summary, analysis, activity, profile, data export, notifications, offers and the referral code (read only)
- Support tickets: open, read, reply, close, attachments
- Billing: invoices and receipts (PDF), credit history, refund requests (read only), renewals and auto-renew, merchant charge requests, promo codes
- Credit recharges with CamerPay (cards, PayPal, Mobile Money) or NotchPay (Mobile Money)
- Domains: search, prices, registration, transfer, renewal, contacts, DNS, name servers, glue records, forwarding, lock, privacy, transfer codes, orders and invoices, and the legacy domains
- Email Hosting: plans, purchase and renewal, mailboxes, passwords, storage, aliases, forwarders, DNS, cancellation
- Shared and Reseller Hosting: paid plans, purchase for a domain you own, renewal, storage, upgrade and downgrade, credentials, panel access, cancellation (free hosting is read-only here, except upgrade and cancellation)
- Partner and reseller program: partner status and agreements (read only), orders, VPS pools and their servers and domains; affiliate earnings and payouts (read only)
- LXC VPS inventory, metrics, last saved usage, power, snapshots, credentials, reinstall, terminal tickets and subscription settings; web domains you own, SSH keys, plan upgrades and extra storage (upgrades and storage are paid from credit with `orders:write`)
- Existing KVM VPS inventory, power, credentials, lifecycle and snapshots (no new KVM servers are sold)

Supported actions are limited to resources owned by the authenticated account.

### How account operations are served

The operations listed in `src/catalog.rs` are the ones the dashboard itself makes. The API calls the
same dashboard Edge Function, route or product call, signed for the owner of the key or token
(`src/delegated.rs`): an HMAC-SHA256 with `KMERHOSTING_GATEWAY_SECRET` over
`timestamp.requestId.POST./function/route.sha256(body).userId`. No Supabase key is sent with these
calls. Each function accepts a signed call only for the routes it allows through the API, uses each
request id once, and records every change as `api.write` in the account's audit log. A scope is
checked here before any call, and the function applies the same rules as in the dashboard.

Purchases and renewals (`orders:write`) are paid from account credit only. Their `Idempotency-Key`
also sets the function's own idempotency key, so a retry never buys twice. `POST /v1/billing/recharges`
accepts the gateways `camerpay`, `paypal`, `notchpay` and `camerpay_momo` and returns the `payUrl`
where the customer confirms the payment; card payments are not offered.

Not available through the API, on purpose: account deletion, password, two-step sign-in, sessions,
API keys, OAuth consent, saved cards, payout destinations and payout requests, agreement signatures
and partner activation, referral codes, refund requests, support ratings, free plans and the Free VPS.

### Anti-abuse checks

`src/guard.rs` runs before a write reaches a product or a function, after the idempotency claim (a
replay is not counted again); a refusal is recorded and kept for the `Idempotency-Key` like any other
failure:

- a purchase (`orders:write`) that names a free plan (`planCode`, `plan`, `plan_code` or `targetPlan`
  starting with `free`) or sets `freeGrant` answers `403 free_plan_dashboard_only`;
- a write on a free Shared Hosting service (`current_plan_code` `free-da` or `free-cpanel` in
  `dashboard_shared_hosting_services`), other than upgrade, cancel and keep, answers
  `403 free_plan_dashboard_only` (opening the panel would reactivate inactive free hosting);
- capped operations call the Supabase function `consume_api_operation_quota` with the account, a
  bucket, a limit and a window, and answer `429 operation_quota_exceeded` with `Retry-After` unless it
  returns `true`. The buckets and limits are in `guard::QUOTAS` and in the README. Promo code checks,
  the data export and merchant charge requests are capped too.

## Charge requests (merchant applications)

`POST /v1/charge-requests` asks a customer to pay from their KmerHosting account credit and returns an `approval_url` on the dashboard; `GET /v1/charge-requests/{id}` reports `pending`, `paid`, `cancelled`, `expired` or `failed`. Only the customer can approve, once. Both need a merchant key: the `charges:write` scope is granted by KmerHosting, cannot be chosen when creating a key, and works only from registered IPv4 addresses. See the OpenAPI contract for the fields.

## Safe requests

Every write request requires an idempotency key:

```bash
curl -X POST https://api.kmerhosting.com/v1/example \
  -H "Authorization: Bearer $KMERHOSTING_API_KEY" \
  -H "Idempotency-Key: a-unique-request-id"
```

API activity is available with the `account:usage:read` scope at `GET /v1/account/api-usage`; it includes every route, operation ID, statuses and source IPv4 values. Dangerous infrastructure operations require their dedicated scope and an API key restricted to trusted IPv4 addresses. Root-password values and temporary access secrets are accepted or returned only by their specific short-lived operation and are never stored in activity logs. The API does not expose provider credentials, ownership changes, raw provider proxies, or internal administration tools.

The full contract is available in the [interactive documentation](https://api.kmerhosting.com/docs) and [OpenAPI](https://api.kmerhosting.com/openapi.json).

## Run it

Requirements: a stable Rust toolchain (1.88 or newer).

```bash
cp .env.example .env          # fill in SUPABASE_URL, SUPABASE_SERVICE_ROLE_KEY, KMERHOSTING_GATEWAY_SECRET
set -a; . ./.env; set +a
cargo run --release           # listens on HOST:PORT (127.0.0.1:8787 by default)
```

The settings are the same environment variables as the TypeScript service: `SUPABASE_URL`, `SUPABASE_SERVICE_ROLE_KEY`, `KMERHOSTING_GATEWAY_SECRET`, `HOST`, `PORT`, `NODE_ENV`, `CORS_ORIGINS`, `DASHBOARD_URL`, and the optional product addresses `DOMAIN_API_URL`, `EMAIL_API_URL`, `HOSTING_API_URL`, `LXC_API_URL`, `KVM_API_URL`. `NODE_ENV=production` keeps its meaning (explicit HTTPS CORS origins and an HTTPS dashboard only). `RUST_LOG` sets the log level.

Checks, as CI runs them:

```bash
cargo fmt --check
cargo clippy --all-targets --all-features -- -D warnings
cargo test
cargo build --release
scripts/check-rapidoc.sh      # the vendored RapiDoc is rapidoc 9.3.8
```

With Docker:

```bash
docker build -t kmerhosting-api .
docker run --env-file .env -e HOST=0.0.0.0 -p 8787:8787 kmerhosting-api
```

## Layout

| Path | What it is |
| --- | --- |
| `src/routes.rs` | Every route, authentication, idempotency, usage records (TypeScript `src/index.ts`) |
| `src/security.rs` | Bearer parsing, SHA-256 key hashes, scopes, IPv4 allowlists, rate-limit headers |
| `src/store.rs` | Supabase PostgREST client with the service-role key (`src/supabase.ts`) |
| `src/gateway.rs` | Signed calls to the product services (`src/gateway.ts`) |
| `src/charges.rs` | Merchant charge requests (`src/charges.ts`) |
| `src/catalog.rs`, `src/delegated.rs` | Account operations, signed calls to the dashboard functions |
| `src/guard.rs` | Free plans and free hosting refused, per-account operation quotas |
| `src/openapi.rs`, `src/openapi.json` | The OpenAPI 3.1 document (`src/openapi.ts`) |
| `src/config.rs` | Settings from the environment (`src/config.ts`) |
| `src/js.rs` | `JSON.stringify` / `String()` semantics, so the JSON on the wire is unchanged |
| `assets/rapidoc/` | RapiDoc served at `/docs` (rapidoc 9.3.8, MIT, no React) |
| `tests/` | Contract, charge and gateway tests (ports of the Bun tests), catalogue and anti-abuse tests |
| `deploy/` | systemd units, auto-deploy timer and script, nginx site |

See [PORTING.md](../PORTING.md) for the feature-by-feature parity table.

## Deployment

Production runs the static build attached to each GitHub release; the server has no compiler. [DEPLOY-PROD.md](../DEPLOY-PROD.md) gives the layout that runs today (`api.kmerhosting.com.service` on `127.0.0.1:28790`, user `kmerapi`, `/etc/api.kmerhosting.com.env`), which `deploy/api.kmerhosting.com.release.env` targets, and how a release is installed and rolled back. The auto-deploy timer and script in `deploy/` build `main` on the server: they belong to the Bun layout and are not enabled in production.

[DEPLOY-TEST.md](../DEPLOY-TEST.md) runs a read-only copy on `api-test.kmerhosting.com` (`KH_API_READ_ONLY=true`).

## Documentation

- [Interactive documentation](https://api.kmerhosting.com/docs)
- [OpenAPI specification](https://api.kmerhosting.com/openapi.json)
- [SDKs](https://github.com/KmerHosting/sdk)
- [Issues](https://github.com/KmerHosting/api/issues)


## Public domain availability search

Domain availability search is intentionally public and separate from authenticated account operations:

- `GET https://api.kmerhosting.com/api/domain-search?domain=example.com`
- `GET https://api.kmerhosting.com/api/domain-search?domains=example.com,example.org`
- `POST https://api.kmerhosting.com/api/domain-search` with up to 20 domains

No API key is required. The operation is included in the OpenAPI document with an operation-level server pointing to `api.kmerhosting.com`. Domains, Email Hosting and Shared Hosting are managed in the dashboard (`https://dash.kmerhosting.com`); the old domain., email. and shared.kmerhosting.com portals redirect there. The previous search address `https://domain.kmerhosting.com/api/domain-search` still answers for older clients.

This gateway documents the search but does not implement it, exactly like the TypeScript gateway: its handler answers `404 not_found` on `/api/domain-search`, and the nginx site in `deploy/` sends every path to it. See PORTING.md.
