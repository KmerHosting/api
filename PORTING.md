# Porting notes: KmerHosting/api (Bun, TypeScript) to Rust

Source: KmerHosting/api at `dc958c1` ("feat: charge requests for merchant applications"). Target: this repository.

The goal is a drop-in replacement: same HTTP contract, same Supabase calls, same environment, same deploy layout. Supabase stays the backend. The four reference migrations are in `api/migrations` of the private KmerHosting/kmerhosting-supabase; they are already applied to the production database. Nothing in this port writes schema.

## How the port keeps the wire format identical

- **Hand-written dispatch.** `src/routes.rs::route` checks the routes in the same order, with the same regular expressions (case-insensitive ids, the KVM snapshot-id pattern), as the TypeScript `handle`. axum is only the HTTP server (one fallback handler), so a wrong method falls through to the same `404 not_found` body instead of axum's `405`, and one trailing slash is ignored as before.
- **JavaScript JSON semantics** (`src/js.rs`). Bun parsed every document into JavaScript values and printed them with `JSON.stringify`. The port prints every outgoing JSON (responses, PostgREST bodies, product bodies) with `js::stringify`: numbers as JavaScript prints them (`3.0` becomes `3`, `1e21` becomes `1e+21`), keys in insertion order (`serde_json` with `preserve_order`) except array-index keys first, `undefined` members left out. This also keeps the product body hash and HMAC signature identical.
- **OpenAPI.** `src/openapi.json` is the document as `src/openapi.ts` built it before its post-processing loop; `openapi::document` runs the same loop (a `429` response on every authenticated operation, an `operationId` on every operation). `tests/fixtures/openapi.ts.json` is `JSON.stringify(openapi)` produced by running the TypeScript module with Bun; the test `serves_the_openapi_document_byte_for_byte_as_the_typescript_service` compares the served bytes with it.
- **Documentation page.** The TypeScript service served Swagger UI (swagger-ui-dist 5.17.14), which is built with React. On the owner's request (no React anywhere), `/docs` now uses RapiDoc 9.3.8 (Lit web components, MIT), vendored in `assets/rapidoc/` and compiled into the binary; `scripts/check-rapidoc.sh` (run in CI) downloads the npm tarball, checks its integrity hash, and checks the files are byte-identical. `/docs` reads the same `/openapi.json`; the page looks different from Swagger UI, and `/docs/swagger-ui.css` and `/docs/swagger-ui-bundle.js` are gone (404).

## Parity table

| Source | Rust | Status |
| --- | --- | --- |
| `OPTIONS *` (204, CORS headers) | `routes.rs` `route` | ported |
| `GET /health` | `route` | ported |
| `GET /openapi.json` | `route`, `openapi.rs` | ported, byte-identical (tested) |
| `GET /docs`, `/docs/swagger-ui.css`, `/docs/swagger-ui-bundle.js` | `route`, `assets/rapidoc/` (`/docs/rapidoc-min.js`) | changed: RapiDoc instead of Swagger UI, on the owner's request |
| `GET /v1/account` | `Read::Account` | ported |
| `GET /v1/account/api-usage` (entries + summary) | `Read::ApiUsage` | ported |
| `POST /v1/charge-requests` | `merchant_route`, `charges.rs` | ported |
| `GET /v1/charge-requests/{id}` | `merchant_route`, `charges.rs` | ported |
| `GET /v1/services`, `GET /v1/services/{id}` | `Read::Services`, `Read::Service` | ported |
| `GET /v1/domains` (empty list when not linked) | `Read::Domains` | ported |
| `GET /v1/domains/{id}`, `GET .../dns` | `Read::Forward` (domain service) | ported |
| `PUT /v1/domains/{id}/auto-renew`, `.../nameservers` | `write_route` | ported |
| `POST/PUT/DELETE /v1/domains/{id}/dns[/{record}]` | `write_route` | ported |
| `GET /v1/email/services` | `Read::EmailServices` | ported |
| `POST /v1/email/services/{id}/provision`, `.../dns/sync` | `write_route` | ported |
| `GET /v1/hosting/services`, `GET .../{id}/stats` | `Read::HostingServices`, `Read::Forward` | ported (ownership check kept) |
| `POST /v1/hosting/services/{id}/panel-access` | `write_route` | ported (ownership check kept) |
| `/v1/vps/*` (410 `vps_resource_retired`) | `route` | ported |
| `GET /v1/lxc/instances`, `/{id}`, `/{id}/metrics`, `/{id}/snapshots` | `Read::Forward` (LXC service) | ported |
| `POST /v1/lxc/instances/{id}/actions`, `snapshots`, `password`, `reinstall`, `terminal-ticket` | `write_route` | ported |
| `PUT /v1/lxc/instances/{id}/auto-renew`, `billing-period` | `write_route` | ported |
| `GET /v1/kvm/instances`, `/{id}`, `/{id}/snapshots` | `Read::KvmList`, `Read::Forward` | ported (ownership check kept) |
| `POST /v1/kvm/instances/{id}/actions`, `password`, `renew`, `cancel`, `keep-service` | `write_route` | ported |
| `PUT /v1/kvm/instances/{id}/auto-renew` | `write_route` | ported |
| `POST/PATCH/DELETE /v1/kvm/instances/{id}/snapshots[/{snapshot}]`, `POST .../snapshots/rollback` | `write_route` | ported |
| 404 `not_found` fallback, 500 `internal_error` with logged request id | `route`, `error_response` | ported |
| `/api/domain-search`, `/api/domain/domain-search-fast` | documented in OpenAPI only | not implemented, as in the source (the TypeScript `handle` answers 404 there too) |
| API keys: SHA-256 lookup, active check, scope-schema check, rate-limit RPC, `last_used_at` | `authenticate` | ported |
| OAuth tokens: same, with the OAuth tables and RPCs | `authenticate` | ported |
| Scopes, dangerous-scope IPv4 allowlist (`X-Real-IP` only) | `security.rs` | ported |
| Idempotency: claim / conflict / pending / replay / complete RPCs, request fingerprint | `write_route` | ported |
| Usage records (`dashboard_api_key_usage`, `dashboard_oauth_usage`), errors ignored | `record_usage` | ported, same columns and order |
| Product identity lookup (`dashboard_product_identities`) | `store.rs` `Store::product_identity` | ported |
| Product gateway: service-role key, HMAC signature, `?path=` for LXC/KVM | `gateway.rs` | ported |
| Upstream error mapping (`product_request_failed` fallback, 502 for odd statuses) | `gateway::product_error` | ported |
| `src/config.ts` (variables, defaults, production checks, error messages) | `config.rs` | ported |
| (none) free plans, free hosting writes, per-account operation quotas | `guard.rs`, `write_route`, `read_route`, `merchant_route` | added after the port: no TypeScript counterpart |
| `tests/contract.test.ts` | `tests/contract.rs` | ported and extended (product forwarding bodies, usage records, CORS, OpenAPI bytes) |
| `tests/charges.test.ts` | `tests/charges.rs` | ported and extended |
| `tests/gateway.test.ts` | `tests/gateway.rs`, `gateway.rs` unit tests | ported; the signature is now verified, not only its shape |
| `tests/security.test.ts`, `tests/config.test.ts` | unit tests in `security.rs`, `config.rs` | ported and extended |
| `Dockerfile` (Bun Alpine) | `Dockerfile` (Rust builder, distroless runtime, non-root) | ported |
| `deploy/api.kmerhosting.com.service` | same file | ported: runs `bin/kmerhosting-api` |
| `deploy/api.kmerhosting.com-deploy` | same file | ported: `cargo test`, `cargo build --release`, atomic binary swap, restart, health check |
| `deploy/*-auto-deploy.{service,timer}`, `deploy/nginx/api.kmerhosting.com.conf` | same files | copied unchanged (same paths, port 8790, domain) |
| `.github/workflows/ci.yml` (typecheck, bun test) | `.github/workflows/ci.yml` | ported and extended (fmt, clippy, tests, release build, local smoke of the binary, RapiDoc asset check, cargo audit, ShellCheck, Docker build) |
| `.github/workflows/smoke.yml` + `smoke.sh` + `smoke-checks.txt` | same files | ported; on demand only until this service is deployed (see the workflow header). The same script also runs in CI against the local binary with `.github/local-checks.txt` |
| `supabase/migrations/*` | none | in `api/migrations` of KmerHosting/kmerhosting-supabase, already applied |

## Intentional differences (please review)

1. **RPCs returning `void`.** `complete_dashboard_api_idempotency_key` and `complete_dashboard_oauth_idempotency_key` return `void`. Current PostgREST answers such calls with `204 No Content` and an empty body, and the TypeScript `rpc` then calls `response.json()`, which throws on an empty body: the write would have succeeded but the client would get `500 internal_error`. The Rust `rpc` reads an empty body as `null` instead. If production PostgREST answers these calls with a JSON body, there is no visible difference.
2. **Request body limit.** Bun accepts bodies up to 128 MiB; the Rust server reads at most 1 MiB and answers `413` beyond. nginx already caps bodies at 64 KiB in production, so no real request is affected.
3. **Outgoing timeout.** `fetch` had no timeout. Supabase and product calls now give up after 60 seconds (nginx's default proxy timeout, so the client would have seen a 504 anyway); the failure is a logged `500 internal_error`, like any other failed call.
4. **Logs.** Startup and error lines are the same text, printed through `tracing` (timestamp and level added; no colours when not on a terminal). Unexpected errors are logged as `{"request_id":...,"message":...}` as before.
5. **Invalid `PORT`.** Bun would have tried `Number(PORT)` and failed to listen; the Rust server stops at start-up with `Invalid PORT: ...`.
6. **Read-only test copy (added).** `KH_API_READ_ONLY=true` answers every request but `GET`, `HEAD` and `OPTIONS` with `403 read_only`, before authentication. Unset in production; see DEPLOY-TEST.md.

Edge cases that keep JavaScript behaviour on purpose: an unparseable `expires_at` never counts as expired (`Date.parse` gives `NaN`), `allowed_ipv4` entries are compared with `String(entry)`, a body field that is absent is left out of the product body (not sent as `null`), and an upper-case route segment such as `/v1/email/services/{id}/PROVISION` still matches the case-insensitive pattern and is handled exactly as the TypeScript code handled it.

## Not ported

Nothing of the gateway's behaviour is left out. The public domain search paths are documented but not served, exactly as in the source.
