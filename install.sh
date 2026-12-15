#!/bin/sh
# Установка ZUI-TAD: бинари, обёртка сессии, сессия для display manager, ассеты.
# Запуск: sudo ./install.sh       (системно: /usr/local)
#         ./install.sh --user     (в ~/.local)
# Переменные: CARGO_FLAGS (напр. --offline), ZUI_BIN (куда ставить бинари).
set -e
cd "$(dirname "$0")"

if [ "$1" = "--user" ]; then
    BIN="${ZUI_BIN:-$HOME/.local/bin}"
    SHARE="${XDG_DATA_HOME:-$HOME/.local/share}"
else
    BIN="${ZUI_BIN:-/usr/local/bin}"
    SHARE=/usr/local/share
fi

echo "== сборка =="
# shellcheck disable=SC2086
cargo build --release ${CARGO_FLAGS:-} -p phosphor --bins
# shellcheck disable=SC2086
cargo build --release ${CARGO_FLAGS:-} -p compositor --features smithay --bin zui-compositor

echo "== бинари -> $BIN =="
mkdir -p "$BIN"
install -m755 target/release/zui-compositor "$BIN/zui-compositor"
install -m755 target/release/zui-preview "$BIN/zui-tad-preview"
install -m755 target/release/shell_shot "$BIN/zui-tad-shot" 2>/dev/null || true
install -m755 target/release/gen_bg "$BIN/zui-tad-genbg" 2>/dev/null || true
install -m755 assets/zui-tad-session.sh "$BIN/zui-tad-session"

echo "== ассеты -> $SHARE/zui-tad =="
mkdir -p "$SHARE/zui-tad/backgrounds"
install -m644 assets/backgrounds/*.png "$SHARE/zui-tad/backgrounds/" 2>/dev/null || true
install -m644 assets/config.example.toml "$SHARE/zui-tad/config.example.toml" 2>/dev/null || true

echo "== сессия для display manager =="
mkdir -p "$SHARE/wayland-sessions"
# Exec пишем абсолютным: DM не всегда ищет обёртку по PATH.
sed "s#^Exec=.*#Exec=$BIN/zui-tad-session#; s#^TryExec=.*#TryExec=$BIN/zui-tad-session#" \
    assets/zui-tad.desktop > "$SHARE/wayland-sessions/zui-tad.desktop"
chmod 644 "$SHARE/wayland-sessions/zui-tad.desktop"

echo
echo "готово. Проверка готовности:  zui-compositor --check"
echo "Nested-режим сразу:           zui-compositor"
echo "Живое превью оболочки:        zui-tad-preview"
echo "Сессия: выберите ZUI-TAD на экране входа (или запустите zui-tad-session из TTY)."
