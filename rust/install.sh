#!/usr/bin/env bash
# NonoClaw 安装脚本 — 编译并部署到 ~/.local/bin
#
# 用法:
#   bash install.sh                默认: dev 模式 (fast, ~3-5 min)
#   bash install.sh --release      正式版 (full LTO, ~20 min+)
#   bash install.sh --mold         dev + 安装 mold 快速链接器 (~1-2 min)
#   bash install.sh --release --mold  正式版 + mold 链接器 (~8-10 min)
#   bash install.sh --no-electron   跳过 Electron 桌面壳打包 (仅 CLI+Web UI)

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
PROJECT_DIR="$(dirname "$SCRIPT_DIR")"
RUST_DIR="$SCRIPT_DIR"
FRONTEND_DIR="$PROJECT_DIR/frontend"
BIN_DIR="${NONOCLAW_BIN_DIR:-$HOME/.local/bin}"
BIN_DST="$BIN_DIR/nonoclaw"
DATA_DIR="${NONOCLAW_DATA_DIR:-${XDG_DATA_HOME:-$HOME/.local/share}/nonoclaw}"
FRONTEND_DST="$DATA_DIR/frontend/dist"

# ── 参数解析 ─────────────────────────────────────────────────────────
BUILD_MODE="dev"        # dev | release
INSTALL_MOLD=false
BUILD_ELECTRON=true
BUILD_WIN=false
VERBOSE=false

for arg in "$@"; do
    case "$arg" in
        --verbose)      VERBOSE=true ;;
        --release)      BUILD_MODE="release" ;;
        --mold)         INSTALL_MOLD=true ;;
        --electron)     BUILD_ELECTRON=true ;;
        --no-electron)  BUILD_ELECTRON=false ;;
        --win)          BUILD_WIN=true ;;
        -h|--help)
            cat <<'HELP'
用法:
  bash install.sh                    默认: dev 模式 (fast, ~3-5 min)
  bash install.sh --release          正式版 (full LTO, ~20 min+)
  bash install.sh --mold             dev + 安装 mold 链接器 (~1-2 min)
  bash install.sh --release --mold   正式版 + mold 链接器 (~8-10 min)
  bash install.sh --no-electron      跳过 Electron 桌面壳打包
  bash install.sh --verbose          实时显示完整构建日志
  bash install.sh --win              追加 Windows 桌面安装包 (mingw 交叉编译 + NSIS)
                                    依赖: x86_64-w64-mingw32-gcc, wine, wine32
HELP
            exit 0
            ;;
        *)
            echo "未知参数: $arg (使用 --help 查看可用选项)" >&2
            exit 1
            ;;
    esac
done
if $BUILD_WIN && ! $BUILD_ELECTRON; then
    echo "错误：--win 与 --no-electron 不能同时使用。" >&2
    exit 1
fi

# ── 确定 profile ─────────────────────────────────────────────────────
if [[ "$BUILD_MODE" == "release" ]]; then
    CARGO_PROFILE=(--release)
    BIN_SRC="$RUST_DIR/target/release/nonoclaw"
    MODE_LABEL="正式版 (LTO+单文件优化)"
else
    CARGO_PROFILE=(--profile release-fast)
    BIN_SRC="$RUST_DIR/target/release-fast/nonoclaw"
    MODE_LABEL="开发版 (无LTO, 快速编译)"
fi
BIN_TMP=""
FRONTEND_TMP=""

SANDBOX_TMP=""
cleanup() {
  if [[ -n $SANDBOX_TMP ]]; then
    if [[ -f $SANDBOX_TMP/previous ]] && ! sandbox_ready "$ELECTRON_OUT/chrome-sandbox" &&
       { [[ ! -e $ELECTRON_OUT/chrome-sandbox ]] || cmp -s "$SANDBOX_TMP/previous" "$ELECTRON_OUT/chrome-sandbox"; }; then
      mkdir -p "$ELECTRON_OUT"
      mv -fT "$SANDBOX_TMP/previous" "$ELECTRON_OUT/chrome-sandbox"
    fi
    rm -rf "$SANDBOX_TMP"
  fi
  if [ -n "$BIN_TMP" ] && [ -e "$BIN_TMP" ]; then
    rm -f "$BIN_TMP"
  fi
  if [ -n "$FRONTEND_TMP" ] && [ -d "$FRONTEND_TMP" ]; then
    rm -rf "$FRONTEND_TMP"
  fi
}
trap cleanup EXIT

require_command() {
  if ! command -v "$1" >/dev/null 2>&1; then
    echo "错误: 缺少依赖 '$1'。请先安装后重试。" >&2
    exit 1
  fi
}

for command_name in cargo node npm mktemp install cmp; do
  require_command "$command_name"
done
if ! node -e 'const [major, minor] = process.versions.node.split(".").map(Number); process.exit(major > 22 || (major === 22 && minor >= 12) ? 0 : 1)'; then
  echo "错误: 前端构建需要 Node.js 22.12.0 或更高版本，当前为 $(node --version)。" >&2
  exit 1
fi

# ── Mold 链接器 (可选但强烈推荐) ─────────────────────────────────────
setup_mold() {
    if command -v mold &>/dev/null; then
        echo "  $(mold --version | head -1)"
        return 0
    fi
    if $INSTALL_MOLD; then
        echo "  安装 mold 快速链接器 ..."
        if command -v curl &>/dev/null; then
            MOLD_VER="2.36.0"
            ARCH=$(uname -m)
            TAR="mold-${MOLD_VER}-${ARCH}-linux.tar.gz"
            # 用户级安装，避免 sudo 密码/权限问题；~/.local/bin 已在脚本末尾加入 PATH
            LOCAL_BIN="${HOME}/.local/bin"
            mkdir -p "$LOCAL_BIN"
            # 直连 GitHub 常在国内网络超时/空响应，失败后回退镜像
            URLS=(
                "https://github.com/rui314/mold/releases/download/v${MOLD_VER}/${TAR}"
                "https://gh-proxy.com/https://github.com/rui314/mold/releases/download/v${MOLD_VER}/${TAR}"
            )
            DL_OK=false
            for URL in "${URLS[@]}"; do
                echo "  从 ${URL%%/https*} 下载 mold v${MOLD_VER} ..."
                rm -f "/tmp/${TAR}"
                if curl -fsSL --connect-timeout 10 --max-time 300 --retry 2 "$URL" -o "/tmp/${TAR}"; then
                    DL_OK=true
                    break
                fi
                echo "  ✗ 下载失败: ${URL}" >&2
            done
            if [ "$DL_OK" = false ]; then
                echo "  ✗ mold 下载失败，跳过（可手动下载后放入 ~/.local/bin/mold）" >&2
                return 1
            fi
            tar xzf "/tmp/${TAR}" -C /tmp
            install -m 0755 "/tmp/mold-${MOLD_VER}-${ARCH}-linux/bin/mold" "$LOCAL_BIN/mold" || {
                echo "  ✗ 写入 $LOCAL_BIN 失败，跳过 mold" >&2
                rm -rf "/tmp/${TAR}" "/tmp/mold-${MOLD_VER}-${ARCH}-linux"
                return 1
            }
            rm -rf "/tmp/${TAR}" "/tmp/mold-${MOLD_VER}-${ARCH}-linux"
            echo "  $(mold --version | head -1) 安装完成"
        else
            echo "  ✗ 需要 curl，跳过 mold" >&2
            return 1
        fi
    else
        echo "  未安装 mold，使用默认链接器。可用 --mold 安装。"
    fi
    return 0
}

# 写入 .cargo/config.toml 让 Rust 使用 mold
configure_mold_for_cargo() {
    local cfg="$RUST_DIR/.cargo/config.toml"
    if ! command -v mold &>/dev/null; then
        # mold 不可用时，清理可能残留的旧 mold 配置，避免 -fuse-ld=mold 破坏构建
        if [ -f "$cfg" ] && grep -q 'fuse-ld=mold' "$cfg" 2>/dev/null; then
            rm -f "$cfg"
            rmdir "$(dirname "$cfg")" 2>/dev/null || true
            echo "  [清理] 移除失效的 mold 配置 (mold 未安装)"
        fi
        return
    fi
    # gcc < 12.1 / 不支持 -fuse-ld=mold 的编译器会在该 flag 上报错；
    # rustc 1.70+ 默认已使用 lld，mold 仅为可选的进一步加速，故跳过而非报错。
    if ! printf 'int main(void){return 0;}\n' | "${CC:-cc}" -fuse-ld=mold -x c - -o /dev/null 2>/dev/null; then
        if [ -f "$cfg" ] && grep -q 'fuse-ld=mold' "$cfg" 2>/dev/null; then
            rm -f "$cfg"
            rmdir "$(dirname "$cfg")" 2>/dev/null || true
        fi
        echo "  [SKIP] 当前编译器不支持 -fuse-ld=mold (需 gcc≥12.1 或 clang≥12)，已跳过 mold 配置"
        return
    fi
    local cfg="$RUST_DIR/.cargo/config.toml"
    if [ -f "$cfg" ]; then
        return 0
    fi
    mkdir -p "$(dirname "$cfg")"
    cat > "$cfg" <<'CARGOEOF'
# mold 快速链接器 (由 install.sh --mold 自动配置)
[target.x86_64-unknown-linux-gnu]
rustflags = ["-C", "link-arg=-fuse-ld=mold"]
CARGOEOF
    echo "  [OK] .cargo/config.toml 已配置 mold"
}

if [ ! -f "$RUST_DIR/Cargo.lock" ]; then
  echo "错误: 未找到 $RUST_DIR/Cargo.lock，无法执行锁定构建。" >&2
  exit 1
fi
if [ ! -f "$FRONTEND_DIR/package.json" ]; then
  echo "错误: 未找到 $FRONTEND_DIR/package.json。" >&2
  exit 1
fi
if [ ! -f "$FRONTEND_DIR/package-lock.json" ]; then
  echo "错误: 未找到 $FRONTEND_DIR/package-lock.json，无法执行可复现的 npm ci。" >&2
  exit 1
fi

LOG=$(mktemp "${TMPDIR:-/tmp}/nonoclaw-install.XXXXXX")
echo "NonoClaw · $MODE_LABEL"
echo "构建日志：$LOG"

# Keep successful builds short. Preserve the actual exit status and diagnostics.
run_step() {
    local label=$1 status start=$SECONDS offset
    shift
    printf '%s\n' "$label"
    printf '\n== %s ==\n' "$label" >>"$LOG"
    offset=$(wc -c <"$LOG")
    if $VERBOSE; then
        "$@" 2>&1 | tee -a "$LOG" || { status=$?; return "$status"; }
    elif "$@" >>"$LOG" 2>&1; then
        tail -c "+$((offset+1))" "$LOG" | awk '
            /^npm warn deprecated / { deprecated++; next }
            /^npm warn install-scripts .*allow-scripts.*allowScripts/ { next }
            /^[0-9]+ (vulnerabilities|vulnerability)/ { print "  npm 审计：" $0; next }
            /^warning: .*generated [0-9]+ warning/ { next }
            /^warning:|^npm warn |^\(!\)|^Circular chunk:|^  • .*warning/ { print "  " substr($0,1,220) }
            END { if (deprecated) print "  npm 提示：" deprecated " 个依赖已弃用，详见构建日志。" }
        '
    else
        status=$?
        echo "失败：$label（退出码 $status），完整日志：$LOG" >&2
        tail -c "+$((offset+1))" "$LOG" | tail -n 30 >&2
        return "$status"
    fi
    printf '  完成 · %ds\n' "$((SECONDS-start))"
}

setup_mold
if command -v mold >/dev/null; then
    configure_mold_for_cargo
elif grep -q 'link-arg=-fuse-ld=mold' "$RUST_DIR/.cargo/config.toml" 2>/dev/null; then
    # The checked-in config selects mold on Linux x64, even on a fresh clone.
    export RUSTFLAGS="${RUSTFLAGS-}"
fi

cd "$FRONTEND_DIR"
# electron-builder manages its own runtime. The optional development runtime
# is fetched by npm's predesktop script only when starting Electron directly.
export ELECTRON_MIRROR="${ELECTRON_MIRROR:-https://npmmirror.com/mirrors/electron/}"
run_step "[1/5] 安装前端依赖" env ELECTRON_SKIP_BINARY_DOWNLOAD=1 npm ci --prefer-offline --no-fund
run_step "[2/5] 构建 Web 前端" npm run build
if [ ! -f "$FRONTEND_DIR/dist/index.html" ]; then
  echo "错误: 前端构建未生成 $FRONTEND_DIR/dist/index.html。" >&2
  exit 1
fi

cd "$RUST_DIR"
run_step "[3/5] 编译 CLI" cargo build "${CARGO_PROFILE[@]}" --locked --package nonoclaw
if [ ! -x "$BIN_SRC" ]; then
  echo "错误: 未生成可执行文件 $BIN_SRC。" >&2
  exit 1
fi

echo "[4/5] 安装 CLI 和 Web 前端"
mkdir -p "$BIN_DIR"
# The temporary file is on the destination filesystem, so mv performs an
# atomic replacement rather than leaving a source-tree symlink behind.
BIN_TMP="$(mktemp "$BIN_DIR/.nonoclaw.tmp.XXXXXX")"
install -m 0755 "$BIN_SRC" "$BIN_TMP"
mv -f "$BIN_TMP" "$BIN_DST"
BIN_TMP=""
if [ ! -x "$BIN_DST" ] || [ -L "$BIN_DST" ]; then
  echo "错误: 安装后的二进制无效或仍为符号链接: $BIN_DST。" >&2
  exit 1
fi

mkdir -p "$DATA_DIR/frontend"
FRONTEND_TMP="$(mktemp -d "$DATA_DIR/frontend/.dist.tmp.XXXXXX")"
cp -R "$FRONTEND_DIR/dist/." "$FRONTEND_TMP/"
rm -rf "$FRONTEND_DST"
mv "$FRONTEND_TMP" "$FRONTEND_DST"
FRONTEND_TMP=""
if [ ! -f "$FRONTEND_DST/index.html" ]; then
  echo "错误: 安装后的前端缺少 $FRONTEND_DST/index.html。" >&2
  exit 1
fi

# electron-builder recreates linux-unpacked. Keep a configured helper on the
# same filesystem so we can reuse its inode if the new bytes are identical.
sandbox_ready() {
    [[ -f $1 && ! -L $1 && $(stat -c '%u:%g:%a' -- "$1") == 0:0:4755 ]]
}

configure_sandbox() {
    local helper="$ELECTRON_OUT/chrome-sandbox"
    # SHA-256 of chrome-sandbox in the verified Electron 45.8.0 linux-x64 zip.
    # Review this pin when updating Electron. Never elevate an arbitrary build artifact.
    local digest=f16e2562837856845cfc8ebf4aa7f78b57fdadc6b69130509b1db87ce5d2f869
    local -a elevate=()
    if [[ ! -f $helper || -L $helper ]]; then
        echo "错误：桌面包缺少有效的 chrome-sandbox。" >&2
        return 1
    fi
    if sandbox_ready "$helper"; then return 0; fi
    if sandbox_ready "$SANDBOX_TMP/previous" && cmp -s "$SANDBOX_TMP/previous" "$helper"; then
        mv -fT "$SANDBOX_TMP/previous" "$helper"
        return
    fi
    if [[ $(sha256sum <"$helper") != "$digest  -" ]]; then
        echo "错误：Chromium 沙箱校验失败，已跳过提权。请核对 Electron 版本及安装包。" >&2
        return 1
    fi
    if (( EUID != 0 )); then
        elevate=(sudo)
        if [[ ! -t 0 ]]; then elevate+=(-n); fi
        echo "配置 Chromium 沙箱权限（需要时 sudo 会请求密码）"
    fi
    # Create a fresh root-owned inode. Never chown or chmod a user-controlled
    # path as root. Verify the actual bytes again before granting setuid.
    if "${elevate[@]}" /usr/bin/python3 -IS -c '
import hashlib, os, sys
os.umask(0o077)
data = sys.stdin.buffer.read(1024 * 1024)
if hashlib.sha256(data).hexdigest() != sys.argv[1]:
    sys.exit("Chromium sandbox checksum mismatch")
with open(sys.argv[2], "xb") as out:
    out.write(data)
    out.flush()
    os.fchown(out.fileno(), 0, 0)
    os.fchmod(out.fileno(), 0o4755)
' "$digest" "$SANDBOX_TMP/verified" <"$helper" &&
        sandbox_ready "$SANDBOX_TMP/verified"; then
        mv -fT "$SANDBOX_TMP/verified" "$helper"
    else
        echo "提示：未能配置沙箱，桌面启动器将保持禁用。CLI 和 Web 不受影响。请在终端重新运行安装脚本。" >&2
    fi
}

# electron-builder downloads its own 7zip toolset on the first packaging run.
# That extra GitHub request is unnecessary on Linux hosts that already provide
# 7za, and it can make an otherwise cached Electron build fail on a transient
# TLS disconnect. Prefer the trusted system binary while retaining
# electron-builder's download fallback when no system 7zip is installed.
configure_electron_packaging_tools() {
    if [[ -n "${ELECTRON_BUILDER_7ZIP_PATH:-}" ]]; then
        return 0
    fi
    local seven_zip
    seven_zip="$(command -v 7za 2>/dev/null || command -v 7z 2>/dev/null || true)"
    if [[ -n "$seven_zip" && -x "$seven_zip" ]]; then
        export ELECTRON_BUILDER_7ZIP_PATH="$seven_zip"
        echo "  使用系统 7zip：$ELECTRON_BUILDER_7ZIP_PATH"
    fi
}

# electron-builder may still need a network artifact on a fresh machine. Retry
# only errors that look like a transient transport failure. Deterministic
# packaging errors return immediately and keep their original diagnostics.
run_electron_builder_with_retry() {
    local attempts=3 attempt=1 status retry_log
    retry_log="$(mktemp "${TMPDIR:-/tmp}/nonoclaw-electron-builder.XXXXXX")"
    while (( attempt <= attempts )); do
        if ./node_modules/.bin/electron-builder --dir --config electron-builder.yml >"$retry_log" 2>&1; then
            cat "$retry_log"
            rm -f "$retry_log"
            return 0
        fi
        status=$?
        cat "$retry_log"
        if (( attempt == attempts )) || ! grep -Eqi \
            'network socket|ECONNRESET|ECONNREFUSED|ETIMEDOUT|ENOTFOUND|TLS|timed out|disconnected' \
            "$retry_log"; then
            rm -f "$retry_log"
            return "$status"
        fi
        echo "  网络下载暂时失败，${attempt}秒后重试（$attempt/$((attempts-1))）" >&2
        sleep "$attempt"
        ((attempt++))
    done
    rm -f "$retry_log"
    return 1
}

if [ "$BUILD_ELECTRON" = true ]; then
    cd "$FRONTEND_DIR"

    configure_electron_packaging_tools

    # Stage the freshly built binary for electron-builder extraResources.
    # electron-builder.yml references desktop/bin; works for both profiles.
    mkdir -p "$FRONTEND_DIR/desktop/bin"
    rm -f "$FRONTEND_DIR/desktop/bin/nonoclaw" "$FRONTEND_DIR/desktop/bin/nonoclaw.exe"
    install -m 0755 "$BIN_DST" "$FRONTEND_DIR/desktop/bin/nonoclaw"

    ELECTRON_OUT="$FRONTEND_DIR/desktop/release/linux-unpacked"
    SANDBOX_TMP=$(mktemp -d "$FRONTEND_DIR/desktop/.sandbox.XXXXXX")
    if sandbox_ready "$ELECTRON_OUT/chrome-sandbox"; then
        mv "$ELECTRON_OUT/chrome-sandbox" "$SANDBOX_TMP/previous"
    fi
    run_step "[5/5] 打包 Electron 桌面端" run_electron_builder_with_retry
    if [ -x "$ELECTRON_OUT/nonoclaw-frontend" ] && [ -x "$ELECTRON_OUT/resources/nonoclaw/bin/nonoclaw" ]; then
        # Freshness guard: electron-builder output must carry the exact
        # binary we just staged. A silent mismatch (partial build, stale
        # unpacked dir) is the #1 way to run an old backend unknowingly.
        if ! cmp -s "$BIN_DST" "$ELECTRON_OUT/resources/nonoclaw/bin/nonoclaw"; then
            echo "⚠️  打包产物二进制与 staging 不一致 — 原地修正" >&2
            # mv (atomic inode swap) succeeds even while a desktop instance
            # keeps the old file mapped; plain cp would fail with ETXTBSY.
            install -m 0755 "$FRONTEND_DIR/desktop/bin/nonoclaw" \
                "$ELECTRON_OUT/resources/nonoclaw/bin/nonoclaw.fresh"
            mv -f "$ELECTRON_OUT/resources/nonoclaw/bin/nonoclaw.fresh" \
                "$ELECTRON_OUT/resources/nonoclaw/bin/nonoclaw"
        fi
        # Warn if a desktop instance is still running the OLD image —
        # the new binary only takes effect after restarting the app.
        if pgrep -f "$ELECTRON_OUT/nonoclaw-frontend" >/dev/null 2>&1 \
            || pgrep -f "nonoclaw-frontend" >/dev/null 2>&1; then
            echo "提示: 桌面版正在运行 — 新二进制将在下次启动桌面版时生效。"
        fi
        install -m 0755 "$FRONTEND_DIR/desktop/launcher.sh" "$ELECTRON_OUT/nonoclaw-desktop"
        # Convenience symlink (idempotent)
        ln -sfn "$ELECTRON_OUT/nonoclaw-desktop" "$BIN_DIR/nonoclaw-desktop"
        # Install the icon where the Ubuntu desktop icon resolver looks for
        # named icons referenced by the launcher .desktop file.
        ICON_BASE_DIR="${XDG_DATA_HOME:-$HOME/.local/share}/icons/hicolor"
        for ICON_SIZE in 16 32 48 64 128 256 512; do
            ICON_DIR="$ICON_BASE_DIR/${ICON_SIZE}x${ICON_SIZE}/apps"
            mkdir -p "$ICON_DIR"
            install -m 0644 "$FRONTEND_DIR/desktop/icon-${ICON_SIZE}.png" "$ICON_DIR/nonoclaw-desktop.png"
        done
        DESKTOP_DIR="${XDG_DATA_HOME:-$HOME/.local/share}/applications"
        mkdir -p "$DESKTOP_DIR"
        cat > "$DESKTOP_DIR/nonoclaw-desktop.desktop" <<EOF
[Desktop Entry]
Type=Application
Name=NonoClaw
GenericName=AI Coding Agent
Comment=Agent loop + Web UI desktop shell
Exec=$BIN_DIR/nonoclaw-desktop
Icon=$ICON_BASE_DIR/512x512/apps/nonoclaw-desktop.png
Terminal=false
Categories=Development;Utility;
StartupWMClass=nonoclaw-frontend
StartupNotify=true
EOF
        if command -v update-desktop-database >/dev/null 2>&1; then
            update-desktop-database "$DESKTOP_DIR" >/dev/null 2>&1 || true
        fi
        if command -v gtk-update-icon-cache >/dev/null 2>&1; then
            gtk-update-icon-cache -f -t "${XDG_DATA_HOME:-$HOME/.local/share}/icons/hicolor" >/dev/null 2>&1 || true
        fi
        configure_sandbox
    else
        echo "错误：桌面打包产物不完整。详见 $LOG" >&2
        exit 1
    fi

    # ── Windows 交叉编译 (--win) ──────────────────────────────
    if [ "$BUILD_WIN" = true ]; then
        echo "── Windows 桌面安装包 / cross-compile Windows installer ──"
        if ! command -v x86_64-w64-mingw32-gcc >/dev/null 2>&1; then
            echo "错误: 缺少 mingw-w64 (sudo apt install mingw-w64)" >&2
            exit 1
        fi
        # The script's cwd is $FRONTEND_DIR here; cargo needs the workspace root.
        (cd "$RUST_DIR" && run_step "编译 Windows CLI" cargo build --locked --release -p nonoclaw --target x86_64-pc-windows-gnu)
        # Stage ONLY the .exe (electron-builder filter matches both names,
        # so remove the Linux binary first to keep the win package clean).
        rm -f "$FRONTEND_DIR/desktop/bin/nonoclaw"
        install -m 0755 "$RUST_DIR/target/x86_64-pc-windows-gnu/release/nonoclaw.exe" \
            "$FRONTEND_DIR/desktop/bin/nonoclaw.exe"
        # rcedit.exe runs under wine; needs a user-owned WINEPREFIX
        # (the default ~/.wine may be broken from prior partial init).
        export WINEPREFIX="${WINEPREFIX:-$HOME/.wine-nonoclaw}"
        run_step "打包 Windows 桌面端" ./node_modules/.bin/electron-builder --win nsis --x64
        WIN_EXE=$(ls -t "$FRONTEND_DIR/desktop/release/"nonoclaw-desktop-*.exe 2>/dev/null | head -1)
        if [ -n "$WIN_EXE" ]; then
            echo "✓ Windows 安装包: $WIN_EXE"
        else
            echo "警告: Windows 打包失败 (wine/rcedit 常见原因，见上方日志)。" >&2
        fi
        # Restore the Linux binary for subsequent local runs.
        install -m 0755 "$BIN_DST" "$FRONTEND_DIR/desktop/bin/nonoclaw"
        rm -f "$FRONTEND_DIR/desktop/bin/nonoclaw.exe"
    fi
else
    echo "[5/5] 跳过 Electron (--no-electron)"
fi

if ! printf '%s' "$PATH" | tr ':' '\n' | grep -Fx "$BIN_DIR" >/dev/null; then
  printf '提示：将安装目录加入 PATH：export PATH=%q:$PATH\n' "$BIN_DIR"
fi

VERSION=$("$BIN_DST" --version)
if $BUILD_ELECTRON; then
    cmp -s "$BIN_DST" "$ELECTRON_OUT/resources/nonoclaw/bin/nonoclaw" || {
        echo "错误：桌面后端与 CLI 不一致。" >&2
        exit 1
    }
fi
printf '\n安装完成 · %s\n' "$VERSION"
printf 'Web：%q --serve-http 127.0.0.1:8765\n' "$BIN_DST"
if $BUILD_ELECTRON && sandbox_ready "$ELECTRON_OUT/chrome-sandbox"; then
    printf '桌面：%q\n' "$BIN_DIR/nonoclaw-desktop"
fi
