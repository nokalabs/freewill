#!/usr/bin/env bash
set -euo pipefail

# Resolves a persistent macOS code-signing identity so macOS TCC (Accessibility,
# Screen Recording, Microphone) anchors permissions to `CFBundleIdentifier + Certificate`
# rather than an ephemeral per-build ad-hoc CDHash.
#
# Priority:
#   1. Explicit $APPLE_SIGN_IDENTITY environment variable
#   2. Any valid "Developer ID Application" / "Apple Development" identity in Keychain
#   3. Persistent self-signed "Freewill Local Signing" certificate stored in
#      ~/.freewill/signing/signing.keychain-db (created once automatically, 0 GUI prompts)
#
# Prints `<KIND>|<IDENTITY>|<KEYCHAIN_PATH_OR_EMPTY>` to stdout (`KIND` is `apple`, `local`, or `adhoc`).

if [ -n "${APPLE_SIGN_IDENTITY:-}" ]; then
  if [ "$APPLE_SIGN_IDENTITY" = "-" ]; then
    echo "adhoc|-|"
  else
    echo "apple|${APPLE_SIGN_IDENTITY}|"
  fi
  exit 0
fi

# In non-macOS or CI runners without explicit APPLE_SIGN_IDENTITY, keep public DMG releases ad-hoc
# unless FREEWILL_LOCAL_CERT=1 or running via install-macos.sh.
if [ "${GITHUB_ACTIONS:-}" = "true" ]; then
  echo "adhoc|-|"
  exit 0
fi

# Check for an existing Apple Developer certificate in standard keychains
EXISTING_APPLE="$(security find-identity -v -p codesigning 2>/dev/null \
  | grep -E '"(Developer ID Application|Apple Development):' \
  | head -n 1 \
  | awk '{print $2}' || true)"

if [ -n "$EXISTING_APPLE" ]; then
  echo "apple|${EXISTING_APPLE}|"
  exit 0
fi

SIGN_DIR="$HOME/.freewill/signing"
KC_PATH="$SIGN_DIR/signing.keychain-db"
PASS_FILE="$SIGN_DIR/signing.pass"
CERT_CN="Freewill Local Signing"

mkdir -p "$SIGN_DIR"
chmod 700 "$SIGN_DIR"

# Ensure our signing keychain is registered in the user's keychain search list
ensure_in_search_list() {
  local current=()
  while IFS= read -r line; do
    local cleaned
    cleaned="$(echo "$line" | sed -E 's/^[[:space:]]*"|"[[:space:]]*$//g')"
    [ -n "$cleaned" ] && current+=("$cleaned")
  done < <(security list-keychains -d user)

  local found=0
  for k in "${current[@]:-}"; do
    if [ "$k" = "$KC_PATH" ]; then
      found=1
      break
    fi
  done
  if [ "$found" -eq 0 ]; then
    security list-keychains -d user -s "$KC_PATH" "${current[@]}"
  fi
}

if [ -f "$KC_PATH" ] && [ -f "$PASS_FILE" ]; then
  KC_PASS="$(cat "$PASS_FILE")"
  security unlock-keychain -p "$KC_PASS" "$KC_PATH" 2>/dev/null || true
  ensure_in_search_list
  # Omit `-v` so our persistent self-signed local certificate is always reused without regenerating!
  EXISTING_LOCAL="$(security find-identity -p codesigning "$KC_PATH" 2>/dev/null \
    | grep "$CERT_CN" \
    | head -n 1 \
    | awk '{print $2}' || true)"
  if [ -n "$EXISTING_LOCAL" ]; then
    echo "local|${EXISTING_LOCAL}|${KC_PATH}"
    exit 0
  fi
fi

# Generate a persistent 10-year Code Signing certificate once
TMP_DIR="$(mktemp -d)"
trap 'rm -rf "$TMP_DIR"' EXIT

KC_PASS="$(openssl rand -hex 24)"
printf '%s' "$KC_PASS" > "$PASS_FILE"
chmod 600 "$PASS_FILE"

rm -f "$KC_PATH"
security create-keychain -p "$KC_PASS" "$KC_PATH"
security set-keychain-settings "$KC_PATH"
security unlock-keychain -p "$KC_PASS" "$KC_PATH"
ensure_in_search_list

cat > "$TMP_DIR/openssl.cnf" <<EOF
[ req ]
distinguished_name = dn
x509_extensions = codesign_ext
prompt = no

[ dn ]
CN = $CERT_CN
O = NokaLabs

[ codesign_ext ]
basicConstraints = critical,CA:FALSE
keyUsage = critical,digitalSignature
extendedKeyUsage = critical,codeSigning
subjectKeyIdentifier = hash
EOF

openssl req -x509 -newkey rsa:2048 -nodes \
  -keyout "$TMP_DIR/key.pem" \
  -out "$TMP_DIR/cert.pem" \
  -days 3650 \
  -config "$TMP_DIR/openssl.cnf" >/dev/null 2>&1

# Legacy-compatible PKCS#12 MAC/cipher so macOS `security import` accepts it on all macOS versions
openssl pkcs12 -export \
  -inkey "$TMP_DIR/key.pem" \
  -in "$TMP_DIR/cert.pem" \
  -out "$TMP_DIR/cert.p12" \
  -name "$CERT_CN" \
  -passout "pass:$KC_PASS" \
  -legacy >/dev/null 2>&1 || \
openssl pkcs12 -export \
  -inkey "$TMP_DIR/key.pem" \
  -in "$TMP_DIR/cert.pem" \
  -out "$TMP_DIR/cert.p12" \
  -name "$CERT_CN" \
  -passout "pass:$KC_PASS" >/dev/null 2>&1

security import "$TMP_DIR/cert.p12" \
  -k "$KC_PATH" \
  -P "$KC_PASS" \
  -T /usr/bin/codesign \
  -T /usr/bin/security >/dev/null

# Trust certificate for code signing in the user's trust domain if non-interactive
security add-trusted-cert -d -r trustRoot -p codeSign -k "$KC_PATH" "$TMP_DIR/cert.pem" >/dev/null 2>&1 || true

security set-key-partition-list \
  -S apple-tool:,apple:,codesign: \
  -s -k "$KC_PASS" "$KC_PATH" >/dev/null

NEW_ID="$(security find-identity -v "$KC_PATH" 2>/dev/null \
  | grep "$CERT_CN" \
  | head -n 1 \
  | awk '{print $2}' || true)"

if [ -z "$NEW_ID" ]; then
  NEW_ID="$(openssl x509 -in "$TMP_DIR/cert.pem" -noout -fingerprint -sha1 \
    | sed -E 's/.*=//; s/://g')"
fi

if [ -n "$NEW_ID" ]; then
  echo "local|${NEW_ID}|${KC_PATH}"
else
  echo "adhoc|-|"
fi
