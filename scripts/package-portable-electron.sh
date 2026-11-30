#!/usr/bin/env bash
# Build a relocatable Windows 10/11 x64 NonoClaw desktop package on Linux.
# Core tools are compiled into nonoclaw.exe. No MCP servers, plugins, or Rust
# toolchain are shipped. Node/Python/Git are supplied for project operations.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
REL="$ROOT/release"
CACHE="$REL/runtime-cache"
PKG="$REL/NonoClawPortable-electron"
RT="$PKG/runtime"
SKIP_RUST=0
INCLUDE_SECRETS=0
for arg in "$@"; do
  case "$arg" in
    --skip-rust) SKIP_RUST=1 ;;
    --include-current-secrets) INCLUDE_SECRETS=1 ;;
    *) echo "unknown argument: $arg" >&2; exit 2 ;;
  esac
done
for command in cargo x86_64-w64-mingw32-gcc node npm python3 wine winepath cabextract zip unzip; do
  command -v "$command" >/dev/null || { echo "missing build dependency: $command" >&2; exit 1; }
done
mkdir -p "$CACHE"
log() { echo "=== $* ==="; }
fetch() {
  local destination="$CACHE/$2"
  [ -s "$destination" ] && { echo "  cached: $2"; return; }
  curl -fL --retry 3 --connect-timeout 20 -o "$destination.part" "$1"
  mv "$destination.part" "$destination"
}

# Rust is needed on the build host, not on the recipient's Windows machine.
if [ "$SKIP_RUST" -eq 0 ]; then
  log "[1/5] Cross-build nonoclaw.exe"
  (cd "$ROOT/rust" && CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER=x86_64-w64-mingw32-gcc \
    cargo build --release -p nonoclaw --target x86_64-pc-windows-gnu)
fi
WIN_EXE="$ROOT/rust/target/x86_64-pc-windows-gnu/release/nonoclaw.exe"
[ -f "$WIN_EXE" ] || { echo "missing $WIN_EXE" >&2; exit 1; }

log "[2/5] Build frontend and unpackaged Windows Electron app"
cd "$ROOT/frontend"
rm -f desktop/bin/nonoclaw
install -m 0755 "$WIN_EXE" desktop/bin/nonoclaw.exe
npm run build
npx electron-builder --win --dir --x64
UNPACKED="$ROOT/frontend/desktop/release/win-unpacked"
[ -f "$UNPACKED/NonoClaw.exe" ] || { echo "Electron build missing NonoClaw.exe" >&2; exit 1; }

log "[3/5] Download and assemble the Windows runtimes"
NODE_VERSION=22.14.0
PY_VERSION=3.12.8
RG_VERSION=14.1.1
MINGIT_VERSION=2.47.1
POPPLER_VERSION=24.08.0
fetch "https://nodejs.org/dist/v$NODE_VERSION/node-v${NODE_VERSION}-win-x64.zip" "node-v${NODE_VERSION}-win-x64.zip"
fetch "https://www.python.org/ftp/python/$PY_VERSION/python-$PY_VERSION-embed-amd64.zip" "python-$PY_VERSION-embed-amd64.zip"
fetch "https://bootstrap.pypa.io/get-pip.py" "get-pip.py"
fetch "https://github.com/BurntSushi/ripgrep/releases/download/$RG_VERSION/ripgrep-$RG_VERSION-x86_64-pc-windows-msvc.zip" "ripgrep-$RG_VERSION-win.zip"
fetch "https://github.com/git-for-windows/git/releases/download/v$MINGIT_VERSION.windows.1/MinGit-$MINGIT_VERSION-64-bit.zip" "mingit-$MINGIT_VERSION-64-bit.zip"
fetch "https://github.com/oschwartz10612/poppler-windows/releases/download/v$POPPLER_VERSION-0/Release-$POPPLER_VERSION-0.zip" "poppler-$POPPLER_VERSION-win.zip"
fetch "https://aka.ms/vs/17/release/vc_redist.x64.exe" "vc_redist.x64.exe"
for file in "$CACHE"/*.zip; do unzip -tqq "$file" || exit 1; done

# Only this generated package is removed; cached downloads and Electron output
# remain available for incremental rebuilds.
rm -rf "$PKG"
mkdir -p "$RT/bin"
cp -a "$UNPACKED/." "$PKG/"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
unzip -qq "$CACHE/node-v${NODE_VERSION}-win-x64.zip" -d "$tmp"
mv "$tmp/node-v${NODE_VERSION}-win-x64" "$RT/node"
cat > "$RT/node/npx.cmd" <<'EOF'
@echo off
"%~dp0node.exe" "%~dp0node_modules\npm\bin\npx-cli.js" %*
EOF
unzip -qq "$CACHE/python-$PY_VERSION-embed-amd64.zip" -d "$RT/python"
unzip -qq "$CACHE/ripgrep-$RG_VERSION-win.zip" -d "$tmp"
mv "$tmp/ripgrep-$RG_VERSION-x86_64-pc-windows-msvc/rg.exe" "$RT/bin/rg.exe"
unzip -qq "$CACHE/mingit-$MINGIT_VERSION-64-bit.zip" -d "$RT/git"
# Optional upstream helpers target x86; this delivery is strictly x64.
rm -f "$RT/git/mingw64/bin/git-credential-manager.exe" \
  "$RT/git/usr/libexec/getprocaddr32.exe"
unzip -qq "$CACHE/poppler-$POPPLER_VERSION-win.zip" -d "$tmp"
mv "$tmp/poppler-$POPPLER_VERSION" "$RT/poppler"
# Microsoft VC++ runtime is extracted on Linux, never installed on the target.
VC_CACHE="$CACHE/vc-runtime"
if [ ! -f "$VC_CACHE/vcruntime140.dll" ]; then
  mkdir -p "$VC_CACHE"
  cabextract -q "$CACHE/vc_redist.x64.exe" -d "$tmp/vc"
  # a12 is the x64 Minimum Runtime cabinet; a10/a11 are MSI/ARM64 payloads.
  cabextract -q "$tmp/vc/a12" -d "$tmp/vc-runtime"
  for dll in "$tmp/vc-runtime"/*_amd64; do
    mv "$dll" "$VC_CACHE/$(basename "${dll##*/}" _amd64)"
  done
fi
for dll in "$VC_CACHE"/*.dll; do
  base="${dll##*/}"
  cp "$dll" "$RT/node/${base}"
  cp "$dll" "$RT/python/${base}"
  cp "$dll" "$RT/poppler/Library/bin/${base}"
done

log "[4/5] Preinstall document conversion support"
# Add ensurepip and venv to the embeddable Python's sys.path.
fetch "https://www.nuget.org/api/v2/package/python/$PY_VERSION" "python-$PY_VERSION.nupkg.zip"
unzip -tqq "$CACHE/python-$PY_VERSION.nupkg.zip"
if [ ! -d "$CACHE/python-nuget-tools" ]; then
  mkdir -p "$CACHE/python-nuget-tools"
  unzip -qq "$CACHE/python-$PY_VERSION.nupkg.zip" 'tools/Lib/venv/*' 'tools/Lib/ensurepip/*' -d "$CACHE/python-nuget-tools"
  mv "$CACHE/python-nuget-tools/tools/Lib/venv" "$CACHE/python-nuget-tools/venv"
  mv "$CACHE/python-nuget-tools/tools/Lib/ensurepip" "$CACHE/python-nuget-tools/ensurepip"
  rm -rf "$CACHE/python-nuget-tools/tools"
fi
mkdir -p "$RT/python/Lib/site-packages"
cp -a "$CACHE/python-nuget-tools/venv" "$RT/python/Lib/site-packages/venv"
cp -a "$CACHE/python-nuget-tools/ensurepip" "$RT/python/Lib/site-packages/ensurepip"
printf 'python312.zip\n.\nLib\\site-packages\nimport site\n' > "$RT/python/python312._pth"
# The build uses Wine; the recipient never runs an installer or pip.
wine() { command script -qec "$(printf ' %q' wine "$@")" /dev/null </dev/null; }
export WINEPREFIX="${WINEPREFIX:-$HOME/.wine-nonoclaw}"
if [ ! -d "$RT/python/Lib/site-packages/markitdown" ]; then
  cp "$CACHE/get-pip.py" /tmp/nonoclaw-get-pip.py
  wine "$RT/python/python.exe" "$(winepath -w /tmp/nonoclaw-get-pip.py)" --no-warn-script-location -q
  # Keep the version validated under Wine; no NumPy 2 native-extension issue.
  wine "$RT/python/python.exe" -m pip install \
    numpy==1.26.4 'markitdown[pdf,docx,pptx,xlsx]' --no-warn-script-location -q
fi
# Pip ships launcher stubs for other architectures; none are needed at runtime.
rm -f "$RT/python/Lib/site-packages/pip/_vendor/distlib/"{t32,t64-arm,w32,w64-arm}.exe
cat > "$RT/bin/markitdown.cmd" <<'EOF'
@echo off
"%~dp0..\python\python.exe" -m markitdown %*
EOF

log "[5/5] Create portable settings and verify the ZIP"
mkdir -p "$PKG/.nonoclaw" "$PKG/workspace"
SETTINGS_ARGS=()
[ "$INCLUDE_SECRETS" -eq 1 ] && SETTINGS_ARGS+=(--include-current-secrets)
python3 "$ROOT/scripts/prepare-portable-settings.py" \
  "$HOME/.nonoclaw/settings.json" "$PKG/templates/settings.json" "${SETTINGS_ARGS[@]}"
# Skills are prompt assets and do not start any external MCP server.
mkdir -p "$PKG/.nonoclaw/skills"
# Do not ship build-host smoke-test sessions, caches, or Electron window state.
find "$PKG/.nonoclaw" -mindepth 1 -maxdepth 1 ! -name skills -exec rm -rf {} +
rm -rf "$PKG/.electron-data"
cp -aL "$HOME/.nonoclaw/skills/." "$PKG/.nonoclaw/skills/"
find "$PKG/.nonoclaw/skills" -depth -type d \( -name .git -o -name __pycache__ -o -name node_modules \) -exec rm -rf {} +

cat > "$PKG/启动说明.txt" <<'EOF'
NonoClaw Windows 10/11 x64 绿色版

1. 完整解压 ZIP，然后双击 NonoClaw.exe。不要只复制这个 EXE。
2. 配置、技能、会话和记忆保存在本目录 .nonoclaw，默认项目在 workspace。
3. 整个目录可以移动；配置中使用 ${NONOCLAW_HOME} 定位包内工具。
4. 目录必须可写。不会静默把数据写进 Windows 用户目录。
5. 包内包含 Node、Python、Git、ripgrep、Poppler、MarkItDown。
   不包含外部 MCP、插件、Docker 或 Rust 编译工具链。正常运行无需 Rust。
6. 模型和 OCR 调用仍需要网络、账号额度及服务可用性。
7. 经构建者明确授权，此包可以包含真实 API 密钥；获得本包的人也能读取
   和使用这些密钥。只分发给有权使用这些凭证的人。
8. 可双击“命令行.bat”打开命令行模式；GUI 启动失败时先查看本目录
   .electron-data\log.txt。
EOF
cat > "$PKG/命令行.bat" <<'EOF'
@echo off
setlocal
cd /d "%~dp0workspace"
set "NONOCLAW_HOME=%~dp0.nonoclaw"
set "PATH=%~dp0runtime\node;%~dp0runtime\python;%~dp0runtime\bin;%~dp0runtime\git\cmd;%~dp0runtime\git\usr\bin;%~dp0runtime\poppler\Library\bin;%PATH%"
if not exist "%NONOCLAW_HOME%\settings.json" copy /y "%~dp0templates\settings.json" "%NONOCLAW_HOME%\settings.json" >nul
"%~dp0resources\nonoclaw\bin\nonoclaw.exe" %*
EOF
# Normalize line endings so no stray carriage return enters a file name.
sed -i 's/\r$//; s/$/\r/' "$PKG/启动说明.txt" "$PKG/命令行.bat"

[ "$(sha256sum "$WIN_EXE" | cut -d' ' -f1)" = \
  "$(sha256sum "$PKG/resources/nonoclaw/bin/nonoclaw.exe" | cut -d' ' -f1)" ] \
  || { echo "backend binary differs from the current Windows build" >&2; exit 1; }
# Prove the actual Windows document converter starts under the build host.
printf '<html><body><h1>portable-smoke-test</h1></body></html>' > "$tmp/smoke.html"
SMOKE_HTML="$(cygpath -w "$tmp/smoke.html" 2>/dev/null || printf '%s' "$tmp/smoke.html")"
timeout 180 wine "$RT/python/python.exe" -m markitdown "$SMOKE_HTML" \
  | command grep -q portable-smoke-test

VERSION=$(node -p "require('./package.json').version")
export ZIP="$REL/nonoclaw-v${VERSION}-windows10-x64-portable.zip"
rm -f "$ZIP"
(cd "$REL" && python3 - <<'PY'
from pathlib import Path
import os
import zipfile

root = Path("NonoClawPortable-electron")
with zipfile.ZipFile(os.environ["ZIP"], "w", zipfile.ZIP_DEFLATED, allowZip64=True) as archive:
    for path in sorted(root.rglob("*")):
        if path.is_file():
            archive.write(path, path.as_posix())
PY
)
python3 "$ROOT/scripts/verify-portable-electron.py" "$ZIP"
echo "✓ $ZIP"
du -sh "$PKG" "$ZIP"
