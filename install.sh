#!/bin/sh
# Installs Starling for macOS or Linux.
#
#   curl -fsSL https://github.com/hey-starling/starling/releases/latest/download/install.sh | sh -s -- setup
#   curl -fsSL https://github.com/hey-starling/starling/releases/latest/download/install.sh | sh -s -- <team link>
#   curl -fsSL https://github.com/hey-starling/starling/releases/latest/download/install.sh | sh -s -- <team link> --as <name>
#   curl -fsSL https://github.com/hey-starling/starling/releases/latest/download/install.sh | sh -s -- init <team> --as <name>
#
# Environment: STARLING_BIN_DIR (default ~/.local/bin), STARLING_VERSION (a tag like v1.0.0; default latest),
# STARLING_REPO (default hey-starling/starling), STARLING_DOWNLOAD_BASE (a mirror serving the release files),
# STARLING_ARCHIVE (an archive already on disk; its .sha256 sits beside it), STARLING_GH (the gh binary, when not on PATH),
# STARLING_NO_PROMPT (never ask anything: updates), STARLING_SIGNING_CERT (on macOS, the certificate SHA-1 a build
# of your own is signed with). Legacy REASON_NETWORK_* env vars are also accepted as fallbacks.
set -eu

repo="${STARLING_REPO:-${REASON_NETWORK_REPO:-hey-starling/starling}}"
brand="Starling"
bin_dir="${STARLING_BIN_DIR:-${REASON_NETWORK_BIN_DIR:-$HOME/.local/bin}}"
version="${STARLING_VERSION:-${REASON_NETWORK_VERSION:-latest}}"
no_prompt="${STARLING_NO_PROMPT:-${REASON_NETWORK_NO_PROMPT:-}}"
archive_env="${STARLING_ARCHIVE:-${REASON_NETWORK_ARCHIVE:-}}"
download_base="${STARLING_DOWNLOAD_BASE:-${REASON_NETWORK_DOWNLOAD_BASE:-}}"
gh_env="${STARLING_GH:-${REASON_NETWORK_GH:-}}"
signing_cert_env="${STARLING_SIGNING_CERT:-${REASON_NETWORK_SIGNING_CERT:-}}"
# The certificate (its SHA-1) this release's macOS builds are signed with, when it is one of our own rather than a
# developer team's (those go by their team): written in when the release is made (scripts/pin-signing-cert.sh). Empty:
# the builds are unsigned, or signed by a team.
release_cert=""

say() { printf '%s\n' "$*"; }
die() { say "starling install: $*" >&2; exit 1; }

gh_logged_in() {
  if [ -n "$gh_env" ]; then
    if [ -x "$gh_env" ]; then
      GH_PROMPT_DISABLED=1 "$gh_env" auth status --hostname github.com >/dev/null 2>&1
    else
      return 1
    fi
  elif command -v gh >/dev/null 2>&1; then
    GH_PROMPT_DISABLED=1 gh auth status --hostname github.com >/dev/null 2>&1
  else
    return 1
  fi
}

case "$(uname -s)" in
  Darwin) os=apple-darwin ;;
  Linux) os=unknown-linux-musl ;;
  *) die "starling runs on macOS and Linux here (on Windows, use install.ps1)" ;;
esac
case "$(uname -m)" in
  arm64 | aarch64) arch=aarch64 ;;
  x86_64 | amd64) arch=x86_64 ;;
  *) die "unsupported CPU: $(uname -m)" ;;
esac
target="$arch-$os"

hand_over() {
  if [ -z "$no_prompt" ] && (exec </dev/tty) 2>/dev/null; then
    case "${1:-}" in
      "") exec "$bin_dir/starling" </dev/tty ;;
      -*|init|join|setup) exec "$bin_dir/starling" "$@" </dev/tty ;;
      *) exec "$bin_dir/starling" join "$@" </dev/tty ;;
    esac
  fi
  case "${1:-}" in
    "") say ""; say "Next, in a terminal: starling" ;;
    -*|init|join|setup) exec "$bin_dir/starling" "$@" ;;
    *) exec "$bin_dir/starling" join "$@" ;;
  esac
}

# With Starling.app, starling here is a link to the engine inside the app, and it updates with the app.
if [ -L "$bin_dir/starling" ] && [ -e "$bin_dir/starling" ]; then
  engine="$(readlink "$bin_dir/starling")"
  case "$engine" in
    *.app/Contents/Resources/starling)
      say "starling here is ${brand}'s ($engine): it updates with ${brand}. To update now: starling upgrade"
      hand_over "$@"
      exit 0 ;;
  esac
fi

asset="starling-$target.tar.gz"
tmp="$(mktemp -d)"
stage=""
trap 'rm -rf "$tmp" ${stage:+"$stage"}' EXIT INT TERM

say "Downloading starling for $target..."
if [ -n "$archive_env" ]; then
  [ -f "$archive_env" ] || die "archive not found: $archive_env"
  [ -f "${archive_env}.sha256" ] || die "checksum not found: ${archive_env}.sha256"
  name="$(basename "$archive_env")"
  [ "$name" = "starling-$target.tar.gz" ] \
    || die "archive $name is not for $target (this machine needs starling-$target.tar.gz)"
  cp "$archive_env" "$tmp/starling.tar.gz"
  cp "${archive_env}.sha256" "$tmp/sum"
elif [ -n "$download_base" ]; then
  base="$download_base"
  curl -fsSL "$base/$asset" -o "$tmp/starling.tar.gz" || die "download failed ($base/$asset)"
  curl -fsSL "$base/$asset.sha256" -o "$tmp/sum" || die "checksum download failed; not installing"
elif gh_logged_in; then
  gh_bin="${gh_env:-gh}"
  if [ "$version" = latest ]; then
    GH_PROMPT_DISABLED=1 "$gh_bin" release download --repo "$repo" --pattern "$asset" --pattern "$asset.sha256" --dir "$tmp" --clobber \
      || die "download failed (gh release download --repo $repo)"
  else
    GH_PROMPT_DISABLED=1 "$gh_bin" release download "$version" --repo "$repo" --pattern "$asset" --pattern "$asset.sha256" --dir "$tmp" --clobber \
      || die "download failed (gh release download --repo $repo $version)"
  fi
  mv "$tmp/$asset" "$tmp/starling.tar.gz"
  mv "$tmp/$asset.sha256" "$tmp/sum"
else
  if [ "$version" = latest ]; then
    base="https://github.com/$repo/releases/latest/download"
  else
    base="https://github.com/$repo/releases/download/$version"
  fi
  curl -fsSL "$base/$asset" -o "$tmp/starling.tar.gz" \
    || die "couldn't download $base/$asset. Check your network, or set STARLING_ARCHIVE to an archive you downloaded."
  curl -fsSL "$base/$asset.sha256" -o "$tmp/sum" || die "checksum download failed; not installing"
fi
want="$(cut -d' ' -f1 < "$tmp/sum")"
if command -v shasum >/dev/null 2>&1; then
  got="$(shasum -a 256 "$tmp/starling.tar.gz" | cut -d' ' -f1)"
else
  got="$(sha256sum "$tmp/starling.tar.gz" | cut -d' ' -f1)"
fi
[ -n "$want" ] && [ "$want" = "$got" ] || die "checksum mismatch; not installing"
tar --no-same-owner -xzf "$tmp/starling.tar.gz" -C "$tmp"
team() { codesign -dv "$1" 2>&1 | sed -n 's/^TeamIdentifier=//p'; }
cert="$(printf '%s' "${signing_cert_env:-$release_cert}" | tr 'A-F' 'a-f')"
case "$cert" in
  *[!0-9a-fA-F]*) die "the signing certificate must be a SHA-1 (40 hex digits), not $cert" ;;
esac
[ -z "$cert" ] || [ "${#cert}" -eq 40 ] || die "the signing certificate must be a SHA-1 (40 hex digits), not $cert"
if [ "$os" = apple-darwin ] && command -v codesign >/dev/null 2>&1; then
  have=""
  [ -e "$bin_dir/starling" ] && have="$(team "$bin_dir/starling")"
  case "$have" in
    "" | "not set")
      if [ -n "$cert" ]; then
        req="identifier \"com.starling.cli\" and certificate leaf = H\"$cert\""
        codesign --verify --strict -R="$req" "$tmp/starling" >/dev/null 2>&1 ||
          die "this build isn't signed with this release's certificate ($cert); not installing"
      fi ;;
    *)
      case "$have" in
        *[!A-Z0-9]*) die "installed binary has an invalid team identifier ($have); not installing" ;;
      esac
      [ "${#have}" -eq 10 ] || die "installed binary has an invalid team identifier ($have); not installing"
      req="anchor apple generic and certificate leaf[subject.OU] = \"$have\" and identifier \"com.starling.cli\""
      codesign --verify --strict -R="$req" "$tmp/starling" >/dev/null 2>&1 ||
        die "this build isn't signed by $have, as the installed one is; keeping that one (try again later)" ;;
  esac
fi
"$tmp/starling" --version >/dev/null 2>&1 || die "the downloaded binary doesn't run here; not installing"
mkdir -p "$bin_dir"
stage="$bin_dir/.starling.new.$$"
install -m 755 "$tmp/starling" "$stage"
mv -f "$stage" "$bin_dir/starling"
stage=""
say "Installed $bin_dir/starling ($("$bin_dir/starling" --version))"

case ":$PATH:" in
  *":$bin_dir:"*) ;;
  *) say "Note: $bin_dir is not on your PATH. Add this to your shell profile:"
     say "  export PATH=\"$bin_dir:\$PATH\"" ;;
esac

rm -rf "$tmp"
trap - EXIT INT TERM

hand_over "$@"
