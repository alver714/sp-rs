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
  *) die "пока есть сборки только для macOS; на других системах: cargo install --locked --git https://github.com/$REPO sp" ;;
esac
case "$(uname -m)" in
  arm64|aarch64) arch=aarch64 ;;
  x86_64)
    # Rosetta: терминал под x86, а мак на Apple Silicon — берём родную сборку.
    if [ "$(sysctl -n sysctl.proc_translated 2>/dev/null || echo 0)" = 1 ]; then arch=aarch64; else arch=x86_64; fi ;;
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
got="$(shasum -a 256 "$tmp/sp.tar.gz" | cut -d' ' -f1)"
[ "$want" = "$got" ] || die "контрольная сумма не сошлась"

tar xzf "$tmp/sp.tar.gz" -C "$tmp"
mkdir -p "$DIR"
install -m 755 "$tmp/sp-$target/sp" "$DIR/sp"
say "✓ установлено: $DIR/sp"

case ":$PATH:" in
  *":$DIR:"*) ;;
  *)
    rc="$HOME/.zshrc"
    case "${SHELL:-}" in */bash) rc="$HOME/.bash_profile" ;; esac
    line="export PATH=\"$DIR:\$PATH\""
    if ! grep -qsF "$line" "$rc"; then
      printf '\n# sp\n%s\n' "$line" >> "$rc"
      say "✓ $DIR добавлен в PATH ($rc) — открой новый терминал"
    fi ;;
esac

say ""
say "Дальше: sp login   (нужен Spotify Premium)"
