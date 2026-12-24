#!/usr/bin/env bash
set -euo pipefail

# Regression test for the post-merge hook. The fake CLI checks the exact
# settings overlay passed by the hook, then edits requirements harmlessly.
ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
TMP=$(mktemp -d)
SYNC_PATH="$TMP/settings-path"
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
printf '%s' "$settings" > "${SYNC_PATH:?}"
grep -qx '{"vm":{"defaultExecution":"host"}}' "$settings"
[[ "$(pwd)" == *"/NonoClaw" ]]
printf '%s\n' '<!-- requirements-sync regression -->' >> REQUIREMENTS.md
FAKE
chmod +x "$TMP/fake-nonoclaw"

NONOCLAW_BIN="$TMP/fake-nonoclaw" \
  SYNC_PATH="$SYNC_PATH" \
  CODE_REVIEW_GRAPH_PY=python3 \
  bash "$ROOT/scripts/requirements-sync.sh" --base HEAD --dry-run >/dev/null
git -C "$ROOT" diff --exit-code -- REQUIREMENTS.md

NONOCLAW_BIN="$TMP/fake-nonoclaw" \
  SYNC_PATH="$SYNC_PATH" \
  CODE_REVIEW_GRAPH_PY=python3 \
  bash "$ROOT/scripts/requirements-sync.sh" --base HEAD >/dev/null
if git -C "$ROOT" diff --quiet -- REQUIREMENTS.md; then
  echo "requirements-sync did not edit REQUIREMENTS.md" >&2
  exit 1
fi
test -s "$SYNC_PATH"
test ! -e "$(cat "$SYNC_PATH")"
echo "requirements-sync host overlay passed"
