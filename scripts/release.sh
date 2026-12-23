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

export TAURI_SIGNING_PRIVATE_KEY="$(cat "${OMNI_SYNC_KEY:-$HOME/.tauri/omni-sync.key}")"
export TAURI_SIGNING_PRIVATE_KEY_PASSWORD="${TAURI_SIGNING_PRIVATE_KEY_PASSWORD:-}"
npm run tauri build -- --bundles app,dmg

B=src-tauri/target/release/bundle
OUT=$(mktemp -d)
cp "$B/macos/OmniSync.app.tar.gz" "$OUT/OmniSync_$ARCH.app.tar.gz"
cp "$B"/dmg/OmniSync_"$VERSION"_*.dmg "$OUT/"
cat > "$OUT/latest.json" <<JSON
{
  "version": "$VERSION",
  "pub_date": "$(date -u +%Y-%m-%dT%H:%M:%SZ)",
  "platforms": {
    "darwin-$ARCH": {
      "signature": "$(cat "$B/macos/OmniSync.app.tar.gz.sig")",
      "url": "https://github.com/$REPO/releases/download/$TAG/OmniSync_$ARCH.app.tar.gz"
    }
  }
}
JSON

git tag "$TAG"
git push origin HEAD "$TAG"
gh release create "$TAG" "$OUT"/* --repo "$REPO" --title "$TAG" --verify-tag --generate-notes
