//! Native windowed client.
//!
//! Uses winit for windowing (native Wayland *and* X11 backends, selected
//! automatically at runtime) and softbuffer for a simple CPU framebuffer.
//! Frames are scaled with nearest-neighbour into the window, preserving the
//! aspect ratio with black bars.

use std::net::SocketAddr;
use std::num::NonZeroU32;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{anyhow, Context, Result};
use winit::application::ApplicationHandler;
use winit::dpi::{LogicalSize, PhysicalSize};
use winit::event::{ElementState, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::keyboard::{Key, NamedKey};
use winit::window::{Window, WindowId};

use crate::audio::AudioPlayer;
use crate::decode::decode_jpeg;
use crate::protocol::{Body, Packet};
use crate::transport::{spawn_reader, Event};

type WindowHandle = Arc<Window>;
type Surface = softbuffer::Surface<WindowHandle, WindowHandle>;

/// Open the native viewer and run until the window is closed.
pub fn run_viewer(name: String, addr: SocketAddr, enable_audio: bool) -> Result<()> {
    let (tx, rx) = mpsc::sync_channel(256);
    spawn_reader(addr, name.clone(), tx);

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
    let mut app = App::new(rx, audio, name);
    event_loop
        .run_app(&mut app)
        .context("running the window event loop")?;

    if let Some(err) = app.fatal {
        return Err(err);
    }

    Ok(())
}

struct App {
    rx: Receiver<Event>,
    audio: Option<AudioPlayer>,
    name: String,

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
    frames: u64,
    fps: f32,
    fps_started: Instant,
    last_title: Instant,
    last_decode_error: Option<Instant>,

    fatal: Option<anyhow::Error>,
}

impl App {
    fn new(rx: Receiver<Event>, audio: Option<AudioPlayer>, name: String) -> Self {
        Self {
            rx,
            audio,
            name,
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
            frames: 0,
            fps: 0.0,
            fps_started: Instant::now(),
            last_title: Instant::now() - Duration::from_secs(1),
            last_decode_error: None,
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

        log::info!("window created; waiting for a video frame");
        self.window = Some(window);
        self.surface = Some(surface);
        self._context = Some(context);
        Ok(())
    }

    fn handle_event(&mut self, event: Event) {
        match event {
            Event::Connected => {
                self.connected = true;
                self.last_title = Instant::now() - Duration::from_secs(1);
            }
            Event::Disconnected { reason } => {
                if self.connected {
                    log::warn!("disconnected: {reason}");
                }
                self.connected = false;
                self.last_title = Instant::now() - Duration::from_secs(1);
            }
            Event::Packet(packet) => self.handle_packet(packet),
        }
    }

    fn handle_packet(&mut self, packet: Packet) {
        match packet.body {
            Body::Jpeg { data, .. } => {
                // Keep only the newest frame, so a slow decoder drops frames
                // instead of accumulating latency.
                self.pending_jpeg = Some(data);
            }
            Body::Wave { wave_header, data } => {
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
        let (Some(window), Some(surface)) = (self.window.as_ref(), self.surface.as_mut()) else {
            return Ok(());
        };

        let size: PhysicalSize<u32> = window.inner_size();
        let Some(width) = NonZeroU32::new(size.width) else {
            return Ok(());
        };
        let Some(height) = NonZeroU32::new(size.height) else {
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

        destination
            .present()
            .map_err(|e| anyhow!("presenting the window buffer: {e:?}"))
    }

    fn title(&self) -> String {
        let state = if self.connected {
            "live"
        } else {
            "reconnecting…"
        };
        format!(
            "Teleport Viewer — {} — {}x{} @ {:.1} fps — {state}",
            self.name, self.width, self.height, self.fps
        )
    }

    fn fail(&mut self, event_loop: &ActiveEventLoop, err: anyhow::Error) {
        log::error!("{err:#}");
        self.fatal = Some(err);
        event_loop.exit();
    }

    fn pump(&mut self, event_loop: &ActiveEventLoop) {
        for _ in 0..256 {
            match self.rx.try_recv() {
                Ok(event) => self.handle_event(event),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    event_loop.exit();
                    return;
                }
            }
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
            self.last_title = Instant::now();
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
                if event.state == ElementState::Pressed && !event.repeat {
                    let quit = matches!(event.logical_key, Key::Named(NamedKey::Escape))
                        || matches!(
                            &event.logical_key,
                            Key::Character(text) if text.eq_ignore_ascii_case("q")
                        );
                    if quit {
                        event_loop.exit();
                    }
                }
            }
            WindowEvent::Resized(size) => {
                if size.width > 0 && size.height > 0 && self.width > 0 {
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
    use super::scale_into;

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
}
