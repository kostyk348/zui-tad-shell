#!/bin/sh
# Обёртка сессии: ZUI-TAD как настоящий рабочий стол (экран входа DM или TTY).
# Логи — в $XDG_STATE_HOME/zui-tad/zui-tad.log (или ~/.local/state/zui-tad).
set -e
state="${XDG_STATE_HOME:-$HOME/.local/state}/zui-tad"
mkdir -p "$state"
export XDG_CURRENT_DESKTOP=zui-tad
export XDG_SESSION_DESKTOP=zui-tad
export XDG_SESSION_TYPE=wayland
export XDG_RUNTIME_DIR="${XDG_RUNTIME_DIR:-/run/user/$(id -u)}"
# Имя Wayland-сокета фиксируем заранее: клиенты (xwayland-satellite, автозапуск)
# должны знать его до старта композитора.
export WAYLAND_DISPLAY="${WAYLAND_DISPLAY:-zui-tad-0}"
# store/session холста — рядом с состоянием, а не в cwd
export ZUI_STORE_PATH="${ZUI_STORE_PATH:-$state/store.sled}"
export ZUI_SESSION_PATH="${ZUI_SESSION_PATH:-$state/session.json}"

bin="${ZUI_COMPOSITOR:-}"
if [ -z "$bin" ]; then
    if [ -x /usr/local/bin/zui-compositor ]; then
        bin=/usr/local/bin/zui-compositor
    else
        bin="$(command -v zui-compositor 2>/dev/null || true)"
    fi
fi
if [ -z "$bin" ]; then
    echo "zui-compositor не найден" >>"$state/zui-tad.log"
    exit 1
fi

# X11-приложения: xwayland-satellite поднимается ПОСЛЕ того, как композитор
# создал Wayland-сокет, иначе ему некуда подключаться.
if command -v xwayland-satellite >/dev/null 2>&1; then
    (
        i=0
        while [ ! -S "$XDG_RUNTIME_DIR/$WAYLAND_DISPLAY" ] && [ "$i" -lt 400 ]; do
            i=$((i + 1))
            sleep 0.05
        done
        exec xwayland-satellite :0
    ) >>"$state/xwayland.log" 2>&1 &
    export DISPLAY=:0
else
    echo "xwayland-satellite не найден — X11-приложения недоступны" >>"$state/zui-tad.log"
fi

# Автозапуск: свои команды — в этот файл (по одной на строку)
autostart="${XDG_CONFIG_HOME:-$HOME/.config}/zui-tad/autostart.sh"
if [ -x "$autostart" ]; then
    "$autostart" >>"$state/autostart.log" 2>&1 &
fi

# Не exec: код выхода композитора должен попасть в лог, иначе первый неудачный
# вход в сессию выглядит как «чёрный экран и ничего».
echo "zui-tad: старт композитора ($bin --drm-render)" >>"$state/zui-tad.log"
set +e
"$bin" --drm-render "$@" >>"$state/zui-tad.log" 2>&1
code=$?
set -e
echo "zui-tad: композитор завершился, код $code" >>"$state/zui-tad.log"
exit "$code"
