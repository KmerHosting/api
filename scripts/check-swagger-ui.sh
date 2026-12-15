#!/usr/bin/env bash
# The Swagger UI files in assets/swagger-ui are swagger-ui-dist 5.17.14 from npm, the exact version the
# TypeScript service served. This script downloads that tarball, checks it against the integrity hash
# recorded in the TypeScript bun.lock, and checks that the vendored files are byte-identical.
# Usage: scripts/check-swagger-ui.sh [--update]
set -Eeuo pipefail

version=5.17.14
integrity="sha512-CVbSfaLpstV65OnSjbXfVd6Sta3q3F7Cj/yYuvHMp1P90LztOLs6PfUnKEVAeiIVQt9u2SaPwv0LiH/OyMjHRw=="
files=(swagger-ui.css swagger-ui-bundle.js LICENSE NOTICE)

root="$(cd "$(dirname "$0")/.." && pwd)"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

curl -fsSL -o "$work/package.tgz" "https://registry.npmjs.org/swagger-ui-dist/-/swagger-ui-dist-$version.tgz"
actual="sha512-$(openssl dgst -sha512 -binary "$work/package.tgz" | base64 -w0)"
if [[ "$actual" != "$integrity" ]]; then
  echo "swagger-ui-dist $version tarball does not match the recorded integrity hash" >&2
  exit 1
fi
tar -xzf "$work/package.tgz" -C "$work"

status=0
for file in "${files[@]}"; do
  if [[ "${1:-}" == --update ]]; then
    install -m 0644 "$work/package/$file" "$root/assets/swagger-ui/$file"
  elif ! cmp -s "$work/package/$file" "$root/assets/swagger-ui/$file"; then
    echo "assets/swagger-ui/$file differs from swagger-ui-dist $version" >&2
    status=1
  fi
done
((status == 0)) && echo "assets/swagger-ui matches swagger-ui-dist $version"
exit "$status"
