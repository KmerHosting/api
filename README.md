# KmerHosting API (Rust)

A simple server-side API for managing your KmerHosting services, written in Rust.

This repository is the Rust port of [KmerHosting/api](https://github.com/KmerHosting/api). It serves the same contract, byte for byte: same paths, methods, JSON fields, status codes, error bodies, headers and OpenAPI document. Supabase stays the backend. **The Supabase schema (migrations) and Edge Functions remain in KmerHosting/api** and in the Supabase project; this repository only talks to them.

[![API](https://img.shields.io/badge/API-v1-161616)](https://api.kmerhosting.com/docs)
[![OpenAPI](https://img.shields.io/badge/OpenAPI-3.1-85ea2d)](https://api.kmerhosting.com/openapi.json)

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

- Account, API activity and services
- Domains, DNS and nameservers
- Email Hosting
- Shared Hosting
- LXC VPS inventory, metrics, power, snapshots, credentials, reinstall, terminal tickets and subscription settings
- Existing KVM VPS inventory, power, credentials, lifecycle and snapshots

Supported actions are limited to resources owned by the authenticated account.

## Charge requests (merchant applications)

`POST /v1/charge-requests` asks a customer to pay from their KmerHosting account credit and returns an `approval_url` on the dashboard; `GET /v1/charge-requests/{id}` reports `pending`, `paid`, `cancelled`, `expired` or `failed`. Only the customer can approve, once. Both need a merchant key: the `charges:write` scope is granted by KmerHosting, cannot be chosen when creating a key, and works only from registered IPv4 addresses. See the OpenAPI contract for the fields.

## Safe requests

Every write request requires an idempotency key:

```bash
curl -X POST https://api.kmerhosting.com/v1/example \
  -H "Authorization: Bearer $KMERHOSTING_API_KEY" \
  -H "Idempotency-Key: a-unique-request-id"
```

API activity is available with the `account:usage:read` scope at `GET /v1/account/api-usage`; it includes every route, operation ID, statuses and source IPv4 values. Dangerous infrastructure operations require their dedicated scope and an API key restricted to trusted IPv4 addresses. Root-password values and temporary access secrets are accepted or returned only by their specific short-lived operation and are never stored in activity logs. The API does not expose provider credentials, direct purchases, transfers, ownership changes, raw provider proxies, or internal administration tools.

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
| `src/openapi.rs`, `src/openapi.json` | The OpenAPI 3.1 document (`src/openapi.ts`) |
| `src/config.rs` | Settings from the environment (`src/config.ts`) |
| `src/js.rs` | `JSON.stringify` / `String()` semantics, so the JSON on the wire is unchanged |
| `assets/rapidoc/` | RapiDoc served at `/docs` (rapidoc 9.3.8, MIT, no React) |
| `tests/` | Contract, charge and gateway tests (ports of the Bun tests) |
| `deploy/` | systemd units, auto-deploy timer and script, nginx site |

See [PORTING.md](PORTING.md) for the feature-by-feature parity table.

## Deployment

The `deploy/` files keep the TypeScript service's layout: `/opt/api.kmerhosting.com`, user `kmerapi`, `/etc/api.kmerhosting.com.env`, nginx in front on `api.kmerhosting.com` proxying to `127.0.0.1:8790`. The auto-deploy timer pulls `main` every two minutes; the deploy script runs `cargo test` and `cargo build --release`, swaps `bin/kmerhosting-api` and restarts the service. The server needs a Rust toolchain for the `kmerapi` user.

[DEPLOY-TEST.md](DEPLOY-TEST.md) runs a read-only copy on `api-test.kmerhosting.com` (`KH_API_READ_ONLY=true`).

## Documentation

- [Interactive documentation](https://api.kmerhosting.com/docs)
- [OpenAPI specification](https://api.kmerhosting.com/openapi.json)
- [SDKs](https://github.com/KmerHosting/sdk)
- [Issues](https://github.com/KmerHosting/api/issues)

## License

Proprietary. KmerHosting API access is subject to KmerHosting terms. The vendored RapiDoc files keep their MIT license (`assets/rapidoc/LICENSE.txt`).

## Public domain availability search

Domain availability search is intentionally public and separate from authenticated account operations:

- `GET https://api.kmerhosting.com/api/domain-search?domain=example.com`
- `GET https://api.kmerhosting.com/api/domain-search?domains=example.com,example.org`
- `POST https://api.kmerhosting.com/api/domain-search` with up to 20 domains

No API key is required. The operation is included in the OpenAPI document with an operation-level server pointing to `api.kmerhosting.com`. Domains, Email Hosting and Shared Hosting are managed in the dashboard (`https://dash.kmerhosting.com`); the old domain., email. and shared.kmerhosting.com portals redirect there. The previous search address `https://domain.kmerhosting.com/api/domain-search` still answers for older clients.

This gateway documents the search but does not implement it, exactly like the TypeScript gateway: its handler answers `404 not_found` on `/api/domain-search`, and the nginx site in `deploy/` sends every path to it. See PORTING.md.
