#!/bin/bash
# Checks that a Bento.app carries the pinned keychain helper, untouched:
#   keychain-helper/ci-verify.sh <Bento.app> <code-signing identity (SHA-1)>
# sha256 of the file and the cdhash of each architecture must equal keychain-helper/pin.json,
# and the helper must be signed as com.apphub.keychain-helper by the pinned certificate.
set -euo pipefail
APP="$1"
IDENTITY="$2"
PIN="$(cd "$(dirname "$0")" && pwd)/pin.json"
HELPER="$APP/Contents/MacOS/bento-keychain-helper"
pin() {
  python3 -c 'import json, sys
value = json.load(open(sys.argv[1]))
for key in sys.argv[2:]:
    value = value[key]
print(value)' "$PIN" "$@"
}

if [[ ! -f "$HELPER" || ! -x "$HELPER" ]]; then
  echo "::error::Missing or non-executable keychain helper: $HELPER"
  exit 1
fi
SHA256="$(shasum -a 256 "$HELPER" | awk '{print $1}')"
if [[ "$SHA256" != "$(pin sha256)" ]]; then
  echo "::error::Keychain helper bytes changed in $APP (sha256 $SHA256, pinned $(pin sha256))"
  exit 1
fi
for ARCH in arm64 x86_64; do
  CDHASH="$(codesign --display --verbose=3 --arch "$ARCH" "$HELPER" 2>&1 | sed -n 's/^CDHash=//p' | head -1)"
  if [[ "$CDHASH" != "$(pin cdhash "$ARCH")" ]]; then
    echo "::error::Keychain helper $ARCH cdhash is '$CDHASH', pinned $(pin cdhash "$ARCH")"
    exit 1
  fi
  echo "keychain helper $ARCH cdhash $CDHASH (pinned)"
done
codesign --verify --strict --all-architectures \
  -R="identifier \"$(pin identifier)\" and certificate leaf = H\"$IDENTITY\"" "$HELPER"
echo "keychain helper in $APP matches pin.json"
