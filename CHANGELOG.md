# Changelog

## [0.3.1]

### Fixed

- `zui-tad-session` records the compositor's exit code (`zui-tad: композитор завершился, код N`)
  in `~/.local/state/zui-tad/zui-tad.log`. Without it the first failed login looked like
  "black screen and nothing": `set -e` aborted the wrapper before the code was written.

## [0.3.0]

### Added

- **A real TTY session** (`zui-compositor --drm-render`): one calloop loop that owns a libseat
  seat (VT pause/activate), a Wayland socket, libinput (keyboard, relative and absolute pointer,
  wheel), vblank-driven flips and two double-buffered dumb buffers. The first frame is a modeset
  `commit`, the rest are `page_flip`; the canvas is composed by the same CPU compositor that
  serves `wlr-screencopy`, so no GL, GBM or dmabuf is involved (clients go through `wl_shm`).
- **Card selection by connector**: the DRM backend walks `/dev/dri/card*`, takes the first card
  with a connected connector and derives the CRTC from that connector's encoder (fallback: the
  first CRTC of the card's resource set). Old code took `card0` and the first CRTC blindly.
- `zui-tad-session` runs `--drm-render`, exports `WAYLAND_DISPLAY=zui-tad-0`, and starts
  `xwayland-satellite` only after the compositor's socket exists. Logs:
  `~/.local/state/zui-tad/zui-tad.log`.
- `install.sh` writes the session entry with an absolute `Exec` (so `--user` works), installs only
  into `wayland-sessions` (a Wayland compositor does not belong in `xsessions`), and respects
  `CARGO_FLAGS` and `ZUI_BIN`.

### Fixed

- Removed the stale `zui-tad-shell.desktop` / `zui-tad-shell-session.sh` pair: it pointed at a
  `zui-tad-shell` binary that does not exist any more.
- The session wrapper no longer hard-codes `/usr/local/bin/zui-compositor`.

### Not verified here

- The TTY session is compiled and wired, but the dev box runs X11 and holds DRM master, so it
  cannot be exercised from inside a session. The honest check is one login on real hardware;
  the log path above is where the first run will say what happened.

## [0.2.0]

### Added

- **Server-side window chrome on the canvas.** Every window now gets a frame and a title strip
  drawn by the compositor (in z-order, above the client surface, below the shell): amber border for
  the focused window, dim for the rest, the client title (or `app_id`), the logical size, and the
  camera zoom when it is not 1:1. The strip is cached per window and re-rasterised only when the
  title, focus or width changes.
- **Drag by the title strip.** The strip sits above the window rectangle, so the hit test did not
  see it and pressing it panned the canvas. A shifted hit test fixes it: the title now moves its
  window, and a double click on the title still runs fit-window.
- `phosphor::chrome` with three unit tests (text fitting by measured width, rendering, focus
  makes a difference).

### Fixed

- Clippy is clean across every product crate again (`tad-core`, `de-common`, `phosphor`,
  `compositor`): three `to_vec` allocations, a `next()` naming lint, a dead helper. Previous claim
  of "0 warnings" had drifted.

## [0.1.0]

First snapshot: infinite canvas, Wayland clients, X11 via xwayland-satellite, phosphor shell,
screencopy, DRM layers 0-1 (layer 1 written, unverified).
