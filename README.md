<div align="center">

<picture>
  <source media="(prefers-color-scheme: dark)" srcset=".github/assets/logo-inline-white.png">
  <img src=".github/assets/logo-inline-blue.png" alt="KmerHosting" height="56">
</picture>

# KmerHosting API

**Manage your KmerHosting services from your own servers. The public API, in Rust.**

[![CI](https://github.com/KmerHosting/api-rust/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/KmerHosting/api-rust/actions/workflows/ci.yml)
[![License: AGPL-3.0](https://img.shields.io/badge/license-AGPL--3.0-blue.svg)](LICENSE)
[![Rust 1.88+](https://img.shields.io/badge/rust-1.88%2B-orange.svg?logo=rust)](https://www.rust-lang.org)
[![Ubuntu 24.04](https://img.shields.io/badge/CI-Ubuntu%2024.04-e95420.svg?logo=ubuntu&logoColor=white)](.github/workflows/ci.yml)
[![API v1](https://img.shields.io/badge/API-v1-161616.svg)](https://api.kmerhosting.com/docs)
[![OpenAPI 3.1](https://img.shields.io/badge/OpenAPI-3.1-85ea2d.svg)](https://api.kmerhosting.com/openapi.json)

[Documentation](https://api.kmerhosting.com/docs) · [OpenAPI](https://api.kmerhosting.com/openapi.json) · [Development](docs/DEVELOPMENT.md) · [Production](DEPLOY-PROD.md)

</div>

---

Everything a customer can do in the KmerHosting Dashboard for their own account: profile,
notifications, support tickets, billing documents, credit recharges, Domains and DNS, Email Hosting,
Shared and Reseller Hosting, LXC and existing KVM servers, the partner and reseller program and the
affiliate program. Every action is limited to the resources of the authenticated account.

## Quick start

```sh
export KMERHOSTING_API_KEY="kh_live_..."
curl https://api.kmerhosting.com/v1/services \
  -H "Authorization: Bearer $KMERHOSTING_API_KEY"
```

- **Writes** need an `Idempotency-Key` header.
- **Purchases and renewals** are paid from account credit, with the `orders:write` scope.
- **Recharges** start a CamerPay or NotchPay payment; the customer confirms it on the payment page.
- **Pending orders and failed recharges:** list orders with their payment link, pay one from credit, retry or abandon a failed recharge.
- **Dangerous operations** need their own scope and a key locked to trusted IPv4 addresses.
- **Charge requests** let merchant applications ask a customer to pay from their credit.
- **Keys stay on your server**, never in browser code, apps or logs.

## Run it

```sh
cp .env.example .env        # SUPABASE_URL, SUPABASE_SERVICE_ROLE_KEY, KMERHOSTING_GATEWAY_SECRET
set -a; . ./.env; set +a
cargo run --release         # http://127.0.0.1:8787, docs at /docs
```

## Production

Serves [api.kmerhosting.com](https://api.kmerhosting.com/docs). `deploy/` holds the systemd
unit, the nginx site and the release deploy script. [DEPLOY-PROD.md](DEPLOY-PROD.md) covers
deployment, health checks, rollback and updates from GitHub releases.

## License

[GNU Affero General Public License v3.0](LICENSE). Use of the hosted KmerHosting API is subject to
KmerHosting terms. The bundled RapiDoc files keep their MIT license (`assets/rapidoc/LICENSE`).
