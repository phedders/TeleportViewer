//! TCP stream receiver.
//!
//! The protocol has no handshake: a client connects to the sender's TCP port
//! and immediately receives packets until the connection is closed. This
//! module runs in a background thread, reconnects with a small delay, and
//! forwards packets to the UI thread through a bounded channel.

use std::io::{BufReader, ErrorKind};
use std::net::{Shutdown, SocketAddr, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{SyncSender, TrySendError};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::protocol::{read_packet, Packet};

/// Events produced by the receiver thread.
#[derive(Debug)]
pub enum Event {
    /// A TCP connection was established (or re-established).
    Connected,
    /// The connection was lost. The thread keeps retrying.
    Disconnected { reason: String },
    /// A complete packet arrived.
    Packet(Packet),
}

#[derive(Default)]
struct ReaderStats {
    packets: AtomicU64,
    bytes: AtomicU64,
    dropped: AtomicU64,
}

/// Snapshot of receiver counters for the HUD.
#[derive(Debug, Clone, Copy, Default)]
pub struct StatsSnapshot {
    pub packets: u64,
    pub bytes: u64,
    pub dropped: u64,
}

/// A running receiver. Dropping the handle stops the thread.
pub struct ReaderHandle {
    stop: Arc<AtomicBool>,
    socket: Arc<Mutex<Option<TcpStream>>>,
    stats: Arc<ReaderStats>,
    thread: Option<JoinHandle<()>>,
}

impl ReaderHandle {
    pub fn stats(&self) -> StatsSnapshot {
        StatsSnapshot {
            packets: self.stats.packets.load(Ordering::Relaxed),
            bytes: self.stats.bytes.load(Ordering::Relaxed),
            dropped: self.stats.dropped.load(Ordering::Relaxed),
        }
    }

    /// Stop the receiver and wait for the thread to exit.
    pub fn stop(mut self) {
        self.join();
    }

    fn signal_stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(socket) = self
            .socket
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
        {
            let _ = socket.shutdown(Shutdown::Both);
        }
    }

    fn join(&mut self) {
        self.signal_stop();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Drop for ReaderHandle {
    fn drop(&mut self) {
        self.join();
    }
}

const CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
const RETRY_DELAY: Duration = Duration::from_millis(500);
const READ_BUFFER: usize = 256 * 1024;
const ERROR_REPORT_INTERVAL: Duration = Duration::from_secs(5);

/// Start the receiver thread.
///
/// The thread keeps running until the handle is dropped/stopped or the viewer
/// channel is closed. `tx` is bounded, so a slow UI drops packets instead of
/// growing memory without bound.
pub fn spawn_reader(addr: SocketAddr, name: String, tx: SyncSender<Event>) -> ReaderHandle {
    let stop = Arc::new(AtomicBool::new(false));
    let socket = Arc::new(Mutex::new(None));
    let stats = Arc::new(ReaderStats::default());

    let thread = {
        let stop = Arc::clone(&stop);
        let socket = Arc::clone(&socket);
        let stats = Arc::clone(&stats);
        thread::Builder::new()
            .name("teleport-reader".into())
            .spawn(move || run(addr, name, tx, stop, socket, stats))
            .expect("failed to spawn receiver thread")
    };

    ReaderHandle {
        stop,
        socket,
        stats,
        thread: Some(thread),
    }
}

fn run(
    addr: SocketAddr,
    name: String,
    tx: SyncSender<Event>,
    stop: Arc<AtomicBool>,
    socket_slot: Arc<Mutex<Option<TcpStream>>>,
    stats: Arc<ReaderStats>,
) {
    let mut last_error_report = Instant::now() - ERROR_REPORT_INTERVAL;

    while !stop.load(Ordering::Relaxed) {
        match TcpStream::connect_timeout(&addr, CONNECT_TIMEOUT) {
            Ok(stream) => {
                if stop.load(Ordering::Relaxed) {
                    break;
                }
                if let Err(e) = stream.set_nodelay(true) {
                    log::debug!("could not set TCP_NODELAY: {e}");
                }
                if let Ok(handle) = stream.try_clone() {
                    *socket_slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(handle);
                }

                log::info!("connected to {name} at {addr}");
                if tx.try_send(Event::Connected).is_err() {
                    stop.store(true, Ordering::Relaxed);
                    break;
                }

                if let Err(reason) = receive_stream(stream, &tx, &stop, &stats) {
                    if !stop.load(Ordering::Relaxed) {
                        log::info!("connection to {addr} ended: {reason}");
                        let _ = tx.try_send(Event::Disconnected { reason });
                    }
                }

                *socket_slot.lock().unwrap_or_else(|e| e.into_inner()) = None;
            }
            Err(e) => {
                if stop.load(Ordering::Relaxed) {
                    break;
                }
                let now = Instant::now();
                if now.duration_since(last_error_report) >= ERROR_REPORT_INTERVAL {
                    log::debug!("connect to {addr} failed: {e}");
                    if tx
                        .try_send(Event::Disconnected {
                            reason: format!("connect: {e}"),
                        })
                        .is_err()
                    {
                        stop.store(true, Ordering::Relaxed);
                        break;
                    }
                    last_error_report = now;
                }
            }
        }

        // Check the stop flag regularly instead of sleeping in one chunk.
        for _ in 0..10 {
            if stop.load(Ordering::Relaxed) {
                break;
            }
            thread::sleep(RETRY_DELAY / 10);
        }
    }
}

fn receive_stream(
    stream: TcpStream,
    tx: &SyncSender<Event>,
    stop: &AtomicBool,
    stats: &ReaderStats,
) -> Result<(), String> {
    let mut reader = BufReader::with_capacity(READ_BUFFER, stream);
    let mut packets: u64 = 0;

    loop {
        if stop.load(Ordering::Relaxed) {
            return Ok(());
        }

        match read_packet(&mut reader) {
            Ok(Some(packet)) => {
                packets += 1;
                stats.packets.fetch_add(1, Ordering::Relaxed);
                stats
                    .bytes
                    .fetch_add(packet.body.data().len() as u64 + 16, Ordering::Relaxed);

                match tx.try_send(Event::Packet(packet)) {
                    Ok(()) => {}
                    Err(TrySendError::Full(_)) => {
                        stats.dropped.fetch_add(1, Ordering::Relaxed);
                    }
                    Err(TrySendError::Disconnected(_)) => {
                        stop.store(true, Ordering::Relaxed);
                        return Err("viewer shut down".into());
                    }
                }
            }
            Ok(None) => {
                log::debug!("sender closed the stream after {packets} packets");
                return Ok(());
            }
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(e) if e.kind() == ErrorKind::UnexpectedEof => {
                return Err("sender closed the stream mid-packet".into());
            }
            Err(e) => return Err(e.to_string()),
        }
    }
}
