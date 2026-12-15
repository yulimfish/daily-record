#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
REV="$(tr -d '[:space:]' < "$ROOT/third_party/aeris-ui.rev")"
PATCH="$ROOT/third_party/aeris-ui-band-11-179.patch"
DEST="$ROOT/build/Aeris-UI"
URL="${AERIS_UI_REPO:-https://github.com/ClaralightDesign/Aeris-UI.git}"

if [ ! -d "$DEST/.git" ]; then
    mkdir -p "$ROOT/build"
    git clone "$URL" "$DEST"
fi

git -C "$DEST" fetch --quiet origin || true
git -C "$DEST" checkout --force "$REV"
if ! git -C "$DEST" apply --reverse --check "$PATCH" >/dev/null 2>&1; then
    git -C "$DEST" apply "$PATCH"
fi

echo "Aeris-UI ready at $DEST ($REV + band-11-179 patch)"
