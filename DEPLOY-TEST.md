# Test deployment: api-test.kmerhosting.com

A **read-only** copy of the public API on its own domain, next to production, to try the Rust
port (and the MCP server's test copy) before the switch. It uses the **production Supabase
project** and production API keys, so it runs with `KH_API_READ_ONLY=true`: every read works,
and every request that would change something answers `403 read_only` before authentication.

## Rules

- Never stop, restart, edit or replace `api.kmerhosting.com.service`, its auto-deploy timer,
  `/etc/api.kmerhosting.com.env`, its nginx site or its certificate. Everything here is new.
- Never change Supabase (no migration, function deploy, secret or setting).
- Run `nginx -t` before every `systemctl reload nginx`; if it fails, remove the new site and stop.

## Layout

| What | Where |
| --- | --- |
| Checkout | `/opt/kmerhosting-test/api-rust` |
| Binary | `/opt/kmerhosting-test/bin/kmerhosting-api` |
| Settings | `/etc/kmerhosting-test/api.env` (mode 640, owner `root:kmerapi`) |
| Unit | `kmerhosting-api-test.service` ([deploy/test/](deploy/test/kmerhosting-api-test.service)) |
| Port | `127.0.0.1:18790`; check it is free with `ss -ltn` |
| nginx | [deploy/test/api-test.kmerhosting.com.conf](deploy/test/api-test.kmerhosting.com.conf) |
| Health | `curl -fsS https://api-test.kmerhosting.com/health` |

The unit sets `KH_API_READ_ONLY=true`, `HOST` and `PORT` on its command line, so `api.env`
cannot turn read-only mode off.

## Requirements

- DNS: `api-test.kmerhosting.com` points to this server.
- Rust stable (1.85 or later). The `kmerapi` user of production (`useradd --system kmerapi` if
  this server has none).

## Build

```sh
git clone https://github.com/KmerHosting/api-rust /opt/kmerhosting-test/api-rust
cd /opt/kmerhosting-test/api-rust
cargo build --release --locked
install -D -m 0755 target/release/kmerhosting-api /opt/kmerhosting-test/bin/kmerhosting-api
```

## Settings

`/etc/kmerhosting-test/api.env`, starting from the production values:

| Variable | Test value |
| --- | --- |
| `NODE_ENV` | `production` |
| `SUPABASE_URL`, `SUPABASE_SERVICE_ROLE_KEY` | production values |
| `KMERHOSTING_GATEWAY_SECRET` | production value |
| `DASHBOARD_URL` | `https://dash-test.kmerhosting.com` |
| `LXC_API_URL` | `https://lxc-test.kmerhosting.com/api/internal` (the read-only LXC copy) |
| `CORS_ORIGINS` | as production (empty by default) |
| `DOMAIN_API_URL`, `EMAIL_API_URL`, `HOSTING_API_URL`, `KVM_API_URL` | unset (production functions; only reads reach them) |

`HOST`, `PORT` and `KH_API_READ_ONLY` are ignored in this file (the unit sets them).

## Install

```sh
install -d -m 750 -g kmerapi /etc/kmerhosting-test
# write /etc/kmerhosting-test/api.env, then:
chown root:kmerapi /etc/kmerhosting-test/api.env && chmod 640 /etc/kmerhosting-test/api.env
certbot certonly --nginx -d api-test.kmerhosting.com
cp deploy/test/api-test.kmerhosting.com.conf /etc/nginx/sites-available/
ln -s /etc/nginx/sites-available/api-test.kmerhosting.com.conf /etc/nginx/sites-enabled/
nginx -t && systemctl reload nginx
cp deploy/test/kmerhosting-api-test.service /etc/systemd/system/
systemctl daemon-reload && systemctl enable --now kmerhosting-api-test
curl -fsS http://127.0.0.1:18790/health
curl -s -X POST http://127.0.0.1:18790/v1/domains/register   # {"error":{"code":"read_only",…}}
curl -fsS https://api-test.kmerhosting.com/docs >/dev/null && echo docs ok
```

Stop and remove the unit if the POST does not answer `read_only`.

## Update

```sh
cd /opt/kmerhosting-test/api-rust && git pull --ff-only
# then the Build section again, and:
systemctl restart kmerhosting-api-test
```

## What is still real

- API keys and OAuth tokens are the production ones; a read marks the key as used
  (`last_used_at`) and writes an API usage record, as production does.
- Reads return real customer data: test with your own key.

No Supabase or Cloudflare setting is needed for this copy.

## Remove

```sh
systemctl disable --now kmerhosting-api-test
rm /etc/systemd/system/kmerhosting-api-test.service /etc/nginx/sites-enabled/api-test.kmerhosting.com.conf
nginx -t && systemctl reload nginx && systemctl daemon-reload
rm /etc/kmerhosting-test/api.env
```
