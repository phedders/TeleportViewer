//! Native windowed client.
//!
//! Uses winit for windowing (native Wayland *and* X11 backends, selected
//! automatically at runtime) and softbuffer for a simple CPU framebuffer.
//! Frames are scaled with nearest-neighbour into the window, preserving the
//! aspect ratio with black bars.
//!
//! The HUD can switch between discovered sources with 1-9 or Tab and shows
//! the protocol, video/audio format, frame rate and receiver counters.

use std::net::SocketAddr;
use std::num::NonZeroU32;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{anyhow, Context, Result};
use winit::application::ApplicationHandler;
use winit::dpi::{LogicalSize, PhysicalPosition, PhysicalSize};
use winit::event::{ElementState, KeyEvent, MouseButton, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::keyboard::{Key, ModifiersState, NamedKey};
use winit::window::{Fullscreen, Window, WindowId};

use crate::audio::AudioPlayer;
use crate::decode::decode_jpeg;
use crate::discovery::{self, Announcement, DiscoveryHandle};
use crate::hud;
use crate::protocol::{AudioFormat, Body, Packet};
use crate::transport::{spawn_reader, Event, ReaderHandle, StatsSnapshot};

type WindowHandle = Arc<Window>;
type Surface = softbuffer::Surface<WindowHandle, WindowHandle>;

/// Open the native viewer and run until the window is closed.
pub fn run_viewer(
    name: String,
    addr: SocketAddr,
    enable_audio: bool,
    show_hud: bool,
) -> Result<()> {
    let (tx, rx) = mpsc::sync_channel(512);
    let reader = spawn_reader(addr, name.clone(), tx.clone());

    let (discovery_tx, discovery_rx) = mpsc::channel();
    let discovery = match discovery::spawn(discovery_tx) {
        Ok(handle) => Some(handle),
        Err(err) => {
            log::warn!("live source discovery unavailable: {err:#}");
            None
        }
    };

    let audio = if enable_audio {
        match AudioPlayer::new() {
            Ok(player) => Some(player),
            Err(err) => {
                log::warn!("audio disabled: {err:#}");
                None
            }
        }
    } else {
        None
    };

    let event_loop =
        EventLoop::new().context("creating window event loop (is Wayland or X11 available?)")?;
    let mut app = App::new(
        tx,
        rx,
        discovery_rx,
        discovery,
        reader,
        audio,
        enable_audio,
        show_hud,
        name,
        addr,
    );
    event_loop
        .run_app(&mut app)
        .context("running the window event loop")?;

    if let Some(err) = app.fatal {
        return Err(err);
    }

    Ok(())
}

#[derive(Clone, Copy)]
struct AudioInfo {
    rate: u32,
    channels: usize,
    format: AudioFormat,
}

#[derive(Clone)]
struct MenuRow {
    index: usize,
    x: usize,
    y: usize,
    width: usize,
    height: usize,
}

struct MenuLayout {
    x: usize,
    y: usize,
    width: usize,
    height: usize,
    title: String,
    footer: String,
    scale: usize,
    rows: Vec<MenuRow>,
}

struct App {
    tx: mpsc::SyncSender<Event>,
    rx: Receiver<Event>,
    discovery_rx: Receiver<Vec<Announcement>>,
    _discovery: Option<DiscoveryHandle>,
    reader: Option<ReaderHandle>,
    audio: Option<AudioPlayer>,
    audio_enabled: bool,

    name: String,
    addr: SocketAddr,
    sources: Vec<Announcement>,

    window: Option<WindowHandle>,
    surface: Option<Surface>,
    // Kept alive alongside the surface.
    _context: Option<softbuffer::Context<WindowHandle>>,

    buffer: Vec<u32>,
    width: usize,
    height: usize,
    pending_jpeg: Option<Vec<u8>>,
    dirty: bool,
    need_first_size: bool,

    connected: bool,
    status: Option<String>,
    frames: u64,
    fps: f32,
    fps_started: Instant,
    last_frame_at: Option<Instant>,
    last_title: Instant,
    last_decode_error: Option<Instant>,
    dropped_frames: u64,
    stats: StatsSnapshot,
    audio_info: Option<AudioInfo>,

    hud_visible: bool,
    fullscreen: bool,
    modifiers: ModifiersState,
    menu_open: bool,
    menu_selected: usize,
    menu_rows: Vec<MenuRow>,
    cursor_position: Option<PhysicalPosition<f64>>,

    fatal: Option<anyhow::Error>,
}

impl App {
    #[allow(clippy::too_many_arguments)]
    fn new(
        tx: mpsc::SyncSender<Event>,
        rx: Receiver<Event>,
        discovery_rx: Receiver<Vec<Announcement>>,
        discovery: Option<DiscoveryHandle>,
        reader: ReaderHandle,
        audio: Option<AudioPlayer>,
        audio_enabled: bool,
        hud_visible: bool,
        name: String,
        addr: SocketAddr,
    ) -> Self {
        Self {
            tx,
            rx,
            discovery_rx,
            _discovery: discovery,
            reader: Some(reader),
            audio,
            audio_enabled,
            name,
            addr,
            sources: Vec::new(),
            window: None,
            surface: None,
            _context: None,
            buffer: Vec::new(),
            width: 0,
            height: 0,
            pending_jpeg: None,
            dirty: false,
            need_first_size: true,
            connected: false,
            status: Some(format!("connecting to {addr}")),
            frames: 0,
            fps: 0.0,
            fps_started: Instant::now(),
            last_frame_at: None,
            last_title: Instant::now() - Duration::from_secs(1),
            last_decode_error: None,
            dropped_frames: 0,
            stats: StatsSnapshot::default(),
            audio_info: None,
            hud_visible,
            fullscreen: false,
            modifiers: ModifiersState::empty(),
            menu_open: false,
            menu_selected: 0,
            menu_rows: Vec::new(),
            cursor_position: None,
            fatal: None,
        }
    }

    fn create_window(&mut self, event_loop: &ActiveEventLoop) -> Result<()> {
        if self.window.is_some() {
            return Ok(());
        }

        let attributes = Window::default_attributes()
            .with_title(format!("Teleport Viewer — {}", self.name))
            .with_inner_size(LogicalSize::new(1280.0, 720.0))
            .with_min_inner_size(LogicalSize::new(640.0, 360.0))
            .with_resizable(true);

        let window = Arc::new(
            event_loop
                .create_window(attributes)
                .context("could not create a window (Wayland or X11)")?,
        );
        let context = softbuffer::Context::new(window.clone())
            .map_err(|e| anyhow!("could not create the software rendering context: {e:?}"))?;
        let surface = softbuffer::Surface::new(&context, window.clone())
            .map_err(|e| anyhow!("could not create the window surface: {e:?}"))?;

        window.request_redraw();
        log::info!("window created; waiting for a video frame");
        self.window = Some(window);
        self.surface = Some(surface);
        self._context = Some(context);
        self.dirty = true;
        Ok(())
    }

    fn handle_event(&mut self, event: Event) {
        match event {
            Event::Connected => {
                self.connected = true;
                self.status = None;
                self.last_title = Instant::now() - Duration::from_secs(1);
                self.dirty = true;
            }
            Event::Disconnected { reason } => {
                if self.connected {
                    log::warn!("disconnected: {reason}");
                }
                self.connected = false;
                self.status = Some(reason);
                self.last_title = Instant::now() - Duration::from_secs(1);
                self.dirty = true;
            }
            Event::Packet(packet) => self.handle_packet(packet),
        }
    }

    fn handle_packet(&mut self, packet: Packet) {
        match packet.body {
            Body::Jpeg { data, .. } => {
                // Keep only the newest frame, so a slow decoder drops frames
                // instead of accumulating latency.
                if self.pending_jpeg.is_some() {
                    self.dropped_frames += 1;
                }
                self.pending_jpeg = Some(data);
            }
            Body::Wave { wave_header, data } => {
                self.audio_info = Some(AudioInfo {
                    rate: wave_header.sample_rate(),
                    channels: wave_header.channels(),
                    format: wave_header.audio_format().unwrap_or(AudioFormat::Unknown),
                });
                if let Some(audio) = &mut self.audio {
                    if let Err(err) = audio.push_packet(&wave_header, &data) {
                        log::debug!("dropping audio packet: {err:#}");
                    }
                }
            }
            Body::Anja { .. } | Body::Unknown { .. } => {}
        }
    }

    fn decode_pending(&mut self) -> Result<()> {
        let Some(jpeg) = self.pending_jpeg.take() else {
            return Ok(());
        };

        let frame = match decode_jpeg(&jpeg) {
            Ok(frame) => frame,
            Err(err) => {
                let now = Instant::now();
                if self.last_decode_error.map_or(true, |last| {
                    now.duration_since(last) > Duration::from_secs(5)
                }) {
                    log::warn!("could not decode video frame: {err:#}");
                    self.last_decode_error = Some(now);
                }
                return Ok(());
            }
        };

        if self.width != frame.width || self.height != frame.height {
            log::info!("video size is {}x{}", frame.width, frame.height);
        }

        self.width = frame.width;
        self.height = frame.height;
        self.buffer = frame.pixels;
        self.last_frame_at = Some(Instant::now());
        self.dirty = true;

        self.frames += 1;
        let elapsed = self.fps_started.elapsed();
        if elapsed >= Duration::from_secs(1) {
            self.fps = self.frames as f32 / elapsed.as_secs_f32();
            self.frames = 0;
            self.fps_started = Instant::now();
        }

        Ok(())
    }

    fn poll_discovery(&mut self) {
        let mut changed = false;
        while let Ok(list) = self.discovery_rx.try_recv() {
            self.sources = list;
            changed = true;
        }
        if changed {
            if self.sources.is_empty() {
                self.menu_selected = 0;
            } else if self.menu_selected >= self.sources.len() {
                self.menu_selected = self.sources.len() - 1;
            }
            self.dirty = true;
        }
    }

    fn open_source_menu(&mut self) {
        self.menu_open = true;
        self.menu_selected = self.current_source_index().unwrap_or(0);
        self.dirty = true;
    }

    fn close_source_menu(&mut self) {
        self.menu_open = false;
        self.menu_rows.clear();
        self.dirty = true;
    }

    fn menu_move(&mut self, delta: isize) {
        if self.sources.is_empty() {
            return;
        }
        let last = self.sources.len() - 1;
        let selected = self.menu_selected as isize + delta;
        self.menu_selected = selected.clamp(0, last as isize) as usize;
        self.dirty = true;
    }

    fn activate_menu_source(&mut self) {
        if let Some(source) = self.sources.get(self.menu_selected).cloned() {
            let addr = source.stream_addr();
            self.close_source_menu();
            self.connect(source.name, addr);
        }
    }

    fn menu_row_at(&self, position: PhysicalPosition<f64>) -> Option<usize> {
        let x = position.x;
        let y = position.y;
        self.menu_rows
            .iter()
            .find(|row| {
                x >= row.x as f64
                    && x < (row.x + row.width) as f64
                    && y >= row.y as f64
                    && y < (row.y + row.height) as f64
            })
            .map(|row| row.index)
    }

    fn current_source_index(&self) -> Option<usize> {
        self.sources
            .iter()
            .position(|source| source.name == self.name && source.stream_addr() == self.addr)
            .or_else(|| {
                self.sources
                    .iter()
                    .position(|source| source.stream_addr() == self.addr)
            })
    }

    fn cycle_source(&mut self, delta: isize) {
        if self.sources.is_empty() {
            log::info!("no Teleport sources discovered yet");
            return;
        }

        let current = self.current_source_index().unwrap_or(0) as isize;
        let count = self.sources.len() as isize;
        let next = ((current + delta) % count + count) % count;
        let source = self.sources[next as usize].clone();
        let addr = source.stream_addr();
        self.connect(source.name, addr);
    }

    fn select_source(&mut self, index: usize) {
        if let Some(source) = self.sources.get(index).cloned() {
            let addr = source.stream_addr();
            self.connect(source.name, addr);
        } else {
            log::info!("no discovered source at position {}", index + 1);
        }
    }

    fn connect(&mut self, name: String, addr: SocketAddr) {
        self.reader = None;
        while self.rx.try_recv().is_ok() {}

        if let Some(audio) = &self.audio {
            audio.flush();
        }

        self.name = name;
        self.addr = addr;
        self.connected = false;
        self.status = Some(format!("connecting to {addr}"));
        self.pending_jpeg = None;
        self.width = 0;
        self.height = 0;
        self.buffer.clear();
        self.last_frame_at = None;
        self.audio_info = None;
        self.dropped_frames = 0;
        self.stats = StatsSnapshot::default();
        self.frames = 0;
        self.fps = 0.0;
        self.fps_started = Instant::now();
        self.last_title = Instant::now() - Duration::from_secs(1);
        self.dirty = true;

        log::info!("switching to {} at {addr}", self.name);
        self.reader = Some(spawn_reader(addr, self.name.clone(), self.tx.clone()));

        if let Some(window) = &self.window {
            window.set_title(&self.title());
        }
    }

    fn size_window_to_video(&mut self, event_loop: &ActiveEventLoop) {
        let Some(window) = &self.window else {
            return;
        };
        if self.width == 0 || self.height == 0 {
            return;
        }

        let (frame_w, frame_h) = (self.width as f64, self.height as f64);
        let (max_w, max_h) = match window
            .current_monitor()
            .or_else(|| event_loop.primary_monitor())
        {
            Some(monitor) => {
                let scale = monitor.scale_factor();
                let size = monitor.size();
                (
                    size.width as f64 / scale * 0.9,
                    size.height as f64 / scale * 0.9,
                )
            }
            None => (1600.0, 900.0),
        };

        let scale = (max_w / frame_w).min(max_h / frame_h).min(1.0);
        let _ = window.request_inner_size(LogicalSize::new(
            (frame_w * scale).round().max(1.0),
            (frame_h * scale).round().max(1.0),
        ));
    }

    fn draw(&mut self) -> Result<()> {
        let Some(window) = self.window.clone() else {
            return Ok(());
        };

        let size: PhysicalSize<u32> = window.inner_size();
        let Some(width) = NonZeroU32::new(size.width) else {
            return Ok(());
        };
        let Some(height) = NonZeroU32::new(size.height) else {
            return Ok(());
        };

        let overlay = self.build_overlay(width.get() as usize, height.get() as usize);
        let menu = if self.menu_open {
            Some(self.compute_menu_layout(width.get() as usize, height.get() as usize))
        } else {
            None
        };
        self.menu_rows = menu
            .as_ref()
            .map(|layout| layout.rows.clone())
            .unwrap_or_default();

        let Some(surface) = self.surface.as_mut() else {
            return Ok(());
        };
        surface
            .resize(width, height)
            .map_err(|e| anyhow!("resizing the window surface: {e:?}"))?;
        let mut destination = surface
            .buffer_mut()
            .map_err(|e| anyhow!("acquiring the window buffer: {e:?}"))?;

        if self.width == 0 || self.height == 0 {
            destination.fill(0);
        } else {
            scale_into(
                &self.buffer,
                self.width,
                self.height,
                &mut destination,
                width.get() as usize,
                height.get() as usize,
            );
        }

        if self.hud_visible {
            draw_overlay(
                &mut destination,
                width.get() as usize,
                height.get() as usize,
                &overlay,
            );
        }

        if let Some(menu) = &menu {
            draw_source_menu(
                &mut destination,
                width.get() as usize,
                height.get() as usize,
                &self.sources,
                self.menu_selected,
                menu,
            );
        }

        destination
            .present()
            .map_err(|e| anyhow!("presenting the window buffer: {e:?}"))
    }

    fn build_overlay(&self, width: usize, height: usize) -> Overlay {
        let scale = if width >= 1400 && height >= 800 {
            3
        } else if width >= 760 && height >= 430 {
            2
        } else {
            1
        };

        let source_name = if self.name.is_empty() {
            "Teleport Viewer".to_string()
        } else {
            self.name.clone()
        };

        let detail = if self.width > 0 {
            format!("{}x{}  JPEG  {:.1} fps", self.width, self.height, self.fps)
        } else if self.connected {
            "connected, waiting for video".to_string()
        } else {
            "no video yet".to_string()
        };

        let recent_frame = self
            .last_frame_at
            .map(|instant| instant.elapsed() < Duration::from_secs(3))
            .unwrap_or(false);

        let (state, state_color) = if self.connected && recent_frame {
            ("LIVE".to_string(), hud::GREEN)
        } else if self.connected {
            ("WAITING FOR VIDEO".to_string(), hud::AMBER)
        } else if self.status.is_some() {
            ("RECONNECTING".to_string(), hud::AMBER)
        } else {
            ("DISCONNECTED".to_string(), hud::AMBER)
        };

        let selected_version = self
            .sources
            .iter()
            .find(|source| source.stream_addr() == self.addr && source.name == self.name)
            .map(|source| source.version.clone())
            .filter(|version| !version.is_empty());
        let protocol = match selected_version {
            Some(version) => format!("OBS Teleport  v{version}  JPEG + PCM"),
            None => "OBS Teleport  JPEG + PCM".to_string(),
        };

        let dropped = self.dropped_frames + self.stats.dropped;
        let stats = format!(
            "{:.1} fps  drop {}  pkt {}  {:.1} MB",
            self.fps,
            dropped,
            self.stats.packets,
            self.stats.bytes as f64 / 1_000_000.0
        );

        let audio = if !self.audio_enabled {
            "audio: off".to_string()
        } else if let Some(info) = self.audio_info {
            format!(
                "audio {} Hz  {} ch  {}",
                info.rate,
                info.channels,
                audio_format_name(info.format)
            )
        } else {
            "audio: waiting".to_string()
        };

        let mut source_lines = Vec::new();
        for (index, source) in self.sources.iter().take(9).enumerate() {
            let selected = source.stream_addr() == self.addr && source.name == self.name;
            let marker = if selected { '>' } else { ' ' };
            let text = format!(
                "{}{} {}  {}:{}",
                index + 1,
                marker,
                source.name,
                source.address,
                source.port
            );
            source_lines.push((text, if selected { hud::GREEN } else { hud::WHITE }));
        }
        if self.sources.len() > 9 {
            source_lines.push((format!("   +{} more", self.sources.len() - 9), hud::GREY));
        }

        let center = if let Some(status) = &self.status {
            Some((status.clone(), hud::AMBER))
        } else if self.last_frame_at.is_none() {
            Some((
                if self.connected {
                    "WAITING FOR VIDEO".to_string()
                } else {
                    "CONNECTING...".to_string()
                },
                hud::WHITE,
            ))
        } else if self
            .last_frame_at
            .map(|instant| instant.elapsed() > Duration::from_secs(5))
            .unwrap_or(false)
        {
            Some(("SIGNAL LOST".to_string(), hud::RED))
        } else {
            None
        };

        Overlay {
            source: source_name,
            detail,
            state,
            state_color,
            protocol,
            stats,
            audio,
            source_lines,
            center,
            scale,
            help: if width < 700 {
                "1-9 src  M menu  Tab  F  H/? hud  Esc".to_string()
            } else {
                "1-9 source   M menu   Tab/Shift+Tab   F fullscreen   H/? hud   Esc quit"
                    .to_string()
            },
        }
    }

    fn title(&self) -> String {
        let state = if self.connected {
            "live"
        } else {
            "reconnecting…"
        };
        if self.width > 0 {
            format!(
                "Teleport Viewer — {} — {}x{} @ {:.1} fps — {state}",
                self.name, self.width, self.height, self.fps
            )
        } else {
            format!("Teleport Viewer — {} — {state}", self.name)
        }
    }

    fn fail(&mut self, event_loop: &ActiveEventLoop, err: anyhow::Error) {
        log::error!("{err:#}");
        self.fatal = Some(err);
        event_loop.exit();
    }

    fn pump(&mut self, event_loop: &ActiveEventLoop) {
        for _ in 0..512 {
            match self.rx.try_recv() {
                Ok(event) => self.handle_event(event),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    event_loop.exit();
                    return;
                }
            }
        }

        self.poll_discovery();

        if let Some(reader) = &self.reader {
            self.stats = reader.stats();
        }

        if let Err(err) = self.decode_pending() {
            self.fail(event_loop, err);
            return;
        }

        if self.need_first_size && self.width > 0 {
            self.need_first_size = false;
            self.size_window_to_video(event_loop);
        }

        if self.dirty {
            if let Some(window) = &self.window {
                window.request_redraw();
                self.dirty = false;
            }
        }

        if self.last_title.elapsed() >= Duration::from_millis(500) {
            if let Some(window) = &self.window {
                window.set_title(&self.title());
            }
            if self.hud_visible {
                self.dirty = true;
            }
            self.last_title = Instant::now();
        }
    }

    fn handle_key(&mut self, event_loop: &ActiveEventLoop, event: &KeyEvent) {
        if event.state != ElementState::Pressed || event.repeat {
            return;
        }

        if self.menu_open {
            match &event.logical_key {
                Key::Named(NamedKey::Escape) => self.close_source_menu(),
                Key::Named(NamedKey::ArrowUp) | Key::Named(NamedKey::PageUp) => self.menu_move(-1),
                Key::Named(NamedKey::ArrowDown) | Key::Named(NamedKey::PageDown) => {
                    self.menu_move(1)
                }
                Key::Named(NamedKey::Home) => {
                    self.menu_selected = 0;
                    self.dirty = true;
                }
                Key::Named(NamedKey::End) => {
                    self.menu_selected = self.sources.len().saturating_sub(1);
                    self.dirty = true;
                }
                Key::Named(NamedKey::Enter) => self.activate_menu_source(),
                Key::Character(text) if text.eq_ignore_ascii_case("m") => self.close_source_menu(),
                Key::Character(text) if text.as_str() == " " => self.activate_menu_source(),
                _ => {}
            }
            return;
        }

        match &event.logical_key {
            Key::Named(NamedKey::Escape) => {
                if self.fullscreen {
                    self.toggle_fullscreen();
                } else {
                    event_loop.exit();
                }
            }
            Key::Named(NamedKey::F11) => self.toggle_fullscreen(),
            Key::Named(NamedKey::Tab) => {
                if self.modifiers.shift_key() {
                    self.cycle_source(-1);
                } else {
                    self.cycle_source(1);
                }
            }
            Key::Named(NamedKey::ArrowRight) | Key::Named(NamedKey::PageDown) => {
                self.cycle_source(1)
            }
            Key::Named(NamedKey::ArrowLeft) | Key::Named(NamedKey::PageUp) => self.cycle_source(-1),
            Key::Character(text) => {
                let text = text.to_lowercase();
                match text.as_str() {
                    "f" => self.toggle_fullscreen(),
                    "h" | "?" => {
                        self.hud_visible = !self.hud_visible;
                        self.dirty = true;
                    }
                    "m" => self.open_source_menu(),
                    "q" => event_loop.exit(),
                    "]" => self.cycle_source(1),
                    "[" => self.cycle_source(-1),
                    "i" => {
                        log::info!(
                            "{} | {}x{} | fps {:.1} | drop {} | audio {}",
                            self.name,
                            self.width,
                            self.height,
                            self.fps,
                            self.dropped_frames + self.stats.dropped,
                            self.audio_info
                                .map(|info| format!(
                                    "{} Hz {} ch {}",
                                    info.rate,
                                    info.channels,
                                    audio_format_name(info.format)
                                ))
                                .unwrap_or_else(|| "off".to_string())
                        );
                    }
                    single
                        if single.len() == 1
                            && single.as_bytes()[0].is_ascii_digit()
                            && single.as_bytes()[0] != b'0' =>
                    {
                        self.select_source((single.as_bytes()[0] - b'1') as usize);
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }

    fn toggle_fullscreen(&mut self) {
        let Some(window) = &self.window else {
            return;
        };
        if self.fullscreen {
            window.set_fullscreen(None);
            self.fullscreen = false;
        } else {
            window.set_fullscreen(Some(Fullscreen::Borderless(None)));
            self.fullscreen = true;
        }
        self.dirty = true;
    }

    fn compute_menu_layout(&self, width: usize, height: usize) -> MenuLayout {
        let scale = if width >= 1400 && height >= 800 {
            3
        } else if width >= 760 && height >= 430 {
            2
        } else {
            1
        };
        let margin = 16 * scale;
        let padding = 10 * scale;
        let line_height = (hud::font::GLYPH_HEIGHT + 2) * scale;
        let row_height = line_height * 2 + 4 * scale;
        let header_height = line_height + padding;
        let footer_height = line_height + padding;

        let count = self.sources.len();
        let max_rows = ((height
            .saturating_sub(2 * margin + header_height + footer_height + 2 * padding))
            / row_height)
            .max(1);
        let visible_count = count.min(max_rows);
        let selected = self.menu_selected.min(count.saturating_sub(1));

        let mut start = 0;
        if visible_count > 0 && selected >= visible_count {
            start = selected + 1 - visible_count;
        }
        start = start.min(count.saturating_sub(visible_count));

        let title = if count == 0 {
            "Teleport sources".to_string()
        } else {
            format!("Teleport sources  {}/{}", selected + 1, count)
        };
        let footer = if count == 0 {
            "M/Esc close".to_string()
        } else {
            "Up/Down select   Enter watch   click row   M/Esc close".to_string()
        };

        let mut max_text = hud::text_width(&title, scale).max(hud::text_width(&footer, scale));
        for source in self.sources.iter().skip(start).take(visible_count) {
            max_text = max_text
                .max(hud::text_width(&format!("  {}", source.name), scale))
                .max(hud::text_width(&source_info_text(source), scale));
        }
        if count == 0 {
            max_text = max_text.max(hud::text_width("no sources discovered yet", scale));
        }

        let panel_width = (max_text + padding * 2)
            .min(width.saturating_sub(2 * margin))
            .max(scale * 80);
        let content_height = if visible_count == 0 {
            line_height + padding
        } else {
            visible_count * row_height
        };
        let panel_height = header_height + content_height + footer_height + padding;
        let x = width.saturating_sub(panel_width) / 2;
        let y = height.saturating_sub(panel_height) / 2;

        let mut rows = Vec::with_capacity(visible_count);
        for offset in 0..visible_count {
            rows.push(MenuRow {
                index: start + offset,
                x: x + padding,
                y: y + header_height + offset * row_height,
                width: panel_width.saturating_sub(2 * padding),
                height: row_height,
            });
        }

        MenuLayout {
            x,
            y,
            width: panel_width,
            height: panel_height,
            title,
            footer,
            scale,
            rows,
        }
    }
}

impl ApplicationHandler for App {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if let Err(err) = self.create_window(event_loop) {
            self.fail(event_loop, err);
        }
    }

    fn window_event(
        &mut self,
        event_loop: &ActiveEventLoop,
        _window_id: WindowId,
        event: WindowEvent,
    ) {
        match event {
            WindowEvent::CloseRequested => event_loop.exit(),
            WindowEvent::RedrawRequested => {
                if let Err(err) = self.draw() {
                    self.fail(event_loop, err);
                }
            }
            WindowEvent::KeyboardInput { event, .. } => {
                self.handle_key(event_loop, &event);
            }
            WindowEvent::ModifiersChanged(modifiers) => {
                self.modifiers = modifiers.state();
            }
            WindowEvent::CursorMoved { position, .. } => {
                self.cursor_position = Some(position);
                if self.menu_open {
                    if let Some(index) = self.menu_row_at(position) {
                        if self.menu_selected != index {
                            self.menu_selected = index;
                            self.dirty = true;
                        }
                    }
                }
            }
            WindowEvent::MouseInput {
                state: ElementState::Pressed,
                button: MouseButton::Left,
                ..
            } => {
                if self.menu_open {
                    if let Some(position) = self.cursor_position {
                        if let Some(index) = self.menu_row_at(position) {
                            self.menu_selected = index;
                            self.activate_menu_source();
                        }
                    }
                }
            }
            WindowEvent::Resized(size) => {
                if size.width > 0 && size.height > 0 {
                    self.dirty = true;
                    if let Some(window) = &self.window {
                        window.request_redraw();
                    }
                }
            }
            _ => {}
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        self.pump(event_loop);
        event_loop.set_control_flow(ControlFlow::WaitUntil(
            Instant::now() + Duration::from_millis(10),
        ));
    }
}

struct Overlay {
    source: String,
    detail: String,
    state: String,
    state_color: u32,
    protocol: String,
    stats: String,
    audio: String,
    source_lines: Vec<(String, u32)>,
    center: Option<(String, u32)>,
    help: String,
    scale: usize,
}

fn draw_overlay(dst: &mut [u32], width: usize, height: usize, overlay: &Overlay) {
    let scale = overlay.scale.max(1);
    let margin = 10 * scale;
    let padding = 6 * scale;
    let line_height = (hud::font::GLYPH_HEIGHT + 2) * scale;

    // Top-left information block.
    let lines = [
        (overlay.source.as_str(), hud::WHITE),
        (overlay.detail.as_str(), hud::GREY),
        (overlay.state.as_str(), overlay.state_color),
    ];
    let panel_width = lines
        .iter()
        .map(|(text, _)| hud::text_width(text, scale))
        .max()
        .unwrap_or(0)
        + padding * 2;
    let panel_height = lines.len() * line_height + padding * 2;
    hud::darken_rect(
        dst,
        width,
        height,
        margin,
        margin,
        panel_width.min(width),
        panel_height,
    );

    let mut y = margin + padding;
    for (text, color) in lines {
        hud::draw_text(dst, width, height, margin + padding, y, scale, text, color);
        y += line_height;
    }

    // Top-right protocol badge.
    let protocol_width = hud::text_width(&overlay.protocol, scale) + padding * 2;
    let protocol_x = width.saturating_sub(protocol_width + margin);
    let protocol_y = if protocol_x >= margin + panel_width + margin / 2 {
        margin
    } else {
        margin + panel_height + margin / 2
    };
    if protocol_y + line_height + padding * 2 <= height {
        hud::darken_rect(
            dst,
            width,
            height,
            protocol_x,
            protocol_y,
            protocol_width.min(width),
            line_height + padding * 2,
        );
        hud::draw_text(
            dst,
            width,
            height,
            protocol_x + padding,
            protocol_y + padding,
            scale,
            &overlay.protocol,
            hud::GREY,
        );
    }

    // Source selection list, below the protocol badge.
    if !overlay.source_lines.is_empty() {
        let source_width = overlay
            .source_lines
            .iter()
            .map(|(text, _)| hud::text_width(text, scale))
            .max()
            .unwrap_or(0)
            + padding * 2;
        let source_height = overlay.source_lines.len() * line_height + padding * 2;
        let source_x = width.saturating_sub(source_width + margin);
        let below_badge = protocol_y + line_height + padding * 2 + margin / 2;
        let source_y = if below_badge + source_height <= height {
            below_badge
        } else {
            margin + panel_height + margin / 2
        };

        if source_y + source_height <= height + margin {
            hud::darken_rect(
                dst,
                width,
                height,
                source_x,
                source_y,
                source_width.min(width),
                source_height,
            );
            let mut line_y = source_y + padding;
            for (text, color) in &overlay.source_lines {
                hud::draw_text(
                    dst,
                    width,
                    height,
                    source_x + padding,
                    line_y,
                    scale,
                    text,
                    *color,
                );
                line_y += line_height;
            }
        }
    }

    // Bottom-left key help.
    let help_width = hud::text_width(&overlay.help, scale) + padding * 2;
    let help_height = line_height + padding * 2;
    let help_y = height.saturating_sub(help_height + margin);
    hud::darken_rect(
        dst,
        width,
        height,
        margin,
        help_y,
        help_width.min(width),
        help_height,
    );
    hud::draw_text(
        dst,
        width,
        height,
        margin + padding,
        help_y + padding,
        scale,
        &overlay.help,
        hud::GREY,
    );

    // Bottom-right stream stats and audio status.
    let stats_width = hud::text_width(&overlay.stats, scale)
        .max(hud::text_width(&overlay.audio, scale))
        + padding * 2;
    let stats_height = line_height * 2 + padding * 2;
    let stats_x = width.saturating_sub(stats_width + margin);
    let help_right = margin + help_width.min(width);
    let stats_y = if stats_x >= help_right + margin / 2 {
        height.saturating_sub(stats_height + margin)
    } else {
        help_y.saturating_sub(stats_height + margin / 2)
    };
    hud::darken_rect(
        dst,
        width,
        height,
        stats_x,
        stats_y,
        stats_width.min(width),
        stats_height,
    );
    hud::draw_text(
        dst,
        width,
        height,
        stats_x + padding,
        stats_y + padding,
        scale,
        &overlay.stats,
        hud::WHITE,
    );
    hud::draw_text(
        dst,
        width,
        height,
        stats_x + padding,
        stats_y + padding + line_height,
        scale,
        &overlay.audio,
        hud::GREY,
    );

    // Centre status message.
    if let Some((text, color)) = &overlay.center {
        let center_scale = (scale + 1).max(2);
        let text_width = hud::text_width(text, center_scale);
        let text_height = hud::text_height(text, center_scale);
        let x = width.saturating_sub(text_width) / 2;
        let y = height.saturating_sub(text_height) / 2;
        hud::darken_rect(
            dst,
            width,
            height,
            x.saturating_sub(padding * 2),
            y.saturating_sub(padding * 2),
            text_width + padding * 4,
            text_height + padding * 4,
        );
        hud::draw_text(dst, width, height, x, y, center_scale, text, *color);
    }
}

fn source_info_text(source: &Announcement) -> String {
    let version = if source.version.is_empty() {
        String::new()
    } else {
        format!("  v{}", source.version)
    };
    let kind = if source.audio_and_video {
        "video+audio"
    } else {
        "video"
    };
    format!("  {}:{}  {}{}", source.address, source.port, kind, version)
}

fn draw_source_menu(
    dst: &mut [u32],
    width: usize,
    height: usize,
    sources: &[Announcement],
    selected: usize,
    layout: &MenuLayout,
) {
    let scale = layout.scale.max(1);
    let padding = 10 * scale;
    let line_height = (hud::font::GLYPH_HEIGHT + 2) * scale;

    // The menu needs to be readable over bright video, so use an opaque
    // background rather than the translucent HUD panels.
    fill_rect(
        dst,
        width,
        height,
        layout.x,
        layout.y,
        layout.width,
        layout.height,
        0x0008_0b10,
    );

    hud::draw_text(
        dst,
        width,
        height,
        layout.x + padding,
        layout.y + padding,
        scale,
        &layout.title,
        hud::WHITE,
    );

    if sources.is_empty() {
        hud::draw_text(
            dst,
            width,
            height,
            layout.x + padding,
            layout.y + padding + line_height * 2,
            scale,
            "no sources discovered yet",
            hud::GREY,
        );
    } else {
        for row in &layout.rows {
            let Some(source) = sources.get(row.index) else {
                continue;
            };
            let is_selected = row.index == selected;
            if is_selected {
                fill_rect(
                    dst,
                    width,
                    height,
                    row.x,
                    row.y,
                    row.width,
                    row.height,
                    0x0020_3a4a,
                );
            }

            let marker = if is_selected { '>' } else { ' ' };
            let name = format!("{} {}", marker, source.name);
            hud::draw_text(
                dst,
                width,
                height,
                row.x + padding / 2,
                row.y + scale * 2,
                scale,
                &name,
                if is_selected { hud::GREEN } else { hud::WHITE },
            );
            hud::draw_text(
                dst,
                width,
                height,
                row.x + padding / 2,
                row.y + scale * 2 + line_height,
                scale,
                &source_info_text(source),
                hud::GREY,
            );
        }
    }

    hud::draw_text(
        dst,
        width,
        height,
        layout.x + padding,
        layout.y + layout.height.saturating_sub(padding + line_height),
        scale,
        &layout.footer,
        hud::GREY,
    );
}

fn fill_rect(
    dst: &mut [u32],
    dst_width: usize,
    dst_height: usize,
    x: usize,
    y: usize,
    width: usize,
    height: usize,
    color: u32,
) {
    let x1 = (x + width).min(dst_width);
    let y1 = (y + height).min(dst_height);
    for row in y.min(dst_height)..y1 {
        for pixel in &mut dst[row * dst_width + x.min(dst_width)..row * dst_width + x1] {
            *pixel = color;
        }
    }
}

fn audio_format_name(format: AudioFormat) -> &'static str {
    match format {
        AudioFormat::Unknown => "unknown",
        AudioFormat::U8 => "u8",
        AudioFormat::U8Planar => "u8 plan",
        AudioFormat::S16 => "s16",
        AudioFormat::S16Planar => "s16 plan",
        AudioFormat::S32 => "s32",
        AudioFormat::S32Planar => "s32 plan",
        AudioFormat::F32 => "f32",
        AudioFormat::F32Planar => "f32 plan",
    }
}

/// Scale `src` into `dst`, preserving aspect ratio and centering the image.
fn scale_into(
    src: &[u32],
    src_width: usize,
    src_height: usize,
    dst: &mut [u32],
    dst_width: usize,
    dst_height: usize,
) {
    dst.fill(0);

    if src_width == 0
        || src_height == 0
        || dst_width == 0
        || dst_height == 0
        || src.len() < src_width * src_height
    {
        return;
    }

    let scale = (dst_width as f64 / src_width as f64).min(dst_height as f64 / src_height as f64);
    let scaled_width = ((src_width as f64 * scale).round() as usize).clamp(1, dst_width);
    let scaled_height = ((src_height as f64 * scale).round() as usize).clamp(1, dst_height);
    let offset_x = (dst_width - scaled_width) / 2;
    let offset_y = (dst_height - scaled_height) / 2;

    let mut x_map = Vec::with_capacity(scaled_width);
    for x in 0..scaled_width {
        let source_x = ((x as f64 + 0.5) * src_width as f64 / scaled_width as f64) as usize;
        x_map.push(source_x.min(src_width - 1));
    }

    for y in 0..scaled_height {
        let source_y = ((y as f64 + 0.5) * src_height as f64 / scaled_height as f64) as usize;
        let source_y = source_y.min(src_height - 1);
        let source_row = &src[source_y * src_width..(source_y + 1) * src_width];

        let row_start = (offset_y + y) * dst_width + offset_x;
        let destination_row = &mut dst[row_start..row_start + scaled_width];
        for (destination, &source_x) in destination_row.iter_mut().zip(&x_map) {
            *destination = source_row[source_x];
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{audio_format_name, scale_into};
    use crate::protocol::AudioFormat;

    #[test]
    fn keeps_aspect_ratio_and_letterboxes() {
        // 2x1 red/blue image scaled into 4x4 -> two rows in the middle.
        let src = [0x00ff_0000, 0x0000_00ff];
        let mut dst = [0xffff_ffffu32; 16];
        scale_into(&src, 2, 1, &mut dst, 4, 4);

        assert_eq!(dst[0], 0); // black bar
        assert_eq!(dst[4], 0x00ff_0000);
        assert_eq!(dst[5], 0x00ff_0000);
        assert_eq!(dst[6], 0x0000_00ff);
        assert_eq!(dst[12], 0); // black bar
    }

    #[test]
    fn handles_empty_input() {
        let mut dst = [1u32; 4];
        scale_into(&[], 0, 0, &mut dst, 2, 2);
        assert_eq!(dst, [0, 0, 0, 0]);
    }

    #[test]
    fn names_audio_formats() {
        assert_eq!(audio_format_name(AudioFormat::F32), "f32");
        assert_eq!(audio_format_name(AudioFormat::S16Planar), "s16 plan");
    }
}
