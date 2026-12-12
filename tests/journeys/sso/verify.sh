#!/bin/sh
set -eu
cd "$(dirname "$0")/../../.."
fixture=$(mktemp -d)
provider_pid=
trap '[ -z "$provider_pid" ] || kill "$provider_pid" 2>/dev/null || true; rm -rf "$fixture"' EXIT HUP INT TERM
chromium=${RUNTAP_TEST_CHROMIUM:-}
if [ -z "$chromium" ]; then
  if [ -x '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome' ]; then
    chromium='/Applications/Google Chrome.app/Contents/MacOS/Google Chrome'
  else
    chromium=$(command -v chromium)
  fi
fi
printf '%s\n' 'subjectAltName=DNS:remote.runtap.test,DNS:runtap.test' 'basicConstraints=CA:FALSE' 'extendedKeyUsage=serverAuth' 'keyUsage=digitalSignature,keyEncipherment' > "$fixture/leaf.ext"
{
  openssl req -x509 -newkey rsa:2048 -nodes -days 1 -subj /CN=Runtap-SSO-Fixture \
    -keyout "$fixture/ca-key.pem" -out "$fixture/ca.pem"
  openssl req -new -newkey rsa:2048 -nodes -subj /CN=remote.runtap.test \
    -keyout "$fixture/key.pem" -out "$fixture/leaf.csr"
  openssl x509 -req -in "$fixture/leaf.csr" -CA "$fixture/ca.pem" -CAkey "$fixture/ca-key.pem" \
    -CAcreateserial -days 1 -extfile "$fixture/leaf.ext" -out "$fixture/cert.pem"
} 2>"$fixture/openssl.log" || { cat "$fixture/openssl.log" >&2; exit 1; }
spki=$(openssl x509 -in "$fixture/cert.pem" -pubkey -noout | openssl pkey -pubin -outform DER | openssl dgst -sha256 -binary | openssl base64 -A)
python3 tests/journeys/sso/provider.py "$fixture/cert.pem" "$fixture/key.pem" "$fixture/backend" >"$fixture/port" &
provider_pid=$!
for check in 1 2 3 4 5 6 7 8 9 10; do
  [ ! -s "$fixture/port" ] || break
  sleep 0.1
done
[ -s "$fixture/port" ]
RUNTAP_SSO_FIXTURE_PORT=$(cat "$fixture/port") \
RUNTAP_SSO_FIXTURE_CA="$fixture/ca.pem" \
RUNTAP_SSO_FIXTURE_BACKEND="$fixture/backend" \
RUNTAP_SSO_FIXTURE_CERT_SPKI="$spki" \
RUNTAP_TEST_CHROMIUM="$chromium" \
  cargo test --locked --lib access::sso::tests::oidc_provider_and_chromium -- --ignored --nocapture
