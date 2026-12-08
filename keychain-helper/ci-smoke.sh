#!/bin/bash
# Smoke test of a signed keychain helper on a macOS CI runner:
#   keychain-helper/ci-smoke.sh <helper binary> <code-signing identity (SHA-1)>
# Builds examples/smoke.rs, signs one copy as Bento (identifier com.apphub.app, pinned
# certificate) and one ad-hoc copy with the same identifier, then runs write/read/delete
# through the helper against a throwaway keychain that is the only one searched, and checks
# that the ad-hoc copy is refused. Restores the user's keychain list and default afterwards.
set -euo pipefail
HELPER="$(cd "$(dirname "$1")" && pwd)/$(basename "$1")"
IDENTITY="$2"
cd "$(dirname "$0")"
WORK="$(mktemp -d)"
cargo build --locked --release --example smoke --target-dir "$WORK/target"
cp "$WORK/target/release/examples/smoke" "$WORK/smoke-bento"
cp "$WORK/target/release/examples/smoke" "$WORK/smoke-other"
codesign --force --sign "$IDENTITY" --identifier com.apphub.app --options runtime "$WORK/smoke-bento"
codesign --force --sign - --identifier com.apphub.app "$WORK/smoke-other"
codesign --display -r- "$WORK/smoke-bento"
# The Intel slice too, when Rosetta is available (signed now, while the identity is reachable).
if arch -x86_64 /usr/bin/true 2>/dev/null; then
  rustup target add x86_64-apple-darwin >/dev/null 2>&1 || true
  if cargo build --locked --release --example smoke --target x86_64-apple-darwin --target-dir "$WORK/target"; then
    cp "$WORK/target/x86_64-apple-darwin/release/examples/smoke" "$WORK/smoke-bento-x86"
    codesign --force --sign "$IDENTITY" --identifier com.apphub.app --options runtime "$WORK/smoke-bento-x86"
  fi
fi

KEYCHAIN="$WORK/smoke.keychain-db"
PASSWORD="$(openssl rand -hex 16)"
OLD_DEFAULT="$(security default-keychain -d user | sed -e 's/^[[:space:]]*"//' -e 's/"[[:space:]]*$//')"
OLD_LIST=()
while IFS='"' read -r _ path _; do
  [[ -n "$path" ]] && OLD_LIST+=("$path")
done <<< "$(security list-keychains -d user)"
restore() {
  security list-keychains -d user -s "${OLD_LIST[@]}" || true
  [[ -n "$OLD_DEFAULT" ]] && security default-keychain -d user -s "$OLD_DEFAULT" || true
  security delete-keychain "$KEYCHAIN" 2>/dev/null || true
  rm -rf "$WORK"
}
trap restore EXIT
security create-keychain -p "$PASSWORD" "$KEYCHAIN"
security set-keychain-settings "$KEYCHAIN"
security unlock-keychain -p "$PASSWORD" "$KEYCHAIN"
security list-keychains -d user -s "$KEYCHAIN"
security default-keychain -d user -s "$KEYCHAIN"

"$WORK/smoke-bento" "$HELPER" accept
"$WORK/smoke-other" "$HELPER" reject
if security find-generic-password -s "Bento SSH" -a bento-ssh-vault "$KEYCHAIN" >/dev/null 2>&1; then
  echo "::error::The smoke test left the keychain item behind"
  exit 1
fi

if [[ -x "$WORK/smoke-bento-x86" ]]; then
  # The x86_64 slice alone keeps its own signature (same cdhash), so this runs exactly that code.
  lipo "$HELPER" -thin x86_64 -output "$WORK/helper-x86_64"
  codesign --verify --strict "$WORK/helper-x86_64"
  arch -x86_64 "$WORK/smoke-bento-x86" "$WORK/helper-x86_64" accept
else
  echo "::warning::Rosetta is not available; only the native slice of the helper was smoke-tested."
fi
echo "keychain helper smoke test passed"
