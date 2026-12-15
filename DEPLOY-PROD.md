# Production cutover: api.kmerhosting.com

> **New server from zero:** follow `NEW-SERVER.md` in the private `KmerHosting/kmerhosting-supabase`
> (what runs where, ports, DNS, values to copy, final checks). This file covers the switch on the
> current server.

The Rust gateway is a drop-in replacement for the Bun one: same routes and JSON, same environment
file, user and port. It starts on port 28790 next to the running gateway, nginx switches only after
the health checks pass, and the Bun gateway keeps running so one nginx reload rolls back.

Supabase is not changed (its migrations, in `api/migrations` of the private KmerHosting/kmerhosting-supabase, are already applied). Run everything as root.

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

## 1. Stop the old auto-deploy and get the binary

Production has no Rust toolchain and needs none: the binary comes from a GitHub release, or from the
build host (host77). The Rust service reuses the account of the running service.

```sh
systemctl disable --now api.kmerhosting.com-auto-deploy.timer
svc_user=$(systemctl show -p User --value api.kmerhosting.com.service); echo "${svc_user:?the old unit has no User=}"
install -d -o "$svc_user" -g "$svc_user" /opt/api.kmerhosting.com-rust /opt/api.kmerhosting.com-rust/bin
```

**From a GitHub release** (each release carries a static x86_64 Linux build and its SHA-256):

```sh
cd "$(mktemp -d)"
base=https://github.com/KmerHosting/api-rust/releases/latest/download   # or .../releases/download/<tag>
curl -fsSLO "$base/kmerhosting-api-x86_64-linux.tar.gz" && curl -fsSLO "$base/kmerhosting-api-x86_64-linux.tar.gz.sha256"
sha256sum -c kmerhosting-api-x86_64-linux.tar.gz.sha256
tar -xzf kmerhosting-api-x86_64-linux.tar.gz -C /opt/api.kmerhosting.com-rust    # bin/, deploy/, VERSION
```

**Or from the build host**, if no release is published yet:

```sh
# On host77:
git clone https://github.com/KmerHosting/api-rust && cd api-rust
cargo test --locked --quiet && cargo build --release --locked
scp target/release/kmerhosting-api root@PRODUCTION:/opt/api.kmerhosting.com-rust/bin/
scp -r deploy root@PRODUCTION:/opt/api.kmerhosting.com-rust/
```

A glibc build from host77 runs on production when host77's Ubuntu is not newer
(`ldd --version | head -n1` on both). The release build is static and runs on any x86_64 Linux.

```sh
chown -R "$svc_user:$svc_user" /opt/api.kmerhosting.com-rust && chmod 0755 /opt/api.kmerhosting.com-rust/bin/kmerhosting-api
```

## 2. Start it on port 28790

The unit is made from the running one, so it keeps its account, settings file and limits. `env`
sets the port last, so it wins over the settings file.

```sh
old=$(systemctl show -p FragmentPath --value api.kmerhosting.com.service); echo "$old"
sed -e 's#^WorkingDirectory=.*#WorkingDirectory=/opt/api.kmerhosting.com-rust#' \
    -e 's#^ReadWritePaths=/opt/api.kmerhosting.com$#ReadWritePaths=/opt/api.kmerhosting.com-rust#' \
    -e 's#^ExecStart=.*#ExecStart=/usr/bin/env HOST=127.0.0.1 PORT=28790 /opt/api.kmerhosting.com-rust/bin/kmerhosting-api#' \
    -e '/^ExecStartPre=/d' \
    -e 's#^Description=.*#Description=api.kmerhosting.com public API (Rust, cutover)#' \
    "$old" > /etc/systemd/system/api.kmerhosting.com-rust.service
diff "$old" /etc/systemd/system/api.kmerhosting.com-rust.service   # only these lines differ; fix any other path by hand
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
site=$(readlink -f "$(grep -Rl 'server_name api.kmerhosting.com' /etc/nginx/sites-enabled/ /etc/nginx/conf.d/ | head -n1)"); echo "$site"
grep -n proxy_pass "$site"   # the old port must be there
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

The Rust build moves to the usual folder, unit and port (a restart of a few seconds), and the
Bun folder and unit are kept aside to go back if ever needed.

```sh
old=$(systemctl show -p FragmentPath --value api.kmerhosting.com.service); echo "$old"
cp -a "$old" /root/api.kmerhosting.com.service.bun
systemctl stop api.kmerhosting.com.service
mv /opt/api.kmerhosting.com /opt/api.kmerhosting.com-bun && mv /opt/api.kmerhosting.com-rust /opt/api.kmerhosting.com
sed -e 's#/opt/api.kmerhosting.com-rust#/opt/api.kmerhosting.com#g' -e 's#PORT=28790 #PORT=8790 #' -e 's# (Rust, cutover)##' \
    /etc/systemd/system/api.kmerhosting.com-rust.service > "$old"
systemctl daemon-reload && systemctl start api.kmerhosting.com.service
curl -fsS http://127.0.0.1:8790/health
site=$(readlink -f "$(grep -Rl 'server_name api.kmerhosting.com' /etc/nginx/sites-enabled/ /etc/nginx/conf.d/ | head -n1)")
sed -i 's#proxy_pass http://127.0.0.1:28790#proxy_pass http://127.0.0.1:8790#g' "$site"
nginx -t && systemctl reload nginx
systemctl disable --now api.kmerhosting.com-rust && rm /etc/systemd/system/api.kmerhosting.com-rust.service && systemctl daemon-reload
```

## Updates from GitHub releases

Each release that Release Please publishes gets a static build attached by GitHub Actions
(`artifacts.yml`). The server only downloads it: no compiler, no checkout, no token (public
repository). The timer checks every five minutes; a release whose health check fails is switched
back at once and not retried.

**Production today: the cutover layout.** Step 5 is not done yet. nginx sends the traffic to
`api.kmerhosting.com-rust.service` on `127.0.0.1:28790`, the live binary is
`/opt/api.kmerhosting.com-rust/bin/kmerhosting-api`, and the Bun unit `api.kmerhosting.com.service` (port 8790) still
runs without traffic: leave it alone. `deploy/api.kmerhosting.com.release.env` targets this layout. No timer is
enabled: each release is installed by hand, one service at a time (replace `vX.Y.Z` with the tag):

```sh
install -d -m 0700 /root/kh-release && cd /root/kh-release
raw=https://raw.githubusercontent.com/KmerHosting/api-rust/vX.Y.Z/deploy
curl -fsSLo release-deploy.sh "$raw/release-deploy.sh" && chmod 0700 release-deploy.sh
curl -fsSLO "$raw/api.kmerhosting.com.release.env"
cp -a /opt/api.kmerhosting.com-rust/bin/kmerhosting-api /opt/api.kmerhosting.com-rust/bin/kmerhosting-api.before-vX.Y.Z
./release-deploy.sh /root/kh-release/api.kmerhosting.com.release.env vX.Y.Z
```

Then run the checks of `.github/smoke-checks.txt` (or the Smoke workflow). If one fails, put the
`.before-vX.Y.Z` copy back and `systemctl restart api.kmerhosting.com-rust`. The script keeps its own `.previous`
copy and the last three releases in `/var/lib/api.kmerhosting.com/releases`; the `.before-*` copies are only
removed by hand.

**After step 5**, set the three paths of the settings file back to the finished layout
(`/opt/api.kmerhosting.com/bin/kmerhosting-api`, `api.kmerhosting.com.service`, `http://127.0.0.1:8790/health`). Then the
updates can run from the timer:

```sh
cd /opt/api.kmerhosting.com                         # the unpacked release (or a checkout) that holds deploy/
install -d -m 0755 /etc/kmerhosting
install -m 0755 deploy/release-deploy.sh /usr/local/sbin/kh-release-deploy
install -m 0644 deploy/api.kmerhosting.com.release.env /etc/kmerhosting/
install -m 0644 deploy/systemd/api.kmerhosting.com-release-deploy.service deploy/systemd/api.kmerhosting.com-release-deploy.timer /etc/systemd/system/
systemctl daemon-reload && systemctl enable --now api.kmerhosting.com-release-deploy.timer
systemctl start api.kmerhosting.com-release-deploy && journalctl -u api.kmerhosting.com-release-deploy -n 20 --no-pager
```

Check the paths in `/etc/kmerhosting/api.kmerhosting.com.release.env` against the server first. To install a
given release by hand: `kh-release-deploy /etc/kmerhosting/api.kmerhosting.com.release.env v1.2.3`; to retry a
release that failed here: add `KH_FORCE=1` in front. To pause updates:
`systemctl disable --now api.kmerhosting.com-release-deploy.timer`.
