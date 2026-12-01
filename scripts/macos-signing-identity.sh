#!/bin/bash
# Sourced by start.sh before invoking Tauri's macOS bundler.
if [[ -z "${APPLE_SIGNING_IDENTITY:-}" ]]; then
  signing_identities="$(/usr/bin/security find-identity -v -p codesigning)" || return 1
  APPLE_SIGNING_IDENTITY="$(printf '%s\n' "$signing_identities" |
    awk -F'"' '$2 == "Kohlarnhin Code Signing" { split($1, fields, " "); print fields[2] }' |
    sort -u)"
  unset signing_identities
  if [[ "$APPLE_SIGNING_IDENTITY" == *$'\n'* ]]; then
    printf '%s\n' '钥匙串中有多个 Kohlarnhin Code Signing 身份，请用 APPLE_SIGNING_IDENTITY 指定证书指纹。' >&2
    return 1
  fi
  if [[ -z "$APPLE_SIGNING_IDENTITY" ]]; then
    printf '%s\n' '钥匙串中没有有效的 Kohlarnhin Code Signing 身份，将使用 ad-hoc 签名。' >&2
  fi
fi
export APPLE_SIGNING_IDENTITY="${APPLE_SIGNING_IDENTITY:--}"
