#!/bin/sh
# Установка sp — терминального плеера Spotify.
#   curl -fsSL https://raw.githubusercontent.com/alver714/sp-rs/main/install.sh | sh
# Переменные: SP_VERSION (по умолчанию последняя), SP_INSTALL_DIR (по умолчанию ~/.local/bin).
set -eu

REPO="alver714/sp-rs"
DIR="${SP_INSTALL_DIR:-$HOME/.local/bin}"

say() { printf '%s\n' "$*"; }
die() { printf 'sp: %s\n' "$*" >&2; exit 1; }

case "$(uname -s)" in
  Darwin) os=apple-darwin ;;
  Linux) os=unknown-linux-gnu ;;
  *) die "нет готовой сборки для $(uname -s); из исходников: cargo install --locked --git https://github.com/$REPO sp" ;;
esac
case "$(uname -m)" in
  arm64|aarch64) arch=aarch64 ;;
  x86_64)
    # Rosetta: терминал под x86, а мак на Apple Silicon — берём родную сборку.
    if [ "$os" = apple-darwin ] && [ "$(sysctl -n sysctl.proc_translated 2>/dev/null || echo 0)" = 1 ]; then arch=aarch64; else arch=x86_64; fi ;;
  *) die "неизвестная архитектура: $(uname -m)" ;;
esac
target="$arch-$os"

if [ -n "${SP_VERSION:-}" ]; then
  base="https://github.com/$REPO/releases/download/$SP_VERSION"
else
  base="https://github.com/$REPO/releases/latest/download"
fi

tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

say "→ скачиваю sp ($target)"
curl -fsSL "$base/sp-$target.tar.gz" -o "$tmp/sp.tar.gz" || die "не удалось скачать $base/sp-$target.tar.gz"
curl -fsSL "$base/sp-$target.tar.gz.sha256" -o "$tmp/sp.sha256" || die "не удалось скачать контрольную сумму"

want="$(cut -d' ' -f1 < "$tmp/sp.sha256")"
if command -v sha256sum >/dev/null 2>&1; then
  got="$(sha256sum "$tmp/sp.tar.gz" | cut -d' ' -f1)"
else
  got="$(shasum -a 256 "$tmp/sp.tar.gz" | cut -d' ' -f1)"
fi
[ "$want" = "$got" ] || die "контрольная сумма не сошлась"

tar xzf "$tmp/sp.tar.gz" -C "$tmp"
mkdir -p "$DIR"
install -m 755 "$tmp/sp-$target/sp" "$DIR/sp"
say "✓ установлено: $DIR/sp"

case ":$PATH:" in
  *":$DIR:"*) ;;
  *)
    rc="$HOME/.zshrc"
    case "${SHELL:-}" in
      */bash) if [ "$os" = apple-darwin ]; then rc="$HOME/.bash_profile"; else rc="$HOME/.bashrc"; fi ;;
      */fish) rc="" ; say "! добавь $DIR в PATH: fish_add_path $DIR" ;;
    esac
    line="export PATH=\"$DIR:\$PATH\""
    if [ -n "$rc" ] && ! grep -qsF "$line" "$rc"; then
      printf '\n# sp\n%s\n' "$line" >> "$rc"
      say "✓ $DIR добавлен в PATH ($rc) — открой новый терминал"
    fi ;;
esac

if [ "$os" = unknown-linux-gnu ] && command -v ldconfig >/dev/null 2>&1; then
  for lib in libasound.so.2 libssl.so.3; do
    ldconfig -p 2>/dev/null | grep -q "$lib" || say "! не найдена $lib — поставь пакет (Debian/Ubuntu: libasound2 / libssl3, Fedora: alsa-lib / openssl-libs)"
  done
fi

say ""
say "Дальше: sp login   (нужен Spotify Premium)"
