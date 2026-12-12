#!/bin/sh
set -eu

root=$(CDPATH= cd -- "$(dirname -- "$0")/../../.." && pwd)
arch=${1:-$(docker version --format '{{.Server.Arch}}')}
case "$arch" in
    arm64)
        esbuild_arch=arm64
        workerd_arch=arm64
        esbuild_sha=90bd269553d258e80b19e3ccab4f98f0831f87442a2f056510ce24fd1b425fc2
        workerd_sha=37007f28648931403563dbb75c6c784c3be0755d3a8793877c0d7ef33d116b7c
        ;;
    amd64)
        esbuild_arch=x64
        workerd_arch=64
        esbuild_sha=e1698a3d5c6c0798fee4fd3b5cc816651f460c63d390a7a26ea4beb0b1884100
        workerd_sha=2c950df972c039779162ed3803db9fe3f407b70709db2c9ef5a523b36cac4583
        ;;
    *)
        printf 'Use an ARM64 or AMD64 Docker engine, or pass arm64 or amd64.\n' >&2
        exit 1
        ;;
esac
image=runtap-linux-runner-proof:$arch
scratch=$(mktemp -d)
trap 'rm -rf "$scratch"' EXIT
mkdir "$scratch/assets"

download() {
    curl -fsSL "$1" -o "$scratch/archive.tgz"
    tar -xOf "$scratch/archive.tgz" "package/bin/$2" > "$scratch/assets/$2"
    chmod 0755 "$scratch/assets/$2"
}

download "https://registry.npmjs.org/@esbuild/linux-$esbuild_arch/-/linux-$esbuild_arch-0.28.2.tgz" esbuild
download "https://registry.npmjs.org/@cloudflare/workerd-linux-$workerd_arch/-/workerd-linux-$workerd_arch-1.20261117.1.tgz" workerd
(
    cd "$scratch/assets"
    check_sha256() {
        if command -v sha256sum >/dev/null 2>&1; then
            sha256sum -c -
        else
            shasum -a 256 -c -
        fi
    }
    check_sha256 <<HASHES
$esbuild_sha  esbuild
$workerd_sha  workerd
HASHES
)

docker info --format 'Docker {{.ServerVersion}} · {{.OSType}}/{{.Architecture}} · kernel {{.KernelVersion}}'
docker build --platform "linux/$arch" --tag "$image" \
    --file "$root/deploy/self-host/runner/Dockerfile" "$root"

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
        --mount "type=bind,src=$scratch/assets,dst=/assets,readonly" \
        --env RUNTAP_TEST_ASSETS=/assets --env RUNTAP_TEST_WITNESS=/witness \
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
