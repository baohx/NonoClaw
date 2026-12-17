#!/usr/bin/env bash
# Run the installer with local fixtures. No downloads or changes to HOME.
set -euo pipefail
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
export HOME="$tmp/home" TMPDIR="$tmp" PATH="$tmp/bin:$PATH"
export NONOCLAW_BIN_DIR="$tmp/bin dir" NONOCLAW_DATA_DIR="$tmp/data dir"
mkdir -p "$tmp"/{home,bin,rust,frontend}
cp "$(dirname "$0")/../rust/install.sh" "$tmp/rust/"
cd "$tmp"
touch rust/Cargo.lock frontend/package{,-lock}.json
cat >bin/npm <<'EOF'
#!/usr/bin/env bash
set -eu
if [[ $1 == ci ]]; then
    echo 'npm warn deprecated fixture@1: old dependency' >&2
    echo '1 vulnerability (1 moderate)'
else
    echo 'dist/assets/fixture.js'
    if [[ -n ${FAIL_BUILD:-} ]]; then
        echo 'fixture build failed' >&2
        exit 42
    fi
    mkdir -p dist
    touch dist/index.html
fi
EOF
cat >bin/cargo <<'EOF'
#!/usr/bin/env bash
set -eu
[[ "$*" == "build --profile release-fast --locked --package nonoclaw" ]]
mkdir -p target/release-fast
printf '#!/bin/sh\necho nonoclaw-test\n' >target/release-fast/nonoclaw
chmod +x target/release-fast/nonoclaw
EOF
chmod +x bin/*
bash rust/install.sh --no-electron >summary
grep -q '1 vulnerability' summary
grep -q 'nonoclaw-test' summary
if grep -q 'fixture.js' summary; then exit 1; fi
grep -q 'fixture.js' "$tmp"/nonoclaw-install.*
test -f "$NONOCLAW_DATA_DIR/frontend/dist/index.html"
bash rust/install.sh --no-electron --verbose >verbose
grep -q 'fixture.js' verbose
for args in '' '--verbose'; do
    status=0
    FAIL_BUILD=1 bash rust/install.sh --no-electron $args >failed 2>&1 || status=$?
    test "$status" = 42
    grep -q 'fixture build failed' failed
done
echo 'Installer output and error handling passed'

# Exercise the packaging branch without real elevation, including on root CI.
mkdir -p frontend/{desktop,node_modules/.bin}
touch frontend/desktop/launcher.sh
printf 'test sandbox' > "$tmp/helper"
digest=$(sha256sum <"$tmp/helper" | cut -d' ' -f1)
sed -i -E "s/local digest=[a-f0-9]{64}/local digest=$digest/;s/EUID != 0/1/" rust/install.sh
cat >frontend/node_modules/.bin/electron-builder <<'BUILDER'
#!/usr/bin/env bash
set -eu
dir=desktop/release/linux-unpacked
rm -rf "$dir"
if [[ -n ${FAIL_PACK:-} ]]; then exit 23; fi
mkdir -p "$dir/resources/nonoclaw/bin"
cp desktop/bin/nonoclaw "$dir/resources/nonoclaw/bin/"
cp desktop/bin/nonoclaw "$dir/nonoclaw-frontend"
cp "$TMPDIR/helper" "$dir/chrome-sandbox"
BUILDER
cat >bin/sudo <<'SUDO'
#!/usr/bin/env bash
set -eu
echo invoked >>"$TMPDIR/sudo.log"
[[ -z ${DENY:-} ]] || exit 1
[[ $1 == -n ]] && shift
[[ $1 == /usr/bin/python3 && $2 == -IS && $3 == -c ]]
# Exercise the installer code, replacing only the operation requiring root.
"$1" "$2" "$3" "${4/os.fchown(out.fileno(), 0, 0)/pass}" "$5" "$6"
SUDO
cat >bin/stat <<'STAT'
#!/usr/bin/env bash
if [[ $2 == '%u:%g:%a' && -u ${!#} ]]; then
    echo 0:0:4755
else
    exec /usr/bin/stat "$@"
fi
STAT
chmod +x frontend/node_modules/.bin/electron-builder bin/{stat,sudo}
helper=frontend/desktop/release/linux-unpacked/chrome-sandbox
bash rust/install.sh </dev/null >first
test -u "$helper"
test "$(wc -l <sudo.log)" = 1
bash rust/install.sh </dev/null >again
test -u "$helper"
test "$(wc -l <sudo.log)" = 1
status=0
FAIL_PACK=1 bash rust/install.sh </dev/null >failed-pack 2>&1 || status=$?
test "$status" = 23
test -u "$helper"
rm "$helper"
DENY=1 bash rust/install.sh </dev/null >denied 2>&1
grep -q '未能配置沙箱' denied
test ! -u "$helper"
test "$(wc -l <sudo.log)" = 2
printf modified >"$tmp/helper"
if bash rust/install.sh </dev/null >invalid 2>&1; then exit 1; fi
grep -q '校验失败' invalid
test "$(wc -l <sudo.log)" = 2
echo 'Sandbox setup, reuse, recovery, denial and checksum checks passed'
