# Production: api.kmerhosting.com

> **New server from zero:** follow `NEW-SERVER.md` in the private `KmerHosting/kmerhosting-supabase`
> (what runs where, ports, DNS, values to copy, final checks). This file describes the server as it
> runs now and how to update it.

The public API gateway runs as one static binary under systemd; nginx keeps TLS and proxies
`api.kmerhosting.com` to it. The Bun gateway it replaced (switch of 2026-12-15) has been removed.
Supabase is not changed by an update (the API migrations are in `api/migrations` of the private
KmerHosting/kmerhosting-supabase; see [Database migration before this version](#database-migration-before-this-version)).
Run everything as root.

## Production layout

| | |
| --- | --- |
| Unit | `api.kmerhosting.com.service` (user `kmerapi`) |
| Port | `127.0.0.1:28790` (nginx `api.kmerhosting.com` → 28790) |
| Binary | `/opt/api.kmerhosting.com/bin/kmerhosting-api` |
| Settings | `/etc/api.kmerhosting.com.env` |
| Releases | `/var/lib/api.kmerhosting.com/releases` (last three) |
| Health | `GET /health` |

## Environment

Read from `/etc/api.kmerhosting.com.env`: `SUPABASE_URL`, `SUPABASE_SERVICE_ROLE_KEY`,
`KMERHOSTING_GATEWAY_SECRET`, `DASHBOARD_URL`, `LXC_API_URL`, `DOMAIN_API_URL`, `EMAIL_API_URL`,
`HOSTING_API_URL`, `KVM_API_URL`, `CORS_ORIGINS`, `NODE_ENV`, `HOST`, `PORT` (the unit sets `HOST` and
`PORT` last, so they win). `KH_API_READ_ONLY` must **not** be set in production (it makes every write
answer 403; only the test copy uses it):

```sh
grep -c '^KH_API_READ_ONLY' /etc/api.kmerhosting.com.env    # 0
```

## Database migration before this version

The per-account operation quotas call the Supabase function `consume_api_operation_quota`
(`p_user_id`, `p_bucket`, `p_limit`, `p_window_seconds`, returns `true` when the operation is
allowed). Apply the migration that creates it, from `api/migrations` of the private
KmerHosting/kmerhosting-supabase, **before** installing the release that brings the quotas. Without
it every capped operation (purchases, renewals, recharges, support tickets, DNS changes, password
resets and the others listed in the README) fails with `500 internal_error`. Check it first in the
Supabase SQL editor (one row expected):

```sql
select pg_get_function_identity_arguments(oid) from pg_proc where proname = 'consume_api_operation_quota';
```

## Update from a GitHub release

Each release that Release Please publishes gets a static build attached by GitHub Actions
(`artifacts.yml`). The server only downloads it: no compiler, no checkout, no token (public
repository). No timer is enabled: each release is installed by hand, one service at a time
(replace `vX.Y.Z` with the tag):

```sh
install -d -m 0700 /root/kh-release && cd /root/kh-release
raw=https://raw.githubusercontent.com/KmerHosting/api/vX.Y.Z/deploy
curl -fsSLo release-deploy.sh "$raw/release-deploy.sh" && chmod 0700 release-deploy.sh
curl -fsSLO "$raw/api.kmerhosting.com.release.env"
./release-deploy.sh /root/kh-release/api.kmerhosting.com.release.env vX.Y.Z
```

The script checks the SHA-256 of the download, copies the binary over the live one (the previous one stays as `.previous`), restarts `api.kmerhosting.com.service` and checks
`http://127.0.0.1:28790/health`; a release whose health check fails is switched back at once. Then run the checks
of `.github/smoke-checks.txt` (or the Smoke workflow). It keeps the last three releases in
`/var/lib/api.kmerhosting.com/releases`.

## Rollback

```sh
cp -a /opt/api.kmerhosting.com/bin/kmerhosting-api.previous /opt/api.kmerhosting.com/bin/kmerhosting-api
systemctl restart api.kmerhosting.com && curl -fsS http://127.0.0.1:28790/health
```

Or install the previous tag with `release-deploy.sh` as above.

## Automatic updates (optional)

```sh
cd /opt/api.kmerhosting.com    # holds deploy/
install -d -m 0755 /etc/kmerhosting
install -m 0755 deploy/release-deploy.sh /usr/local/sbin/kh-release-deploy
install -m 0644 deploy/api.kmerhosting.com.release.env /etc/kmerhosting/
install -m 0644 deploy/systemd/api.kmerhosting.com-release-deploy.service deploy/systemd/api.kmerhosting.com-release-deploy.timer /etc/systemd/system/
systemctl daemon-reload && systemctl enable --now api.kmerhosting.com-release-deploy.timer
systemctl start api.kmerhosting.com-release-deploy && journalctl -u api.kmerhosting.com-release-deploy -n 20 --no-pager
```

Check the paths in `/etc/kmerhosting/api.kmerhosting.com.release.env` against the server first. To retry a release
that failed here, add `KH_FORCE=1` in front of the command. To pause updates:
`systemctl disable --now api.kmerhosting.com-release-deploy.timer`.
