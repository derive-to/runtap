#!/bin/sh
set -eu

root=$(CDPATH='' cd -- "$(dirname -- "$0")/../../.." && pwd)
arch=${1:-$(docker version --format '{{.Server.Arch}}')}
scratch=$(mktemp -d)
trap 'rm -rf "$scratch"' EXIT

docker info --format 'Docker {{.ServerVersion}} · {{.OSType}}/{{.Architecture}} · kernel {{.KernelVersion}}'
docker build --platform "linux/$arch" --iidfile "$scratch/iid" \
    --target runner-proof --file "$root/deploy/self-host/Dockerfile" "$root"

image=$(cat "$scratch/iid")
run_fixture() {
    policy=$1
    executable=$2
    shift 2
    if [ "$policy" = release ]; then
        set -- --security-opt "seccomp=$root/deploy/self-host/runner/seccomp.json" \
            --entrypoint "$executable" "$image" "$@"
        if [ -n "${RUNTAP_TEST_APPARMOR:-}" ]; then
            set -- --security-opt "apparmor=$RUNTAP_TEST_APPARMOR" "$@"
        fi
    else
        set -- --entrypoint "$executable" "$image" "$@"
    fi
    docker run --rm --init --platform "linux/$arch" --network=bridge --cap-drop=ALL \
        --security-opt=no-new-privileges \
        --read-only --tmpfs /tmp:rw,nosuid,nodev,noexec,size=64m \
        --pids-limit 96 --memory 256m \
        --env RUNTAP_TEST_ASSETS=/opt/runtap/runner --env RUNTAP_TEST_WITNESS=/witness \
        "$@"
}
test_startup=runner::process::linux::startup_proof::startup_declines_a_missing_namespace_permission
run_fixture default /runner-guards --include-ignored --nocapture --exact "$test_startup" \
    > "$scratch/blocked" 2>&1 || { cat "$scratch/blocked"; exit 1; }
cat "$scratch/blocked"
grep -Fq "test $test_startup ..." "$scratch/blocked"
grep -Fq 'test result: ok. 1 passed' "$scratch/blocked"
grep -Eq 'No permissions to create new namespace|Creating new namespace failed: Operation not permitted' \
    "$scratch/blocked"

run_fixture release /runner-test --include-ignored --nocapture --test-threads=1
run_fixture release /runner-guards --include-ignored --test-threads=1 runner::process::linux::tests \
    > "$scratch/guards" 2>&1 || { cat "$scratch/guards"; exit 1; }
cat "$scratch/guards"
grep -Fq 'test runner::process::linux::tests::cancellation_reaps_the_isolated_child ... ok' "$scratch/guards"
grep -Fq 'test runner::process::linux::tests::native_witness_has_only_its_declared_mounts_and_ipc ... ok' \
    "$scratch/guards"
grep -Fq 'test runner::process::linux::tests::startup_stops_a_stalled_probe ... ok' "$scratch/guards"
