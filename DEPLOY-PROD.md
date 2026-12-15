# Production cutover: api.kmerhosting.com

The Rust gateway is a drop-in replacement for the Bun one: same routes and JSON, same environment
file, user and port. It starts on port 28790 next to the running gateway, nginx switches only after
the health checks pass, and the Bun gateway keeps running so one nginx reload rolls back.

Supabase is not changed (no migration: they stay in `KmerHosting/api`). Run everything as root.

## What changes

| | Bun (now) | Rust (during cutover) | Rust (finished) |
| --- | --- | --- | --- |
| Unit | `api.kmerhosting.com.service` | `api.kmerhosting.com-rust.service` | `api.kmerhosting.com.service` |
| Port | `127.0.0.1:8790` | `127.0.0.1:28790` | `127.0.0.1:8790` |
| Code | `/opt/api.kmerhosting.com` | `/opt/api.kmerhosting.com-rust` | `/opt/api.kmerhosting.com` |
| Settings | `/etc/api.kmerhosting.com.env` | same file, unchanged | same |
| Health | `GET /health` | same | same |

## Environment

The same names as the Bun gateway, read from `/etc/api.kmerhosting.com.env`:
`SUPABASE_URL`, `SUPABASE_SERVICE_ROLE_KEY`, `KMERHOSTING_GATEWAY_SECRET`, `DASHBOARD_URL`,
`LXC_API_URL`, `DOMAIN_API_URL`, `EMAIL_API_URL`, `HOSTING_API_URL`, `KVM_API_URL`,
`CORS_ORIGINS`, `NODE_ENV`, `HOST`, `PORT`. Nothing is renamed. One name is new and must **not**
be set in production: `KH_API_READ_ONLY` (it makes every write answer 403; only the test copy uses
it). Check:

```sh
grep -c '^KH_API_READ_ONLY' /etc/api.kmerhosting.com.env    # 0
```

## 1. Stop the old auto-deploy and build

```sh
systemctl disable --now api.kmerhosting.com-auto-deploy.timer
runuser -u kmerapi -- git clone https://github.com/KmerHosting/api-rust /opt/api.kmerhosting.com-rust
cd /opt/api.kmerhosting.com-rust
runuser -u kmerapi -- cargo test --locked --quiet
runuser -u kmerapi -- cargo build --release --locked --quiet
runuser -u kmerapi -- install -D -m 0755 target/release/kmerhosting-api bin/kmerhosting-api
```

`kmerapi` needs a Rust toolchain (1.85+): rustup as that user, or `cargo` in `/usr/local/bin`.

## 2. Start it on port 28790

`env` sets the port last, so it wins over `PORT` in the settings file.

```sh
sed -e 's#WorkingDirectory=/opt/api.kmerhosting.com#WorkingDirectory=/opt/api.kmerhosting.com-rust#' \
    -e 's#ReadWritePaths=/opt/api.kmerhosting.com#ReadWritePaths=/opt/api.kmerhosting.com-rust#' \
    -e 's#^ExecStart=.*#ExecStart=/usr/bin/env HOST=127.0.0.1 PORT=28790 /opt/api.kmerhosting.com-rust/bin/kmerhosting-api#' \
    -e 's#^Description=.*#Description=api.kmerhosting.com public API (Rust, cutover)#' \
    deploy/api.kmerhosting.com.service > /etc/systemd/system/api.kmerhosting.com-rust.service
systemctl daemon-reload && systemctl enable --now api.kmerhosting.com-rust
```

## 3. Health checks (all must pass)

```sh
curl -fsS http://127.0.0.1:28790/health
diff <(curl -fsS http://127.0.0.1:8790/openapi.json) <(curl -fsS http://127.0.0.1:28790/openapi.json) && echo same-contract
curl -s -o /dev/null -w '%{http_code}\n' http://127.0.0.1:28790/v1/account     # 401 without a key
# With a real API key of your own account (reads only):
curl -fsS -H "Authorization: Bearer $KEY" http://127.0.0.1:28790/v1/account | head -c 200
curl -fsS -H "Authorization: Bearer $KEY" http://127.0.0.1:28790/v1/services | head -c 200
journalctl -u api.kmerhosting.com-rust -n 50 --no-pager                       # no ERROR, no key in the log
```

## 4. Switch nginx

```sh
site=$(readlink -f "$(grep -rl 'server_name api.kmerhosting.com' /etc/nginx/sites-enabled/ | head -n1)"); echo "$site"
cp -a "$site" /root/api.nginx.before-rust
sed -i 's#proxy_pass http://127.0.0.1:8790#proxy_pass http://127.0.0.1:28790#g' "$site"
nginx -t && systemctl reload nginx
curl -fsS https://api.kmerhosting.com/health
```

Watch `journalctl -fu api.kmerhosting.com-rust` and the CLI and MCP (they call this API) for
15 minutes.

## Rollback (seconds)

```sh
cp -a /root/api.nginx.before-rust "$site" && nginx -t && systemctl reload nginx
```

## 5. Finish (after 48 hours without problems)

```sh
cp -a /etc/systemd/system/api.kmerhosting.com.service /root/api.kmerhosting.com.service.bun
systemctl stop api.kmerhosting.com.service
mv /opt/api.kmerhosting.com /opt/api.kmerhosting.com-bun && mv /opt/api.kmerhosting.com-rust /opt/api.kmerhosting.com
install -m 0644 /opt/api.kmerhosting.com/deploy/api.kmerhosting.com.service /opt/api.kmerhosting.com/deploy/api.kmerhosting.com-auto-deploy.* /etc/systemd/system/
install -m 0755 /opt/api.kmerhosting.com/deploy/api.kmerhosting.com-deploy /usr/local/sbin/api.kmerhosting.com-deploy
systemctl daemon-reload && systemctl start api.kmerhosting.com.service
curl -fsS http://127.0.0.1:8790/health
sed -i 's#proxy_pass http://127.0.0.1:28790#proxy_pass http://127.0.0.1:8790#g' "$site"
nginx -t && systemctl reload nginx
systemctl disable --now api.kmerhosting.com-rust && systemctl enable --now api.kmerhosting.com-auto-deploy.timer
```

The timer then deploys each verified `main` of this repository, as it did for the Bun one.
