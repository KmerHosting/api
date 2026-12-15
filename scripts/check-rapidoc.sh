#!/usr/bin/env bash
# The API documentation page (/docs) uses RapiDoc, vendored in assets/rapidoc from the npm package
# rapidoc 9.3.8 (MIT, built on Lit web components, no React). This script downloads that tarball,
# checks it against its npm integrity hash, and checks that the vendored files are byte-identical.
# Usage: scripts/check-rapidoc.sh [--update]
set -Eeuo pipefail

version=9.3.8
integrity="sha512-eCYEbr1Xr8OJZvVCw8SXl9zBCRoLJbhNGuG5IZTHq/RWAOq/O4MafUCuFEyZHsrhLrlUcGZMa64pyhpib8fQKQ=="
files=(dist/rapidoc-min.js dist/rapidoc-min.js.LICENSE.txt LICENSE.txt)

root="$(cd "$(dirname "$0")/.." && pwd)"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

curl -fsSL -o "$work/package.tgz" "https://registry.npmjs.org/rapidoc/-/rapidoc-$version.tgz"
actual="sha512-$(openssl dgst -sha512 -binary "$work/package.tgz" | base64 -w0)"
if [[ "$actual" != "$integrity" ]]; then
  echo "rapidoc $version tarball does not match the recorded integrity hash" >&2
  exit 1
fi
tar -xzf "$work/package.tgz" -C "$work"

status=0
for file in "${files[@]}"; do
  name="$(basename "$file")"
  if [[ "${1:-}" == --update ]]; then
    install -m 0644 "$work/package/$file" "$root/assets/rapidoc/$name"
  elif ! cmp -s "$work/package/$file" "$root/assets/rapidoc/$name"; then
    echo "assets/rapidoc/$name differs from rapidoc $version" >&2
    status=1
  fi
done
((status == 0)) && echo "assets/rapidoc matches rapidoc $version"
exit "$status"
