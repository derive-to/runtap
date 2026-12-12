#!/bin/sh
set -eu
if [ "$#" != 1 ]; then echo "Usage: $0 DISTRIBUTION.tar.gz" >&2; exit 2; fi
exec /usr/bin/env -i PATH=/usr/bin:/bin:/usr/sbin:/sbin /bin/sh -eu -s "$1" <<'PROOF'
home=$(mktemp -d /tmp/runtap-mac.XXXXXXXX)
HOME="$home/Test User"
export HOME
mkdir "$HOME"
cli="$HOME/.local/bin/runtap"
cleanup() {
    if [ -x "$cli" ]; then
        "$cli" stop >/dev/null
        "$cli" --profile second stop >/dev/null
    fi
    rm -rf "$home"
}
trap cleanup EXIT
tar -xzf "$1" -C "$home"
cd "$home/Runtap"
for file in README.md SELF-HOST.md ARCHITECTURE.md sdk/README.md docs/local-package.md; do
    test -s "$file"
done
./install --help
if ./install --invalid 2>/dev/null; then exit 1; fi
./install --uninstall
test ! -e "$HOME/.local"
./install >/dev/null
original=$(readlink "$cli")
"$cli" app install ledger notes >/dev/null
"$cli" app call notes record --input '{"message":"saved"}' >/dev/null
"$cli" stop
./install >/dev/null
test "$original" = "$(readlink "$cli")"
echo 'PASS clean install, offline Ledger and stopped reinstall without a duplicate release'
"$cli" --profile second start >/dev/null
"$cli" stop
if ./install --uninstall 2>error; then exit 1; fi
grep 'Stop every profile' error
test "$original" = "$(readlink "$cli")"
"$cli" --profile second stop
find "$HOME/.runtap-keys" -type f -exec shasum -a 256 {} + >keys
test -s keys
./install --uninstall
test ! -L "$cli"
test -s "$HOME/.runtap/vault-id"
test -s second/vault-id
ln -s "$HOME/.local/share/runtap/custom/runtap" "$cli"
if ./install --uninstall 2>error; then exit 1; fi
test -L "$cli"
unlink "$cli"
./install >/dev/null
test "$original" = "$(readlink "$cli")"
shasum -a 256 -c keys >/dev/null
"$cli" --profile second start >/dev/null
"$cli" --profile second stop
"$cli" app call notes list | grep saved
echo 'PASS active profile and foreign launcher protected, data survives removal and reinstall'
PROOF
