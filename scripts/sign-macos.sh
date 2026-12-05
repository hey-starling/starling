#!/bin/sh
# Signs a reason-network build for macOS with a lasting identity: always the identifier com.maxgent.reason-network, and
# a certificate of yours. macOS knows a program by its signature when it asks whether it may read a folder it guards
# (Desktop, Documents, Downloads) or reach the local network; signed the same way, a new build or an update keeps those
# answers, where an unsigned one is a new program each time.
#
#   scripts/sign-macos.sh [binary]          (default: target/release/reason-network)
#
# Environment:
#   REASON_NETWORK_SIGN_IDENTITY  the certificate to sign with: its name or SHA-1, as `security find-identity -p
#                                 codesigning` lists it. Default: the only code signing identity there is.
#   REASON_NETWORK_SIGN_KEYCHAIN  a keychain file to take it from (it must be in the keychain search list, as codesign
#                                 requires). Default: the search list (the login keychain).
#
# A self-signed certificate (Keychain Access > Certificate Assistant > Create a Certificate: Self Signed Root, Code
# Signing) needs no trust setting. A Developer ID Application certificate signs with the hardened runtime and a secure
# timestamp, as notarization needs.
#
# Prints the designated requirement, and for a certificate of your own (no developer team) the line
# `certificate-sha1=<SHA-1 of the signing certificate>`: what install.sh takes as REASON_NETWORK_SIGNING_CERT, and the
# release workflow writes into the install.sh it publishes.
set -eu

identifier=com.starling.cli
bin="${1:-target/release/starling}"
keychain="${STARLING_SIGN_KEYCHAIN:-${REASON_NETWORK_SIGN_KEYCHAIN:-}}"
identity="${STARLING_SIGN_IDENTITY:-${REASON_NETWORK_SIGN_IDENTITY:-}}"

die() { printf 'sign-macos: %s\n' "$*" >&2; exit 1; }

[ "$(uname -s)" = Darwin ] || die "codesign is macOS only"
[ -f "$bin" ] || die "no binary at $bin (cargo build --release first)"
command -v codesign >/dev/null 2>&1 || die "codesign not found (install the Xcode command line tools)"

# `security find-identity` lines: `  1) <SHA-1> "<name>" [(<problem>)]`. Untrusted ones are listed too: codesign signs
# with them.
identities() {
  if [ -n "$keychain" ]; then security find-identity -p codesigning "$keychain"; else security find-identity -p codesigning; fi |
    sed -n 's/^ *[0-9][0-9]*) \([0-9A-F]\{40\}\) "\(.*\)".*$/\1 \2/p' | sort -u
}
if [ -z "$identity" ]; then
  found="$(identities)"
  count="$(printf '%s' "$found" | grep -c . || true)"
  [ "$count" -eq 1 ] || die "$count code signing identities found; name one with REASON_NETWORK_SIGN_IDENTITY"
  identity="${found%% *}"
fi
wanted="$(printf '%s' "$identity" | tr 'a-f' 'A-F')"
name="$(identities | while read -r sha n; do
  if [ "$sha" = "$wanted" ] || [ "$n" = "$identity" ]; then
    printf '%s\n' "$n"
    break
  fi
done)"
[ -n "$name" ] || die "no code signing identity $identity"

case "$name" in
  "Developer ID Application:"*) options="--options runtime --timestamp" ;;
  # Apple's timestamp service stamps only signatures by its own certificates.
  *) options="--timestamp=none" ;;
esac

# shellcheck disable=SC2086 # $options is several flags
if [ -n "$keychain" ]; then
  codesign --force --sign "$identity" --identifier "$identifier" $options --keychain "$keychain" "$bin"
else
  codesign --force --sign "$identity" --identifier "$identifier" $options "$bin"
fi
codesign --verify --strict "$bin"

requirement="$(codesign -d -r- "$bin" 2>&1 | sed -n 's/^designated => //p')"
team="$(codesign -dv "$bin" 2>&1 | sed -n 's/^TeamIdentifier=//p')"
printf 'signed %s as %s with "%s"\n' "$bin" "$identifier" "$name"
printf 'designated requirement: %s\n' "$requirement"
case "$team" in
  "" | "not set")
    # The signing certificate's SHA-1, of the certificate itself: codesign words the requirement as `certificate leaf`
    # or `certificate root` depending on the certificate, and for a self-signed one they are the same.
    certs="$(mktemp -d)"
    codesign -d --extract-certificates="$certs/cert" "$bin" 2>/dev/null
    [ -s "$certs/cert0" ] || die "can't read the signing certificate of $bin"
    sha1="$(shasum -a 1 < "$certs/cert0" | cut -c1-40)"
    rm -rf "$certs"
    printf 'certificate-sha1=%s\n' "$sha1" ;;
  *) printf 'team=%s\n' "$team" ;;
esac
