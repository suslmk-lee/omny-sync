#!/bin/sh
# Build, sign and publish a release for the current machine's macOS architecture.
# Usage: bump `version` in src-tauri/Cargo.toml, commit, then run scripts/release.sh
set -eu
cd "$(dirname "$0")/.."

REPO=suslmk-lee/omny-sync
VERSION=$(sed -n 's/^version = "\(.*\)"/\1/p' src-tauri/Cargo.toml | head -1)
TAG="v$VERSION"
case "$(uname -m)" in arm64) ARCH=aarch64 ;; *) ARCH=x86_64 ;; esac

[ -z "$(git status --porcelain)" ] || { echo "working tree not clean" >&2; exit 1; }

# The app is signed with a fixed self-signed identity, so macOS sees every release as the
# same app and doesn't ask for keychain access again after each update.
security find-identity -p codesigning | grep -q '"OmniSync Code Signing"' || {
  echo "signing identity 'OmniSync Code Signing' is not in the keychain." >&2
  echo "restore it: security import ~/.tauri/omni-sync-codesign.p12 -P \"\$(cat ~/.tauri/omni-sync-codesign.pass)\" -T /usr/bin/codesign" >&2
  exit 1
}

export TAURI_SIGNING_PRIVATE_KEY="$(cat "${OMNI_SYNC_KEY:-$HOME/.tauri/omni-sync.key}")"
export TAURI_SIGNING_PRIVATE_KEY_PASSWORD="${TAURI_SIGNING_PRIVATE_KEY_PASSWORD:-}"
npm run tauri build -- --bundles app,dmg

B=src-tauri/target/release/bundle
OUT=$(mktemp -d)
cp "$B/macos/OmniSync.app.tar.gz" "$OUT/OmniSync_$ARCH.app.tar.gz"
cp "$B"/dmg/OmniSync_"$VERSION"_*.dmg "$OUT/"
# Release notes shown in the app's update panel and on GitHub: commit subjects since the
# previous tag, without version bumps and without the "feat: " style prefixes.
PREV=$(git describe --tags --abbrev=0 2>/dev/null || true)
NOTES=$(git log --format='%s' ${PREV:+"$PREV"..}HEAD | grep -v '^chore' | sed -E 's/^[a-z]+(\([^)]*\))?: */- /' || true)
[ -n "$NOTES" ] || NOTES="- 안정성 개선"

VERSION="$VERSION" NOTES="$NOTES" SIG="$(cat "$B/macos/OmniSync.app.tar.gz.sig")" \
URL="https://github.com/$REPO/releases/download/$TAG/OmniSync_$ARCH.app.tar.gz" PLATFORM="darwin-$ARCH" \
python3 - > "$OUT/latest.json" <<'PY'
import json, os, datetime
e = os.environ
print(json.dumps({
    "version": e["VERSION"],
    "notes": e["NOTES"],
    "pub_date": datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
    "platforms": {e["PLATFORM"]: {"signature": e["SIG"], "url": e["URL"]}},
}, ensure_ascii=False, indent=2))
PY

git tag "$TAG"
git push origin HEAD "$TAG"
gh release create "$TAG" "$OUT"/* --repo "$REPO" --title "$TAG" --verify-tag --notes "$NOTES"
