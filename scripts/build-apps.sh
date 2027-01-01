#!/usr/bin/env bash
# Builds and signs the app from the release binary:
#   target/SSHRemote.app   one executable, sshr (com.sshr.remote): controls other
#                          Macs, and `sshr host ...` lets this Mac be controlled
#
# The host service runs the app's main executable, so its TCC permissions
# belong to the app. They are bound to the code signature, so the app is
# signed with a fixed certificate to keep permissions across rebuilds:
#   1. $SSHR_SIGN_IDENTITY if set;
#   2. an existing Developer ID Application / Apple Development certificate;
#   3. a self-signed "SSHR Local Signing" certificate, created on first use.
# --adhoc signs ad hoc instead (permissions must be granted again after every build).
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
APP="$ROOT/target/SSHRemote.app"
LOCAL_CERT_NAME="SSHR Local Signing"
KEYCHAIN="$HOME/Library/Keychains/login.keychain-db"

usage() {
    echo "usage: $0 [--adhoc]" >&2
    exit 2
}

ADHOC=0
while [[ $# -gt 0 ]]; do
    case "$1" in
        --adhoc) ADHOC=1 ;;
        -h | --help) usage ;;
        *) echo "unknown option: $1" >&2; usage ;;
    esac
    shift
done

# shellcheck source=common.sh
source "$ROOT/scripts/common.sh"

# SHA-1 of the first valid identity whose name starts with $1.
find_valid_identity() {
    security find-identity -p codesigning -v 2>/dev/null |
        awk -v prefix="\"$1" 'index($0, prefix) { print $2; exit }'
}

# SHA-1 of the local self-signed identity. It is untrusted, so it is absent
# from the -v listing, but codesign accepts it.
find_local_identity() {
    security find-identity -p codesigning 2>/dev/null |
        awk -v name="\"$LOCAL_CERT_NAME\"" 'index($0, name) { print $2; exit }'
}

create_local_identity() {
    log "creating self-signed code signing certificate \"$LOCAL_CERT_NAME\""
    local pass
    TMP_DIR="$(mktemp -d)"
    trap 'rm -rf "$TMP_DIR"' EXIT
    local tmp="$TMP_DIR"
    pass="$(openssl rand -hex 16)"
    cat >"$tmp/cert.cnf" <<EOF
[req]
distinguished_name = dn
x509_extensions = ext
prompt = no
[dn]
CN = $LOCAL_CERT_NAME
[ext]
basicConstraints = critical, CA:false
keyUsage = critical, digitalSignature
extendedKeyUsage = critical, codeSigning
subjectKeyIdentifier = hash
EOF
    openssl req -x509 -newkey rsa:2048 -nodes -days 3650 -sha256 \
        -config "$tmp/cert.cnf" -keyout "$tmp/key.pem" -out "$tmp/cert.pem" 2>/dev/null
    # The Security framework cannot read OpenSSL 3+ default PKCS#12 encryption; use the legacy algorithms.
    openssl pkcs12 -export -inkey "$tmp/key.pem" -in "$tmp/cert.pem" -name "$LOCAL_CERT_NAME" \
        -keypbe PBE-SHA1-3DES -certpbe PBE-SHA1-3DES -macalg sha1 \
        -passout "pass:$pass" -out "$tmp/identity.p12"
    security import "$tmp/identity.p12" -k "$KEYCHAIN" -f pkcs12 -P "$pass" -T /usr/bin/codesign >/dev/null
}

pick_identity() {
    if [[ -n "${SSHR_SIGN_IDENTITY:-}" ]]; then
        echo "$SSHR_SIGN_IDENTITY"
        return
    fi
    local id
    for prefix in "Developer ID Application" "Apple Development"; do
        id="$(find_valid_identity "$prefix")"
        if [[ -n "$id" ]]; then
            log "signing with existing \"$prefix\" certificate ($id)"
            echo "$id"
            return
        fi
    done
    id="$(find_local_identity)"
    if [[ -z "$id" ]]; then
        create_local_identity
        id="$(find_local_identity)"
        [[ -n "$id" ]] || { echo "error: \"$LOCAL_CERT_NAME\" not found after import" >&2; exit 1; }
    fi
    log "signing with \"$LOCAL_CERT_NAME\" ($id)"
    echo "$id"
}

# build_bundle <app dir> <executable> <Info.plist template> <icns>
build_bundle() {
    local app="$1" exe="$2" info="$3" icon="$4"
    rm -rf "$app"
    mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
    cp "$ROOT/target/release/$exe" "$app/Contents/MacOS/$exe"
    cp "$ROOT/packaging/icons/$icon" "$app/Contents/Resources/AppIcon.icns"
    sed "s/@VERSION@/$(workspace_version)/g" "$ROOT/packaging/$info" >"$app/Contents/Info.plist"
    plutil -lint -s "$app/Contents/Info.plist"
}

# sign_bundle <app dir> <bundle id> <identity>; run after all files are in place.
sign_bundle() {
    codesign --force --timestamp=none --identifier "$2" --sign "$3" "$1"
    codesign --verify --strict "$1"
}

log "building sshr (release)"
cargo build --release --locked -p sshr-client --manifest-path "$ROOT/Cargo.toml"
build_bundle "$APP" sshr Info.plist.in Client.icns
if [[ "$ADHOC" -eq 1 ]]; then
    log "signing ad hoc"
    IDENTITY="-"
else
    IDENTITY="$(pick_identity)"
fi
sign_bundle "$APP" com.sshr.remote "$IDENTITY"
log "built $APP"
