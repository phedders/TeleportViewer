//! TCP stream receiver.
//!
//! The protocol has no handshake: a client connects to the sender's TCP port
//! and immediately receives packets until the connection is closed. This
//! module runs in a background thread, reconnects with a small delay, and
//! forwards packets to the UI thread through a bounded channel.

use std::io::{BufReader, ErrorKind};
use std::net::{SocketAddr, TcpStream};
use std::sync::mpsc::{SyncSender, TrySendError};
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

const CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
const RETRY_DELAY: Duration = Duration::from_millis(500);
const READ_BUFFER: usize = 256 * 1024;
const ERROR_REPORT_INTERVAL: Duration = Duration::from_secs(5);

/// Start the receiver thread.
///
/// The thread keeps running until the process exits. `tx` is bounded, so a
/// slow UI drops packets instead of growing memory without bound.
pub fn spawn_reader(addr: SocketAddr, name: String, tx: SyncSender<Event>) -> JoinHandle<()> {
    thread::Builder::new()
        .name("teleport-reader".into())
        .spawn(move || run(addr, name, tx))
        .expect("failed to spawn receiver thread")
}

fn run(addr: SocketAddr, name: String, tx: SyncSender<Event>) {
    let mut last_error_report = Instant::now() - ERROR_REPORT_INTERVAL;
    let mut dropped: u64 = 0;

    loop {
        match TcpStream::connect_timeout(&addr, CONNECT_TIMEOUT) {
            Ok(stream) => {
                if let Err(e) = stream.set_nodelay(true) {
                    log::debug!("could not set TCP_NODELAY: {e}");
                }
                log::info!("connected to {name} at {addr}");
                let _ = tx.try_send(Event::Connected);

                if let Err(reason) = receive_stream(stream, &tx, &mut dropped) {
                    log::info!("connection to {addr} ended: {reason}");
                    let _ = tx.try_send(Event::Disconnected { reason });
                }
            }
            Err(e) => {
                let now = Instant::now();
                if now.duration_since(last_error_report) >= ERROR_REPORT_INTERVAL {
                    log::debug!("connect to {addr} failed: {e}");
                    let _ = tx.try_send(Event::Disconnected {
                        reason: format!("connect: {e}"),
                    });
                    last_error_report = now;
                }
            }
        }

        if dropped > 0 {
            log::warn!("dropped {dropped} packets because the UI could not keep up");
            dropped = 0;
        }

        thread::sleep(RETRY_DELAY);
    }
}

fn receive_stream(
    stream: TcpStream,
    tx: &SyncSender<Event>,
    dropped: &mut u64,
) -> Result<(), String> {
    let mut reader = BufReader::with_capacity(READ_BUFFER, stream);
    let mut packets: u64 = 0;

    loop {
        match read_packet(&mut reader) {
            Ok(Some(packet)) => {
                packets += 1;
                match tx.try_send(Event::Packet(packet)) {
                    Ok(()) => {}
                    Err(TrySendError::Full(_)) => *dropped += 1,
                    Err(TrySendError::Disconnected(_)) => {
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
