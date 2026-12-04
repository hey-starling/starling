#!/bin/sh
# Writes the certificate a release's macOS builds were signed with (each build's `certificate-sha1=` from
# scripts/sign-macos.sh, one file per build) into its install.sh, whose `release_cert=""` line takes it: installs and
# updates from that release then take only builds signed with it. With no file (the builds are unsigned, or signed by a
# developer team, which install.sh checks by team), install.sh stays as it is.
#
#   scripts/pin-signing-cert.sh <install.sh> [certificate file ...]
set -eu

die() { printf 'pin-signing-cert: %s\n' "$*" >&2; exit 1; }

script="$1"
shift
cert=""
for f in "$@"; do
  [ -e "$f" ] || continue # an unmatched glob
  c="$(tr -d ' \r\n' < "$f" | tr 'A-F' 'a-f')"
  case "$c" in
    "" | *[!0-9a-f]*) die "$f doesn't hold a certificate SHA-1" ;;
  esac
  [ "${#c}" -eq 40 ] || die "$f doesn't hold a certificate SHA-1"
  [ -z "$cert" ] || [ "$cert" = "$c" ] || die "the macOS builds were signed with different certificates ($cert, $c)"
  cert="$c"
done
if [ -z "$cert" ]; then
  printf '%s: no certificate to pin (macOS builds unsigned, or signed by a team)\n' "$script"
  exit 0
fi
[ "$(grep -c '^release_cert=""$' "$script")" -eq 1 ] || die "$script has no single release_cert=\"\" line"
sed "s/^release_cert=\"\"\$/release_cert=\"$cert\"/" "$script" > "$script.pinned"
mv "$script.pinned" "$script"
printf '%s: installs only macOS builds signed with certificate %s\n' "$script" "$cert"
