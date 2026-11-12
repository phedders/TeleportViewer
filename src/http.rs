//! A second, browser-based client: serves the incoming JPEG frames as an
//! MJPEG HTTP stream.
//!
//! This mode needs no window, GPU or display server at all. It is useful on
//! headless machines, over SSH, or when the desktop session (Wayland/X11) is
//! not the place you want the video to appear. Any browser can watch it:
//!
//! ```text
//! teleport-viewer --http 0.0.0.0:8080
//! # then open http://<host>:8080/
//! ```
//!
//! Audio is not forwarded in this mode. The server passes JPEG packets through
//! untouched, so it uses very little CPU compared to the native viewer.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};

use crate::decode::decode_jpeg;
use crate::protocol::Body;
use crate::transport::Event;

const MAX_REQUEST: usize = 8 * 1024;
const MJPEG_BOUNDARY: &str = "frame";

struct Shared {
    frame: Mutex<FrameState>,
    frame_ready: Condvar,
    connected: AtomicBool,
    clients: AtomicUsize,
    width: AtomicUsize,
    height: AtomicUsize,
    frames: AtomicU64,
    name: String,
}

#[derive(Default)]
struct FrameState {
    generation: u64,
    jpeg: Option<Arc<Vec<u8>>>,
}

impl Shared {
    fn new(name: String) -> Self {
        Self {
            frame: Mutex::new(FrameState::default()),
            frame_ready: Condvar::new(),
            connected: AtomicBool::new(false),
            clients: AtomicUsize::new(0),
            width: AtomicUsize::new(0),
            height: AtomicUsize::new(0),
            frames: AtomicU64::new(0),
            name,
        }
    }

    fn publish(&self, jpeg: Vec<u8>) {
        // Decode only until we know the resolution; the JPEG itself is passed
        // through to clients untouched.
        if self.width.load(Ordering::Relaxed) == 0 {
            if let Ok(frame) = decode_jpeg(&jpeg) {
                self.width.store(frame.width, Ordering::Relaxed);
                self.height.store(frame.height, Ordering::Relaxed);
            }
        }

        {
            let mut state = self.frame.lock().unwrap_or_else(|e| e.into_inner());
            state.generation = state.generation.wrapping_add(1);
            state.jpeg = Some(Arc::new(jpeg));
        }
        self.frames.fetch_add(1, Ordering::Relaxed);
        self.frame_ready.notify_all();
    }

    fn wait_for_frame(&self, after: u64) -> (u64, Arc<Vec<u8>>) {
        let mut state = self.frame.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if state.generation > after {
                if let Some(jpeg) = &state.jpeg {
                    return (state.generation, Arc::clone(jpeg));
                }
            }
            let (next, _) = self
                .frame_ready
                .wait_timeout(state, Duration::from_secs(1))
                .unwrap_or_else(|e| e.into_inner());
            state = next;
        }
    }

    fn latest(&self) -> Option<Arc<Vec<u8>>> {
        self.frame
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .jpeg
            .clone()
    }
}

/// Bind `addr` and serve the stream until the process exits.
pub fn serve(addr: SocketAddr, rx: Receiver<Event>, name: String) -> Result<()> {
    let listener =
        TcpListener::bind(addr).with_context(|| format!("binding HTTP server to {addr}"))?;
    serve_listener(listener, rx, name)
}

/// Serve on an already bound listener. Useful for tests and socket activation.
pub fn serve_listener(listener: TcpListener, rx: Receiver<Event>, name: String) -> Result<()> {
    let addr = listener
        .local_addr()
        .context("querying the HTTP listen address")?;
    let shared = Arc::new(Shared::new(name));

    {
        let shared = Arc::clone(&shared);
        thread::Builder::new()
            .name("teleport-http-pump".into())
            .spawn(move || pump(rx, shared))
            .context("spawning HTTP pump thread")?;
    }

    log::info!("serving MJPEG on http://{addr}/ (open it in a browser; Ctrl-C to stop)");
    if addr.ip().is_unspecified() {
        log::warn!(
            "HTTP server is bound to all interfaces and has no authentication; \
             only do this on a trusted network"
        );
    }

    for incoming in listener.incoming() {
        match incoming {
            Ok(stream) => {
                let shared = Arc::clone(&shared);
                thread::Builder::new()
                    .name("teleport-http-client".into())
                    .spawn(move || {
                        if let Err(err) = handle_client(stream, shared) {
                            log::debug!("HTTP client disconnected: {err:#}");
                        }
                    })
                    .ok();
            }
            Err(err) => log::warn!("HTTP accept failed: {err}"),
        }
    }

    Ok(())
}

fn pump(rx: Receiver<Event>, shared: Arc<Shared>) {
    let mut fps_started = Instant::now();
    let mut fps_frames = 0u64;

    loop {
        match rx.recv_timeout(Duration::from_secs(1)) {
            Ok(Event::Connected) => {
                shared.connected.store(true, Ordering::Relaxed);
                log::info!("sender connected");
            }
            Ok(Event::Disconnected { reason }) => {
                if shared.connected.swap(false, Ordering::Relaxed) {
                    log::warn!("sender disconnected: {reason}");
                }
            }
            Ok(Event::Packet(packet)) => {
                if let Body::Jpeg { data, .. } = packet.body {
                    shared.publish(data);
                    fps_frames += 1;
                }
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
        }

        let elapsed = fps_started.elapsed();
        if elapsed >= Duration::from_secs(5) {
            let fps = fps_frames as f32 / elapsed.as_secs_f32();
            fps_frames = 0;
            fps_started = Instant::now();
            log::info!(
                "serving {}x{} at {:.1} fps to {} browser client(s)",
                shared.width.load(Ordering::Relaxed),
                shared.height.load(Ordering::Relaxed),
                fps,
                shared.clients.load(Ordering::Relaxed)
            );
        }
    }
}

fn handle_client(mut stream: TcpStream, shared: Arc<Shared>) -> Result<()> {
    stream.set_read_timeout(Some(Duration::from_secs(5))).ok();
    stream.set_write_timeout(Some(Duration::from_secs(10))).ok();

    let request = read_request(&mut stream)?;
    let path = request
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .unwrap_or("/");
    let path = path.split('?').next().unwrap_or(path);

    match path {
        "/" | "/index.html" => serve_index(&mut stream, &shared),
        "/stream.mjpg" | "/stream" => serve_mjpeg(&mut stream, &shared),
        "/snapshot.jpg" => serve_snapshot(&mut stream, &shared),
        "/status" => serve_status(&mut stream, &shared),
        _ => serve_not_found(&mut stream),
    }
}

fn read_request(stream: &mut TcpStream) -> Result<String> {
    let mut buf = Vec::with_capacity(1024);
    let mut chunk = [0u8; 1024];

    loop {
        let n = stream.read(&mut chunk).context("reading HTTP request")?;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);

        if buf.windows(4).any(|w| w == b"\r\n\r\n") || buf.len() >= MAX_REQUEST {
            break;
        }
    }

    Ok(String::from_utf8_lossy(&buf).into_owned())
}

fn serve_index(stream: &mut TcpStream, shared: &Shared) -> Result<()> {
    let title = html_escape(&shared.name);
    let body = format!(
        r#"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>{title} — Teleport Viewer</title>
<style>
  html, body {{ margin: 0; height: 100%; background: #000; overflow: hidden; }}
  img {{ display: block; width: 100%; height: 100%; object-fit: contain; }}
</style>
</head>
<body>
<img src="/stream.mjpg" alt="OBS Teleport stream: {title}">
</body>
</html>
"#
    );

    send_response(
        stream,
        "200 OK",
        "text/html; charset=utf-8",
        body.as_bytes(),
    )
}

fn serve_mjpeg(stream: &mut TcpStream, shared: &Shared) -> Result<()> {
    let header = format!(
        "HTTP/1.1 200 OK\r\n\
         Content-Type: multipart/x-mixed-replace; boundary={MJPEG_BOUNDARY}\r\n\
         Cache-Control: no-store, no-cache, must-revalidate\r\n\
         Pragma: no-cache\r\n\
         Connection: close\r\n\
         \r\n"
    );
    stream
        .write_all(header.as_bytes())
        .context("writing MJPEG headers")?;
    stream.flush().ok();

    let _guard = ClientGuard::new(shared);
    let mut last_generation = 0;

    loop {
        let (generation, jpeg) = shared.wait_for_frame(last_generation);
        last_generation = generation;

        let part_header = format!(
            "--{MJPEG_BOUNDARY}\r\n\
             Content-Type: image/jpeg\r\n\
             Content-Length: {}\r\n\
             \r\n",
            jpeg.len()
        );

        stream
            .write_all(part_header.as_bytes())
            .and_then(|_| stream.write_all(&jpeg))
            .and_then(|_| stream.write_all(b"\r\n"))
            .and_then(|_| stream.flush())
            .context("writing MJPEG frame")?;
    }
}

fn serve_snapshot(stream: &mut TcpStream, shared: &Shared) -> Result<()> {
    match shared.latest() {
        Some(jpeg) => send_response(stream, "200 OK", "image/jpeg", &jpeg),
        None => send_response(
            stream,
            "503 Service Unavailable",
            "text/plain; charset=utf-8",
            b"no frame received yet\n",
        ),
    }
}

fn serve_status(stream: &mut TcpStream, shared: &Shared) -> Result<()> {
    let status = serde_json::json!({
        "name": shared.name,
        "connected": shared.connected.load(Ordering::Relaxed),
        "width": shared.width.load(Ordering::Relaxed),
        "height": shared.height.load(Ordering::Relaxed),
        "frames": shared.frames.load(Ordering::Relaxed),
        "clients": shared.clients.load(Ordering::Relaxed),
    });
    send_response(
        stream,
        "200 OK",
        "application/json",
        status.to_string().as_bytes(),
    )
}

fn serve_not_found(stream: &mut TcpStream) -> Result<()> {
    send_response(
        stream,
        "404 Not Found",
        "text/plain; charset=utf-8",
        b"not found\n",
    )
}

fn send_response(
    stream: &mut TcpStream,
    status: &str,
    content_type: &str,
    body: &[u8],
) -> Result<()> {
    let header = format!(
        "HTTP/1.1 {status}\r\n\
         Content-Type: {content_type}\r\n\
         Content-Length: {}\r\n\
         Cache-Control: no-store\r\n\
         Connection: close\r\n\
         \r\n",
        body.len()
    );

    stream
        .write_all(header.as_bytes())
        .and_then(|_| stream.write_all(body))
        .and_then(|_| stream.flush())
        .context("writing HTTP response")
}

struct ClientGuard<'a> {
    shared: &'a Shared,
}

impl<'a> ClientGuard<'a> {
    fn new(shared: &'a Shared) -> Self {
        let count = shared.clients.fetch_add(1, Ordering::Relaxed) + 1;
        log::info!("browser client connected ({count} active)");
        Self { shared }
    }
}

impl Drop for ClientGuard<'_> {
    fn drop(&mut self) {
        let count = self.shared.clients.fetch_sub(1, Ordering::Relaxed) - 1;
        log::info!("browser client disconnected ({count} active)");
    }
}

fn html_escape(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for c in input.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(c),
        }
    }
    out
}
