#!/bin/sh
# Installs Reason Network for macOS or Linux. In a terminal it first hands over to Reason's own setup
# (https://reasonmachines.com/install.sh … network: sign in, create or join a network, and get its invite line);
# otherwise, or when told not to, it installs this engine on its own.
#
#   gh release download --repo maxgent-ai/reason --pattern install.sh --output - | sh
#   gh release download --repo maxgent-ai/reason --pattern install.sh --output - | sh -s -- <team link>
#   gh release download --repo maxgent-ai/reason --pattern install.sh --output - | sh -s -- <team link> --as <name>
#   gh release download --repo maxgent-ai/reason --pattern install.sh --output - | sh -s -- init <team> --as <name>
#
# Environment: REASON_NETWORK_BIN_DIR (default ~/.local/bin; not ~/.reason/bin, which the Reason CLI owns),
# REASON_NETWORK_VERSION (a tag like v1.0.0; default latest), REASON_NETWORK_REPO (default maxgent-ai/reason, private),
# REASON_NETWORK_DOWNLOAD_BASE (a mirror serving the release files), REASON_NETWORK_ARCHIVE (an archive already on disk;
# its .sha256 sits beside it), REASON_NETWORK_GH (the gh binary, when it is not on PATH),
# REASON_NETWORK_NO_PROMPT (never ask anything: updates), REASON_NETWORK_SIGNING_CERT (on macOS, the certificate a build
# of your own is signed with, as `scripts/sign-macos.sh` prints it: what release_cert below is for a release).
set -eu

repo="${REASON_NETWORK_REPO:-hey-starling/starling}"
brand="Peerly"
bin_dir="${REASON_NETWORK_BIN_DIR:-$HOME/.local/bin}"
version="${REASON_NETWORK_VERSION:-latest}"
# The certificate (its SHA-1) this release's macOS builds are signed with, when it is one of our own rather than a
# developer team's (those go by their team): written in when the release is made (scripts/pin-signing-cert.sh). Empty:
# the builds are unsigned, or signed by a team.
release_cert=""

say() { printf '%s\n' "$*"; }
die() { say "reason-network install: $*" >&2; exit 1; }

# Failures here sit inside `if`, so `set -e` does not abort the script. The release repo is private: curl without a
# token cannot see it, and a missing or logged-out gh is how the caller decides to try something else.
gh_logged_in() {
  if [ -n "${REASON_NETWORK_GH:-}" ]; then
    if [ -x "$REASON_NETWORK_GH" ]; then
      GH_PROMPT_DISABLED=1 "$REASON_NETWORK_GH" auth status --hostname github.com >/dev/null 2>&1
    else
      return 1
    fi
  elif command -v gh >/dev/null 2>&1; then
    # Only github.com. A bad login for some other host gh knows about must not hide this one.
    GH_PROMPT_DISABLED=1 gh auth status --hostname github.com >/dev/null 2>&1
  else
    return 1
  fi
}

case "$(uname -s)" in
  Darwin) os=apple-darwin ;;
  Linux) os=unknown-linux-musl ;;
  *) die "reason-network runs on macOS and Linux here (on Windows, use install.ps1)" ;;
esac
case "$(uname -m)" in
  arm64 | aarch64) arch=aarch64 ;;
  x86_64 | amd64) arch=x86_64 ;;
  *) die "unsupported CPU: $(uname -m)" ;;
esac
target="$arch-$os"

# Hand over to reason-network: on its own (without Reason sign-in), it asks a few questions in your terminal. Under
# `gh … | sh` our stdin is the script, so read answers from the terminal itself when there is one.
# (In a subshell: in dash, Ubuntu's sh, a failed redirection on `:` would end the whole script.)
hand_over() {
  if [ -z "${REASON_NETWORK_NO_PROMPT:-}" ] && (exec </dev/tty) 2>/dev/null; then
    case "${1:-}" in
      "") exec "$bin_dir/reason-network" </dev/tty ;;
      -*|init|join|setup) exec "$bin_dir/reason-network" "$@" </dev/tty ;;
      *) exec "$bin_dir/reason-network" join "$@" </dev/tty ;;
    esac
  fi
  case "${1:-}" in
    "") say ""; say "Next, in a terminal: reason-network" ;;
    -*|init|join|setup) exec "$bin_dir/reason-network" "$@" ;;
    *) exec "$bin_dir/reason-network" join "$@" ;;
  esac
}

# With Peerly, reason-network here is a link to the engine inside the app, and it updates with the app: a build
# installed in its place would make two again. Only the hand-over.
if [ -L "$bin_dir/reason-network" ] && [ -e "$bin_dir/reason-network" ]; then
  engine="$(readlink "$bin_dir/reason-network")"
  case "$engine" in
    *.app/Contents/Resources/reason-network)
      say "reason-network here is ${brand}'s ($engine): it updates with ${brand}. To update now: reason-network upgrade"
      hand_over "$@"
      exit 0 ;;
  esac
fi

# Starting fresh in a terminal: Reason's setup, the same as `curl -fsSL https://reasonmachines.com/install.sh | bash -s
# -- network`. You sign in to Reason in your browser, create or join a network there, and this computer's coding agents
# are set up; it ends with the invite line. Reason's CLI then installs and updates this engine. Never asked when joining
# with a link, for agents, or for updates.
if [ $# -eq 0 ] && [ -z "${REASON_NETWORK_NO_PROMPT:-}" ] && [ ! -e "$bin_dir/reason-network" ] && (exec </dev/tty) 2>/dev/null; then
  say "${brand}: sign in to Reason in your browser (free: Google, GitHub, Apple or email), then create or join a network."
  printf 'Use your Reason account? [Y/n] '
  read -r answer </dev/tty || answer=n
  case "$answer" in
    [nN]*) ;;
    *)
      installer="$(curl -fsSL https://reasonmachines.com/install.sh)" || die "couldn't reach reasonmachines.com; try again"
      exec bash -c "$installer" install.sh network </dev/tty
      ;;
  esac
fi

asset="reason-network-$target.tar.gz"
tmp="$(mktemp -d)"
stage=""
trap 'rm -rf "$tmp" ${stage:+"$stage"}' EXIT INT TERM

say "Downloading reason-network for $target..."
if [ -n "${REASON_NETWORK_ARCHIVE:-}" ]; then
  [ -f "$REASON_NETWORK_ARCHIVE" ] || die "archive not found: $REASON_NETWORK_ARCHIVE"
  [ -f "${REASON_NETWORK_ARCHIVE}.sha256" ] || die "checksum not found: ${REASON_NETWORK_ARCHIVE}.sha256"
  # The name is the platform check. An x86_64 build runs under Rosetta on Apple silicon, so --version succeeding
  # would not catch it.
  name="$(basename "$REASON_NETWORK_ARCHIVE")"
  [ "$name" = "reason-network-$target.tar.gz" ] \
    || die "archive $name is not for $target (this machine needs reason-network-$target.tar.gz)"
  cp "$REASON_NETWORK_ARCHIVE" "$tmp/reason-network.tar.gz"
  cp "${REASON_NETWORK_ARCHIVE}.sha256" "$tmp/sum"
elif [ -n "${REASON_NETWORK_DOWNLOAD_BASE:-}" ]; then
  base="$REASON_NETWORK_DOWNLOAD_BASE"
  curl -fsSL "$base/$asset" -o "$tmp/reason-network.tar.gz" || die "download failed ($base/$asset)"
  curl -fsSL "$base/$asset.sha256" -o "$tmp/sum" || die "checksum download failed; not installing"
elif gh_logged_in; then
  gh_bin="${REASON_NETWORK_GH:-gh}"
  if [ "$version" = latest ]; then
    GH_PROMPT_DISABLED=1 "$gh_bin" release download --repo "$repo" --pattern "$asset" --pattern "$asset.sha256" --dir "$tmp" --clobber \
      || die "download failed (gh release download --repo $repo)"
  else
    GH_PROMPT_DISABLED=1 "$gh_bin" release download "$version" --repo "$repo" --pattern "$asset" --pattern "$asset.sha256" --dir "$tmp" --clobber \
      || die "download failed (gh release download --repo $repo $version)"
  fi
  mv "$tmp/$asset" "$tmp/reason-network.tar.gz"
  mv "$tmp/$asset.sha256" "$tmp/sum"
else
  if [ "$version" = latest ]; then
    base="https://github.com/$repo/releases/latest/download"
  else
    base="https://github.com/$repo/releases/download/$version"
  fi
  curl -fsSL "$base/$asset" -o "$tmp/reason-network.tar.gz" \
    || die "couldn't download $repo (it is private). Run 'gh auth login', or set REASON_NETWORK_ARCHIVE to an archive you downloaded."
  curl -fsSL "$base/$asset.sha256" -o "$tmp/sum" || die "checksum download failed; not installing"
fi
want="$(cut -d' ' -f1 < "$tmp/sum")"
if command -v shasum >/dev/null 2>&1; then
  got="$(shasum -a 256 "$tmp/reason-network.tar.gz" | cut -d' ' -f1)"
else
  got="$(sha256sum "$tmp/reason-network.tar.gz" | cut -d' ' -f1)"
fi
[ -n "$want" ] && [ "$want" = "$got" ] || die "checksum mismatch; not installing"
# As whoever runs this owns it, not as the archive says (releases up to v0.12.3 say 1001): as root, tar otherwise gives it
# to that owner, which a restricted root (in a user namespace) can't.
tar --no-same-owner -xzf "$tmp/reason-network.tar.gz" -C "$tmp"
# macOS knows a program by its code signature when it asks whether it may reach the local network or read a folder it
# guards (Desktop, Documents, Downloads). A build signed by a developer team keeps those answers across updates, and so
# does one signed with the same certificate of our own; an unsigned one is a new program every time. So a
# reason-network a team signed is only ever replaced by one that team signed, and a release signed with a certificate
# of our own installs only builds signed with it. Unsigned releases install as they are.
team() { codesign -dv "$1" 2>&1 | sed -n 's/^TeamIdentifier=//p'; }
cert="$(printf '%s' "${REASON_NETWORK_SIGNING_CERT:-$release_cert}" | tr 'A-F' 'a-f')"
case "$cert" in
  *[!0-9a-fA-F]*) die "the signing certificate must be a SHA-1 (40 hex digits), not $cert" ;;
esac
[ -z "$cert" ] || [ "${#cert}" -eq 40 ] || die "the signing certificate must be a SHA-1 (40 hex digits), not $cert"
if [ "$os" = apple-darwin ] && command -v codesign >/dev/null 2>&1; then
  have=""
  [ -e "$bin_dir/reason-network" ] && have="$(team "$bin_dir/reason-network")"
  case "$have" in
    "" | "not set")
      if [ -n "$cert" ]; then
        req="identifier \"com.maxgent.reason-network\" and certificate leaf = H\"$cert\""
        codesign --verify --strict -R="$req" "$tmp/reason-network" >/dev/null 2>&1 ||
          die "this build isn't signed with this release's certificate ($cert); not installing"
      fi ;;
    *)
      case "$have" in
        *[!A-Z0-9]*) die "installed binary has an invalid team identifier ($have); not installing" ;;
      esac
      [ "${#have}" -eq 10 ] || die "installed binary has an invalid team identifier ($have); not installing"
      req="anchor apple generic and certificate leaf[subject.OU] = \"$have\" and identifier \"com.maxgent.reason-network\""
      codesign --verify --strict -R="$req" "$tmp/reason-network" >/dev/null 2>&1 ||
        die "this build isn't signed by $have, as the installed one is; keeping that one (try again later)" ;;
  esac
fi
# Run for the first time only now, its signature checked: a build signed by someone else never runs here. (A checksum
# beside an archive says nothing of who made it: a mirror or a local archive can bring both.)
"$tmp/reason-network" --version >/dev/null 2>&1 || die "the downloaded binary doesn't run here; not installing"
mkdir -p "$bin_dir"
# A new file moved into place: whatever runs the old one (a hook, an agent's tools) never sees a half-written binary.
stage="$bin_dir/.reason-network.new.$$"
install -m 755 "$tmp/reason-network" "$stage"
mv -f "$stage" "$bin_dir/reason-network"
stage=""
say "Installed $bin_dir/reason-network ($("$bin_dir/reason-network" --version))"

case ":$PATH:" in
  *":$bin_dir:"*) ;;
  *) say "Note: $bin_dir is not on your PATH. Add this to your shell profile:"
     say "  export PATH=\"$bin_dir:\$PATH\"" ;;
esac

rm -rf "$tmp"
trap - EXIT INT TERM

hand_over "$@"
