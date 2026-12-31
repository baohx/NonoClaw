#!/usr/bin/env bash
set -euo pipefail

# Regression tests for the safe requirements-sync contract.
ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
TMP=$(mktemp -d)
trap 'rm -rf "$TMP"; git -C "$ROOT" checkout -- REQUIREMENTS.md' EXIT

cat >"$TMP/fake-nonoclaw" <<'FAKE'
#!/usr/bin/env bash
set -euo pipefail
settings=""
while [[ $# -gt 0 ]]; do
  if [[ "$1" == "--settings" ]]; then settings="$2"; shift 2
  else shift
  fi
done
[[ -n "$settings" && -f "$settings" ]]
grep -qx '{"vm":{"defaultExecution":"host"}}' "$settings"
printf '%s\n' '<!-- requirements-sync regression -->' >> REQUIREMENTS.md
FAKE
chmod +x "$TMP/fake-nonoclaw"

run_sync() {
  NONOCLAW_BIN="$TMP/fake-nonoclaw" \
    CODE_REVIEW_GRAPH_PY=python3 \
    bash "$ROOT/scripts/requirements-sync.sh" "$@"
}

# The post-merge/default path must never invoke the model or edit the file.
run_sync --base HEAD >/dev/null
git -C "$ROOT" diff --exit-code -- REQUIREMENTS.md

# Dry-run remains an explicit preview and still cannot edit the file.
run_sync --base HEAD --dry-run >/dev/null
git -C "$ROOT" diff --exit-code -- REQUIREMENTS.md

# Explicit apply refuses a host/Codex edit, including a staged one.
printf '%s\n' '<!-- host edit -->' >> "$ROOT/REQUIREMENTS.md"
if run_sync --base HEAD --apply >/dev/null 2>&1; then
  echo "requirements-sync unexpectedly overwrote a host edit" >&2
  exit 1
fi
grep -qx '<!-- host edit -->' "$ROOT/REQUIREMENTS.md"
git -C "$ROOT" checkout -- REQUIREMENTS.md

printf '%s\n' '<!-- staged host edit -->' >> "$ROOT/REQUIREMENTS.md"
git -C "$ROOT" add REQUIREMENTS.md
if run_sync --base HEAD --apply >/dev/null 2>&1; then
  echo "requirements-sync unexpectedly overwrote a staged host edit" >&2
  exit 1
fi
git -C "$ROOT" reset --quiet REQUIREMENTS.md
git -C "$ROOT" checkout -- REQUIREMENTS.md

# Explicit apply on a clean file still performs the requested update.
run_sync --base HEAD --apply >/dev/null
grep -qx '<!-- requirements-sync regression -->' "$ROOT/REQUIREMENTS.md"

echo "requirements-sync safe apply passed"
