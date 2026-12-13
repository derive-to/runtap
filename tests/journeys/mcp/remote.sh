#!/bin/sh
set -eu
tmp=$(mktemp -d)
peer=
trap '[ -z "$peer" ] || kill "$peer" 2>/dev/null || true; rm -rf "$tmp"' EXIT
printf '%s\n' 'subjectAltName=DNS:remote.runtap.test' 'basicConstraints=CA:FALSE' 'extendedKeyUsage=serverAuth' > "$tmp/leaf.ext"
{
  openssl req -x509 -newkey rsa:2048 -nodes -days 1 -subj /CN=Remote-MCP-Fixture -keyout "$tmp/ca-key.pem" -out "$tmp/ca.pem"
  openssl req -new -newkey rsa:2048 -nodes -subj /CN=remote.runtap.test -keyout "$tmp/key.pem" -out "$tmp/leaf.csr"
  openssl x509 -req -in "$tmp/leaf.csr" -CA "$tmp/ca.pem" -CAkey "$tmp/ca-key.pem" -CAcreateserial -days 1 -extfile "$tmp/leaf.ext" -out "$tmp/cert.pem"
} 2>"$tmp/openssl.log" || { cat "$tmp/openssl.log" >&2; exit 1; }
RUNTAP_FIXTURE_KEY="$tmp/key.pem" RUNTAP_FIXTURE_CERT="$tmp/cert.pem" node tests/journeys/mcp/remote-fixture.mjs >"$tmp/port" &
peer=$!
for i in 1 2 3 4 5 6 7 8 9 10; do
  [ ! -s "$tmp/port" ] || break
  sleep .2
done
RUNTAP_FIXTURE_PORT=$(cat "$tmp/port") RUNTAP_FIXTURE_CA="$tmp/ca.pem" cargo test --locked --lib remote::tests::official_tls_fixture -- --ignored --nocapture
