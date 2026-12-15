//! DRM/TTY: libseat-сессия, карта, план вывода и настоящая TTY-сессия.
//!
//! Слой 0 (`--drm`): сессия, открытие карт через libseat, перечисление crtc и
//! коннекторов — безопасная проба, ничего не захватывает.
//!
//! Слой 1 (`--drm-render`): полноценный calloop-цикл на TTY:
//!   * libseat-сессия и её notifier (пауза/активация при переключении VT);
//!   * Wayland-сокет (`ListeningSocketSource`) — клиенты подключаются;
//!   * libinput (`LibinputInputBackend`) — клавиатура, мышь, колесо;
//!   * vblank (`DrmDeviceNotifier`) — кадр уходит на экран по событиям flip;
//!   * два dumb-буфера (double buffering) + CPU-композитор (`crate::cpu::compose`);
//!   * первый кадр — `commit` (modeset), дальше — `page_flip`.
//!
//! Путь A: GL не нужен, dmabuf не регистрируем, клиенты идут через wl_shm.

use crate::state::{ClientData, CompositorState};
use anyhow::{Context, Result};
use parking_lot::Mutex;
use smithay::backend::{
    drm::{
        DrmDevice, DrmDeviceFd, DrmDeviceNotifier, DrmEvent, DrmSurface, PlaneConfig, PlaneState,
    },
    libinput::{LibinputInputBackend, LibinputSessionInterface},
    session::{libseat::LibSeatSession, Event as SessionEvent, Session},
};
use smithay::reexports::calloop::{
    timer::{TimeoutAction, Timer},
    EventLoop,
};
use smithay::reexports::drm::{
    buffer::{Buffer as DrmBuffer, DrmFourcc},
    control::{
        connector, crtc, dumbbuffer::DumbBuffer, framebuffer, Device as DrmControlDevice, Mode,
    },
};
use smithay::reexports::input::Libinput;
use smithay::reexports::rustix::fs::OFlags;
use smithay::reexports::wayland_server::Display;
use smithay::utils::{Physical, Rectangle, Transform};
use smithay::wayland::socket::ListeningSocketSource;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tad_core::GraphStore;

/// Номинальный интервал тика (≈60 Гц; реальный темп задаёт vblank).
const FRAME_INTERVAL: Duration = Duration::from_millis(16);

/// Список карт `/dev/dri/card*`.
fn card_paths() -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir("/dev/dri")
        .map(|d| {
            d.flatten()
                .map(|e| e.path())
                .filter(|p| {
                    p.file_name()
                        .map(|n| n.to_string_lossy().starts_with("card"))
                        .unwrap_or(false)
                })
                .collect()
        })
        .unwrap_or_default();
    v.sort();
    v
}

/// Коннекторы и их режимы — из sysfs (не требует DRM-API).
fn connectors_for(card: &Path) -> Vec<(String, String, Vec<String>)> {
    let name = card
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut out = Vec::new();
    let Ok(dir) = std::fs::read_dir("/sys/class/drm") else {
        return out;
    };
    for e in dir.flatten() {
        let cname = e.file_name().to_string_lossy().into_owned();
        if !cname.starts_with(&format!("{name}-")) {
            continue;
        }
        let status = std::fs::read_to_string(format!("/sys/class/drm/{cname}/status"))
            .map(|s| s.trim().to_string())
            .unwrap_or_default();
        let modes = std::fs::read_to_string(format!("/sys/class/drm/{cname}/modes"))
            .map(|s| s.lines().take(4).map(|l| l.to_string()).collect())
            .unwrap_or_default();
        out.push((cname, status, modes));
    }
    out.sort();
    out
}

/// Слой 0: поднять сессию, открыть карты, напечатать план. Возвращает число
/// пригодных карт (0 → смысла идти дальше нет).
pub fn probe_and_plan() -> Result<usize> {
    let (mut session, _notifier) =
        LibSeatSession::new().context("libseat: не удалось открыть сессию (нужен seat/VT)")?;
    let seat = session.seat();
    tracing::info!(
        "libseat: seat={seat}, active={} (VT-переключение доступно)",
        session.is_active()
    );

    let cards = card_paths();
    if cards.is_empty() {
        anyhow::bail!("нет /dev/dri/card*");
    }

    let mut usable = 0;
    for path in cards {
        // Открываем ИМЕННО через сессию: это даёт master-права и обработку VT.
        let fd = match session.open(&path, OFlags::RDWR | OFlags::CLOEXEC) {
            Ok(fd) => fd,
            Err(e) => {
                tracing::warn!("{}: сессия не дала fd: {e:?}", path.display());
                continue;
            }
        };
        let (device, _dev_notifier) = match DrmDevice::new(DrmDeviceFd::new(fd.into()), false) {
            Ok(v) => v,
            Err(e) => {
                tracing::warn!("{}: DrmDevice::new: {e}", path.display());
                continue;
            }
        };
        usable += 1;
        println!("карта {}: crtc={}", path.display(), device.crtcs().len());
        for (name, status, modes) in connectors_for(&path) {
            let mark = if status == "connected" { "●" } else { "○" };
            println!(
                "  {mark} {name:<22} {status:<12} режимы: {}",
                modes.join(", ")
            );
        }
    }

    println!();
    if usable == 0 {
        println!("итог: ни одна карта не открылась (занята? нет прав? мы внутри чужой сессии?)");
    } else {
        println!("итог: карт открыто {usable}. TTY-сессия: zui-compositor --drm-render");
    }
    Ok(usable)
}

// ---------------------------------------------------------------- слой 1: calloop

/// Выбранный выход: подключённый коннектор, его режим и CRTC.
fn pick_output(device: &mut DrmDevice) -> Option<(connector::Handle, Mode, crtc::Handle)> {
    let res = device.resource_handles().ok()?;
    for c in res.connectors.iter().copied() {
        let Ok(info) = device.get_connector(c, true) else {
            continue;
        };
        if info.state() != connector::State::Connected {
            continue;
        }
        let Some(mode) = info.modes().first().copied() else {
            continue;
        };
        let mut crtc_handle = None;
        for enc in info.encoders() {
            if let Ok(einfo) = device.get_encoder(*enc) {
                if let Some(h) = einfo.crtc() {
                    if res.crtcs.contains(&h) {
                        crtc_handle = Some(h);
                        break;
                    }
                }
            }
        }
        let crtc = crtc_handle.or_else(|| res.crtcs.first().copied())?;
        return Some((c, mode, crtc));
    }
    None
}

/// Один dumb-буфер + зарегистрированный framebuffer.
struct Frame {
    dumb: DumbBuffer,
    fb: framebuffer::Handle,
}

/// Состояние TTY-сессии (всё, что нужно колбэкам calloop).
struct DrmData {
    state: CompositorState,
    display: Display<CompositorState>,
    device: DrmDevice,
    surface: DrmSurface,
    crtc: crtc::Handle,
    keyboard: smithay::input::keyboard::KeyboardHandle<CompositorState>,
    pointer: smithay::input::pointer::PointerHandle<CompositorState>,
    size: (u32, u32),
    frames: [Frame; 2],
    next: usize,
    need_modeset: bool,
    flip_pending: bool,
    active: bool,
    started: Instant,
    frame_no: u64,
    last_log: Instant,
}

/// Отрисовать холст в dumb-буфер (XRGB8888 в памяти — BGRA).
fn draw_frame(
    device: &DrmDevice,
    frame: &mut Frame,
    state: &mut CompositorState,
    size: (u32, u32),
) -> Result<()> {
    let (w, h) = (size.0.max(1), size.1.max(1));
    let img = crate::cpu::compose_with_cursor(state, (w, h));
    let src = img.data();
    let pitch = DrmBuffer::pitch(&frame.dumb) as usize;
    {
        let mut map = device
            .map_dumb_buffer(&mut frame.dumb)
            .context("map_dumb_buffer")?;
        let len = map.len();
        for y in 0..h as usize {
            let srow = y * w as usize * 4;
            let drow = y * pitch;
            for x in 0..w as usize {
                let s = srow + x * 4;
                let d = drow + x * 4;
                if d + 2 < len {
                    // XRGB8888 в памяти — BGRA
                    map[d] = src[s + 2];
                    map[d + 1] = src[s + 1];
                    map[d + 2] = src[s];
                }
            }
        }
    }
    Ok(())
}

/// Собрать кадр и отдать его на primary-плоскость: первый — `commit`,
/// дальше `page_flip` (ждём vblank через `DrmDeviceNotifier`).
fn present(data: &mut DrmData) -> Result<()> {
    let i = data.next;
    let size = data.size;
    draw_frame(&data.device, &mut data.frames[i], &mut data.state, size)?;

    let plane = data
        .surface
        .planes()
        .primary
        .first()
        .context("нет primary-плоскости")?
        .handle;
    let cfg = PlaneConfig {
        src: Rectangle::from_size((size.0 as f64, size.1 as f64).into()),
        dst: Rectangle::<i32, Physical>::from_size((size.0 as i32, size.1 as i32).into()),
        transform: Transform::Normal,
        alpha: 1.0,
        damage_clips: None,
        fb: data.frames[i].fb,
        fence: None,
    };
    let planes = [PlaneState {
        handle: plane,
        config: Some(cfg),
    }];
    if data.need_modeset {
        data.surface.commit(planes, true).context("commit")?;
        data.need_modeset = false;
    } else {
        data.surface.page_flip(planes, true).context("page_flip")?;
    }
    data.next = 1 - i;
    data.flip_pending = true;
    data.frame_no += 1;
    Ok(())
}

/// Один тик таймера (≈60 Гц): Wayland, screencopy, кадр, автосейв, лог.
fn tick(data: &mut DrmData) {
    data.state.frame_time_ms = data.started.elapsed().as_millis() as u32;

    {
        let DrmData { display, state, .. } = data;
        if let Err(e) = display.dispatch_clients(state) {
            tracing::warn!("dispatch_clients: {e}");
        }
        let _ = display.flush_clients();
    }

    crate::screencopy::process(&mut data.state);

    if data.active && !data.flip_pending {
        if let Err(e) = present(data) {
            tracing::warn!("present: {e:#}");
        }
    }

    // автосейв сессии холста раз в 5 с (только если подпись изменилась)
    if data.state.last_session_save.elapsed() > Duration::from_secs(5) {
        let sig = crate::backend::session_signature(&data.state);
        if sig != data.state.last_session_sig {
            crate::backend::save_session(&data.state);
            data.state.last_session_sig = sig;
        }
        data.state.last_session_save = Instant::now();
    }

    if data.last_log.elapsed() > Duration::from_secs(10) {
        tracing::info!(
            "drm: кадров {}, окон {}, zoom {:.2}",
            data.frame_no,
            data.state.canvas.len(),
            data.state.camera.zoom
        );
        data.last_log = Instant::now();
    }
}

/// Слой 1: настоящая TTY-сессия (Wayland + ввод + vblank).
///
/// Запуск: `zui-compositor --drm-render` ИЗ TTY / из сессии SDDM (забирает консоль!).
pub fn run_drm_session(store: Arc<Mutex<GraphStore>>) -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::from_default_env()
                .add_directive("compositor=info".parse()?),
        )
        .try_init()
        .ok();

    // 1. libseat-сессия: даёт master-права на карту и обработку VT-переключений.
    let (mut session, session_notifier) =
        LibSeatSession::new().context("libseat (нужен seat/VT: запускать из TTY)")?;
    tracing::info!(
        "libseat: seat={}, active={}",
        session.seat(),
        session.is_active()
    );

    // 2. Карта с подключённым коннектором.
    let mut picked: Option<(
        PathBuf,
        DrmDevice,
        DrmDeviceNotifier,
        connector::Handle,
        Mode,
        crtc::Handle,
    )> = None;
    for path in card_paths() {
        let fd = match session.open(&path, OFlags::RDWR | OFlags::CLOEXEC) {
            Ok(fd) => fd,
            Err(e) => {
                tracing::warn!("{}: сессия не дала fd: {e:?}", path.display());
                continue;
            }
        };
        let (mut device, notifier) = match DrmDevice::new(DrmDeviceFd::new(fd.into()), false) {
            Ok(v) => v,
            Err(e) => {
                tracing::warn!("{}: DrmDevice::new: {e}", path.display());
                continue;
            }
        };
        match pick_output(&mut device) {
            Some((conn, mode, crtc)) => {
                picked = Some((path, device, notifier, conn, mode, crtc));
                break;
            }
            None => tracing::warn!("{}: нет подключённого коннектора с режимом", path.display()),
        }
    }
    let (path, mut device, drm_notifier, connector, mode, crtc) =
        picked.context("нет пригодной DRM-карты с подключённым коннектором")?;

    let surface = device
        .create_surface(crtc, mode, &[connector])
        .context("create_surface")?;
    let (w, h) = (mode.size().0 as u32, mode.size().1 as u32);
    tracing::info!(
        "TTY-сессия: {} режим {}x{}@{} — modeset + page_flip + libinput",
        path.display(),
        w,
        h,
        mode.vrefresh()
    );

    // 3. Два dumb-буфера (double buffering).
    let make_frame = |device: &DrmDevice| -> Result<Frame> {
        let dumb = device
            .create_dumb_buffer((w, h), DrmFourcc::Xrgb8888, 32)
            .context("create_dumb_buffer")?;
        let fb = device
            .add_framebuffer(&dumb, 24, 32)
            .context("add_framebuffer")?;
        Ok(Frame { dumb, fb })
    };
    let frames = [make_frame(&device)?, make_frame(&device)?];

    // 4. Wayland display + состояние композитора + seat-устройства.
    let mut display: Display<CompositorState> = Display::new()?;
    let mut state = CompositorState::new(&mut display, store);
    state.set_viewport(w, h);
    state.register_output(w, h);
    let keyboard = state
        .seat
        .add_keyboard(Default::default(), 200, 25)
        .map_err(|e| anyhow::anyhow!("keyboard: {e}"))?;
    state.keyboard = Some(keyboard.clone());
    let pointer = state.seat.add_pointer();
    state.pointer = Some(pointer.clone());
    crate::backend::load_session(&mut state);

    let mut data = DrmData {
        state,
        display,
        device,
        surface,
        crtc,
        keyboard,
        pointer,
        size: (w, h),
        frames,
        next: 0,
        need_modeset: true,
        flip_pending: false,
        active: session.is_active(),
        started: Instant::now(),
        frame_no: 0,
        last_log: Instant::now(),
    };

    // 5. calloop-цикл.
    let mut event_loop: EventLoop<DrmData> = EventLoop::try_new().context("calloop: EventLoop")?;
    let handle = event_loop.handle();

    // 5а. Wayland-сокет.
    let socket = match std::env::var("WAYLAND_DISPLAY") {
        Ok(name) if !name.is_empty() && !name.starts_with('/') => {
            ListeningSocketSource::with_name(&name)
                .or_else(|_| ListeningSocketSource::new_auto())
                .map_err(|e| anyhow::anyhow!("wayland socket: {e:?}"))?
        }
        _ => ListeningSocketSource::new_auto()
            .map_err(|e| anyhow::anyhow!("wayland socket: {e:?}"))?,
    };
    let socket_name = socket.socket_name().to_string_lossy().into_owned();
    std::env::set_var("WAYLAND_DISPLAY", &socket_name);
    tracing::info!("Wayland-сокет: {socket_name}");
    handle
        .insert_source(socket, |stream, _, data: &mut DrmData| {
            match data
                .display
                .handle()
                .insert_client(stream, Arc::new(ClientData::default()))
            {
                Ok(_) => tracing::info!("wayland-клиент подключился"),
                Err(e) => tracing::warn!("insert_client: {e}"),
            }
        })
        .map_err(|e| anyhow::anyhow!("calloop: socket: {e:?}"))?;

    // 5б. libinput (клавиатура/мышь/колесо).
    let mut libinput = Libinput::new_with_udev(LibinputSessionInterface::from(session.clone()));
    libinput
        .udev_assign_seat(&session.seat())
        .map_err(|()| anyhow::anyhow!("udev_assign_seat({})", session.seat()))?;
    let libinput_backend = LibinputInputBackend::new(libinput);
    handle
        .insert_source(libinput_backend, |event, _, data: &mut DrmData| {
            crate::backend::handle_input_event(
                &mut data.state,
                event,
                &data.keyboard,
                &data.pointer,
            );
        })
        .map_err(|e| anyhow::anyhow!("calloop: libinput: {e:?}"))?;

    // 5в. vblank: снимает flip_pending, когда кадр реально ушёл на экран.
    handle
        .insert_source(
            drm_notifier,
            |event, _meta, data: &mut DrmData| match event {
                DrmEvent::VBlank(crtc) => {
                    if crtc == data.crtc {
                        data.flip_pending = false;
                    }
                }
                DrmEvent::Error(e) => tracing::warn!("DRM event error: {e}"),
            },
        )
        .map_err(|e| anyhow::anyhow!("calloop: drm: {e:?}"))?;

    // 5г. Переключение VT: пауза/активация сессии.
    handle
        .insert_source(
            session_notifier,
            |event, _, data: &mut DrmData| match event {
                SessionEvent::PauseSession => {
                    tracing::info!("VT: сессия приостановлена");
                    data.active = false;
                    data.device.pause();
                }
                SessionEvent::ActivateSession => {
                    tracing::info!("VT: сессия активирована");
                    if let Err(e) = data.device.activate(false) {
                        tracing::warn!("device.activate: {e}");
                    }
                    if let Err(e) = data.surface.reset_state() {
                        tracing::warn!("surface.reset_state: {e}");
                    }
                    data.need_modeset = true;
                    data.flip_pending = false;
                    data.active = true;
                }
            },
        )
        .map_err(|e| anyhow::anyhow!("calloop: session: {e:?}"))?;

    // 5д. Тик кадра.
    let timer = Timer::from_duration(FRAME_INTERVAL);
    handle
        .insert_source(timer, |_deadline, _, data: &mut DrmData| {
            tick(data);
            TimeoutAction::ToDuration(FRAME_INTERVAL)
        })
        .map_err(|e| anyhow::anyhow!("calloop: timer: {e:?}"))?;

    tracing::info!("TTY-сессия zui-tad запущена");
    event_loop.run(Duration::from_millis(250), &mut data, |_| {})?;
    Ok(())
}
