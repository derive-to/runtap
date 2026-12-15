#!/bin/sh
set -eu
cd "$(dirname "$0")/../../.."
fixture=$(mktemp -d)
provider_pid=
trap '[ -z "$provider_pid" ] || kill "$provider_pid" 2>/dev/null || true; rm -rf "$fixture"' EXIT HUP INT TERM
printf '%s\n' 'subjectAltName=DNS:remote.runtap.test,DNS:related.runtap.test,DNS:slack.com' 'basicConstraints=CA:FALSE' 'extendedKeyUsage=serverAuth' 'keyUsage=digitalSignature,keyEncipherment' > "$fixture/leaf.ext"
{
  openssl req -x509 -newkey rsa:2048 -nodes -days 1 -subj /CN=Runtap-Provider-Fixture \
    -addext keyUsage=critical,keyCertSign,cRLSign -keyout "$fixture/ca-key.pem" -out "$fixture/ca.pem"
  openssl req -new -newkey rsa:2048 -nodes -subj /CN=remote.runtap.test \
    -keyout "$fixture/key.pem" -out "$fixture/leaf.csr"
  openssl x509 -req -in "$fixture/leaf.csr" -CA "$fixture/ca.pem" -CAkey "$fixture/ca-key.pem" \
    -CAcreateserial -days 1 -extfile "$fixture/leaf.ext" -out "$fixture/cert.pem"
} 2>"$fixture/openssl.log" || { cat "$fixture/openssl.log" >&2; exit 1; }
python3 tests/journeys/provider-oauth/provider.py "$fixture/cert.pem" "$fixture/key.pem" >"$fixture/port" &
provider_pid=$!
for check in 1 2 3 4 5 6 7 8 9 10; do
  [ ! -s "$fixture/port" ] || break
  sleep 0.1
done
[ -s "$fixture/port" ]
RUNTAP_PROVIDER_FIXTURE_PORT=$(cat "$fixture/port")
RUNTAP_PROVIDER_FIXTURE_CA="$fixture/ca.pem"
export RUNTAP_PROVIDER_FIXTURE_PORT RUNTAP_PROVIDER_FIXTURE_CA
cargo test --locked --lib access::provider_oauth::tests::renewal:: -- --ignored --nocapture --test-threads=1
cargo test --locked --lib access::provider_oauth::tests::changing_a_shared_api_preserves_each_editors_independent_links -- --ignored --nocapture
cargo test --locked --lib access::provider_oauth::tests::scoped_identity_https_fixture -- --ignored --nocapture
cargo test --locked --lib access::provider_oauth::tests::custom_https_fixture -- --ignored --nocapture
cargo test --locked --lib access::provider_oauth::tests::reviewed_registration_https_fixture -- --ignored --nocapture
if [ -n "${RUNTAP_PROVIDER_BROWSER_NODE:-}" ]; then
  cargo test --locked --lib access::provider_oauth::tests::team_consent_https_fixture -- --ignored --nocapture
fi
if [ -n "${RUNTAP_TEST_ASSETS:-}" ]; then
  if [ -n "${RUNTAP_PROVIDER_BROWSER_NODE:-}" ]; then
    cargo test --locked --lib access::provider_oauth::tests::slack:: -- --ignored --nocapture
  else
    cargo test --locked --lib access::provider_oauth::tests::slack:: -- --ignored --nocapture --skip hosted_slack_consent
  fi
  cargo test --locked --lib access::provider_oauth::tests::recovery::shared_setup_recovery -- --ignored --nocapture
  cargo test --locked --lib apps::runtime::tests::weekly_read_recovers_at_the_next_occurrence -- --ignored --nocapture
  cargo test --locked --lib apps::runtime::tests::access_lost_during_provider_write_cannot_be_reported_as_a_denied_job -- --ignored --nocapture
  cargo test --locked --lib apps::runtime::tests::caught_provider_disconnect_does_not_confirm_a_workflow_write -- --ignored --nocapture
  cargo test --locked --lib access::provider_oauth::tests::account_slots_and_health_https_fixture -- --ignored --nocapture
  cargo test --locked --lib mcp::events::tests::signed_event_delivery_survives_retry_and_drops_rolled_back_events -- --ignored --nocapture
  cargo test --locked --lib mcp::events::tests::shared_sql_handoff_rechecks_source_access_after_restart -- --ignored --nocapture
  cargo test --locked --lib mcp::events::tests::events_over_hosted_mcp -- --ignored --nocapture
  cargo test --locked --lib jobs::managed_hooks::tests::managed_provider_webhook_registers_retries_and_handles_signed_delivery -- --ignored --nocapture
fi
