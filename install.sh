#!/bin/sh
# Install throng on Linux or macOS from the GitHub release assets.
#
#   curl -fsSL https://raw.githubusercontent.com/Mattbusel/throng/main/install.sh | sh
#
# Environment:
#   THRONG_VERSION          release tag to install, e.g. v0.2.0 (default: latest)
#   THRONG_INSTALL_DIR      where the binary goes (default: ~/.local/bin)
#   THRONG_DOWNLOAD_URL     base URL or local folder holding the assets (mirrors, tests)
#   THRONG_NO_MODIFY_PATH=1 do not add the install folder to your shell profile
#
# Linux gets the static musl CLI build (no desktop app); Apple silicon Macs get
# the full build, Intel Macs the CLI build. Every download is checked against
# its published sha256.
set -eu

REPO="Mattbusel/throng"

say() { printf 'throng-install: %s\n' "$*"; }
die() { printf 'throng-install: error: %s\n' "$*" >&2; exit 1; }

target() {
  os=$(uname -s)
  arch=$(uname -m)
  case "$arch" in
    x86_64 | amd64) arch=x86_64 ;;
    aarch64 | arm64) arch=aarch64 ;;
    *) die "no prebuilt binary for $arch; build from source: cargo install throng --no-default-features" ;;
  esac
  case "$os" in
    Linux) echo "$arch-unknown-linux-musl" ;;
    Darwin)
      # An x86_64 shell under Rosetta on Apple Silicon still gets the native build.
      if [ "$arch" = x86_64 ] && [ "$(sysctl -n sysctl.proc_translated 2>/dev/null || echo 0)" = 1 ]; then arch=aarch64; fi
      # Intel Macs get the CLI build, throng-x86_64-apple-darwin (from 0.6.0).
      echo "$arch-apple-darwin"
      ;;
    MINGW* | MSYS* | CYGWIN* | Windows_NT) die "on Windows use install.ps1: irm https://raw.githubusercontent.com/$REPO/main/install.ps1 | iex" ;;
    *) die "no prebuilt binary for $os; build from source: cargo install throng --no-default-features" ;;
  esac
}

# fetch <url-or-path> <dest>
fetch() {
  case "$1" in
    https://* | http://* | file://*)
      if command -v curl >/dev/null 2>&1; then
        case "$1" in
          https://*) curl -fsSL --proto '=https' --tlsv1.2 --retry 3 -o "$2" "$1" ;;
          *) curl -fsSL -o "$2" "$1" ;;
        esac
      elif command -v wget >/dev/null 2>&1; then
        wget -q -O "$2" "$1"
      else
        die "need curl or wget"
      fi
      ;;
    *) cp "$1" "$2" ;;
  esac
}

sha256() {
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$1" | cut -d' ' -f1
  elif command -v shasum >/dev/null 2>&1; then
    shasum -a 256 "$1" | cut -d' ' -f1
  elif command -v openssl >/dev/null 2>&1; then
    openssl dgst -sha256 "$1" | sed 's/.*= *//'
  else
    die "need sha256sum, shasum or openssl to check the download"
  fi
}

add_to_path() {
  dir=$1
  case ":${PATH:-}:" in *":$dir:"*) return 0 ;; esac
  line="export PATH=\"$dir:\$PATH\""
  if [ "${THRONG_NO_MODIFY_PATH:-0}" = 1 ]; then
    say "$dir is not on PATH; add it with: $line"
    return 0
  fi
  case "${SHELL:-}" in
    */zsh) rc="$HOME/.zshrc" ;;
    */bash) if [ "$(uname -s)" = Darwin ]; then rc="$HOME/.bash_profile"; else rc="$HOME/.bashrc"; fi ;;
    */fish)
      rc="$HOME/.config/fish/config.fish"
      line="fish_add_path \"$dir\""
      mkdir -p "$(dirname "$rc")"
      ;;
    *) rc="$HOME/.profile" ;;
  esac
  if [ -f "$rc" ] && grep -F "$line" "$rc" >/dev/null 2>&1; then
    :
  else
    printf '\n# added by the throng installer\n%s\n' "$line" >>"$rc"
    say "added $dir to PATH in $rc"
  fi
  say "open a new shell, or run: $line"
}

main() {
  t=$(target)
  version=${THRONG_VERSION:-latest}
  if [ -n "${THRONG_DOWNLOAD_URL:-}" ]; then
    base=${THRONG_DOWNLOAD_URL%/}
  elif [ "$version" = latest ]; then
    base="https://github.com/$REPO/releases/latest/download"
  else
    base="https://github.com/$REPO/releases/download/$version"
  fi
  name="throng-$t"
  dir=${THRONG_INSTALL_DIR:-$HOME/.local/bin}

  tmp=$(mktemp -d 2>/dev/null || mktemp -d -t throng)
  trap 'rm -rf "$tmp"' EXIT INT TERM

  say "downloading $name ($version)"
  fetch "$base/$name.tar.gz" "$tmp/$name.tar.gz" || die "download failed: $base/$name.tar.gz"
  fetch "$base/$name.tar.gz.sha256" "$tmp/$name.tar.gz.sha256" || die "download failed: $base/$name.tar.gz.sha256"
  want=$(cut -d' ' -f1 <"$tmp/$name.tar.gz.sha256" | tr 'A-F' 'a-f')
  got=$(sha256 "$tmp/$name.tar.gz" | tr 'A-F' 'a-f')
  [ -n "$want" ] && [ "$want" = "$got" ] || die "sha256 mismatch for $name.tar.gz (expected $want, got $got)"
  say "sha256 ok"

  tar -xzf "$tmp/$name.tar.gz" -C "$tmp"
  [ -f "$tmp/$name/throng" ] || die "archive does not contain $name/throng"
  mkdir -p "$dir"
  # Move into place in one step so a running throng keeps its old file.
  cp "$tmp/$name/throng" "$dir/.throng.new"
  chmod 755 "$dir/.throng.new"
  mv -f "$dir/.throng.new" "$dir/throng"
  say "installed $("$dir/throng" --version 2>/dev/null || echo throng) to $dir/throng"
  add_to_path "$dir"
  # What is ready and what is missing (a model: Claude plan, API key or Ollama).
  echo
  "$dir/throng" doctor 2>/dev/null || true
  echo
  say "next, cd into a project and run: throng"
}

main "$@"
