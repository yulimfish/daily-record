#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
REV="$(tr -d '[:space:]' < "$ROOT/third_party/aeris-ui.rev")"
PATCH="$ROOT/third_party/aeris-ui-band-11-179.patch"
DEST="$ROOT/build/Aeris-UI"
URL="${AERIS_UI_REPO:-https://github.com/ClaralightDesign/Aeris-UI.git}"

if [ ! -e "$DEST/.git" ]; then
    mkdir -p "$ROOT/build"
    git clone "$URL" "$DEST"
fi

if ! git -C "$DEST" cat-file -e "$REV^{commit}" 2>/dev/null; then
    git -C "$DEST" fetch --quiet origin "$REV"
fi
if [ "$(git -C "$DEST" rev-parse HEAD)" != "$REV" ]; then
    if [ -n "$(git -C "$DEST" status --porcelain)" ]; then
        echo "Aeris-UI has local changes at $DEST. Preserving the current checkout." >&2
        exit 1
    fi
    git -C "$DEST" switch --detach "$REV"
fi
if ! git -C "$DEST" apply --reverse --check "$PATCH" >/dev/null 2>&1; then
    git -C "$DEST" apply "$PATCH"
fi

echo "Aeris-UI ready at $DEST ($REV + band-11-179 patch)"
