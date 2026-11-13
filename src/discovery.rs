//! Peer discovery for OBS Teleport.
//!
//! Senders announce themselves every second as a JSON datagram on the
//! multicast group `239.255.255.250:9999` (the SSDP group). There is one
//! datagram per network interface; the source address of the datagram is the
//! sender's address. This module joins the group and collects announcements.
//!
//! The JSON payload looks like:
//!
//! ```json
//! { "Name": "studio-pc", "Port": 9998, "AudioAndVideo": true, "Version": "1.0" }
//! ```

use std::collections::BTreeMap;
use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use serde::Deserialize;
use socket2::{Domain, Protocol, Socket, Type};

/// Multicast group used by peerdiscovery, the library obs-teleport uses.
pub const DISCOVERY_GROUP: Ipv4Addr = Ipv4Addr::new(239, 255, 255, 250);
/// UDP port used for announcements.
pub const DISCOVERY_PORT: u16 = 9999;

/// A discovered sender.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Announcement {
    pub name: String,
    pub address: Ipv4Addr,
    pub port: u16,
    pub audio_and_video: bool,
    pub version: String,
    pub last_seen: Instant,
}

impl Announcement {
    /// TCP address to connect to.
    pub fn stream_addr(&self) -> SocketAddr {
        SocketAddr::V4(SocketAddrV4::new(self.address, self.port))
    }
}

#[derive(Debug, Deserialize)]
struct RawAnnouncement {
    #[serde(rename = "Name", default)]
    name: String,
    #[serde(rename = "Port", default)]
    port: u16,
    #[serde(rename = "AudioAndVideo", default)]
    audio_and_video: bool,
    #[serde(rename = "Version", default)]
    version: String,
}

fn parse_announcement(payload: &[u8], address: Ipv4Addr) -> Option<Announcement> {
    let raw: RawAnnouncement = serde_json::from_slice(payload).ok()?;
    if raw.port == 0 {
        return None;
    }

    Some(Announcement {
        name: if raw.name.is_empty() {
            address.to_string()
        } else {
            raw.name
        },
        address,
        port: raw.port,
        audio_and_video: raw.audio_and_video,
        version: raw.version,
        last_seen: Instant::now(),
    })
}

fn bind_socket() -> Result<UdpSocket> {
    let socket = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))
        .context("creating discovery socket")?;

    // OBS may already be listening for announcements on the same machine.
    socket
        .set_reuse_address(true)
        .context("setting SO_REUSEADDR")?;
    #[cfg(all(unix, not(any(target_os = "solaris", target_os = "illumos"))))]
    socket
        .set_reuse_port(true)
        .context("setting SO_REUSEPORT")?;

    socket
        .bind(&SocketAddr::from(([0, 0, 0, 0], DISCOVERY_PORT)).into())
        .with_context(|| format!("binding UDP port {DISCOVERY_PORT}"))?;

    // Join the group on every IPv4 interface. Multicast needs to be joined
    // per interface: the default route alone is not enough on multi-homed
    // machines (e.g. wired + Wi-Fi).
    let mut joined = 0;
    for iface in if_addrs::get_if_addrs().unwrap_or_default() {
        let if_addrs::IfAddr::V4(v4) = iface.addr else {
            continue;
        };
        match socket.join_multicast_v4(&DISCOVERY_GROUP, &v4.ip) {
            Ok(()) => {
                log::debug!("joined {DISCOVERY_GROUP} on {} ({})", iface.name, v4.ip);
                joined += 1;
            }
            Err(e) => log::debug!(
                "could not join {DISCOVERY_GROUP} on {} ({}): {e}",
                iface.name,
                v4.ip
            ),
        }
    }

    if joined == 0 {
        log::warn!("could not join multicast group on any interface; discovery may not work");
    }

    Ok(socket.into())
}

/// Listen for announcements for `duration` and return everything found.
///
/// A sender repeats its announcement once per second, so one or two seconds is
/// usually enough on a healthy LAN.
pub fn discover_for(duration: Duration) -> Result<Vec<Announcement>> {
    let socket = bind_socket()?;
    socket
        .set_read_timeout(Some(Duration::from_millis(250)))
        .ok();

    let deadline = Instant::now() + duration;
    let mut found: BTreeMap<(String, Ipv4Addr, u16), Announcement> = BTreeMap::new();
    let mut buf = [0u8; 2048];

    log::info!(
        "listening for Teleport announcements on {DISCOVERY_GROUP}:{DISCOVERY_PORT} for {:.1}s",
        duration.as_secs_f64()
    );

    while Instant::now() < deadline {
        match socket.recv_from(&mut buf) {
            Ok((len, src)) => {
                let IpAddr::V4(address) = src.ip() else {
                    continue;
                };
                let Some(announcement) = parse_announcement(&buf[..len], address) else {
                    continue;
                };
                log::debug!(
                    "announcement from {} ({}:{})",
                    announcement.name,
                    announcement.address,
                    announcement.port
                );
                found.insert(
                    (
                        announcement.name.clone(),
                        announcement.address,
                        announcement.port,
                    ),
                    announcement,
                );
            }
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) =>
            {
                // Poll again until the deadline.
            }
            Err(e) => {
                log::debug!("discovery receive error: {e}");
            }
        }
    }

    let subnets = local_subnets();
    Ok(dedupe_sources(found.into_values().collect(), &subnets))
}

fn local_subnets() -> Vec<(u32, u32)> {
    if_addrs::get_if_addrs()
        .unwrap_or_default()
        .into_iter()
        .filter_map(|iface| match iface.addr {
            if_addrs::IfAddr::V4(v4) => {
                let mask = u32::from(v4.netmask);
                Some((u32::from(v4.ip) & mask, mask))
            }
            if_addrs::IfAddr::V6(_) => None,
        })
        .collect()
}

fn in_local_subnet(address: Ipv4Addr, subnets: &[(u32, u32)]) -> bool {
    let address = u32::from(address);
    subnets
        .iter()
        .any(|(network, mask)| address & mask == *network)
}

/// OBS Teleport announces once per network interface. Collapse those duplicate
/// announcements into one logical source, preferring an address on a directly
/// connected subnet (the one a local client can actually reach).
fn dedupe_sources(sources: Vec<Announcement>, subnets: &[(u32, u32)]) -> Vec<Announcement> {
    let mut groups: BTreeMap<(String, u16), Vec<Announcement>> = BTreeMap::new();
    for source in sources {
        groups
            .entry((source.name.to_lowercase(), source.port))
            .or_default()
            .push(source);
    }

    let mut result: Vec<Announcement> = groups
        .into_values()
        .filter_map(|mut candidates| {
            candidates.sort_by_key(|source| {
                (
                    if in_local_subnet(source.address, subnets) {
                        0
                    } else {
                        1
                    },
                    u32::from(source.address),
                )
            });
            candidates.into_iter().next()
        })
        .collect();

    result.sort_by(|a, b| {
        a.name
            .to_lowercase()
            .cmp(&b.name.to_lowercase())
            .then_with(|| a.address.cmp(&b.address))
            .then_with(|| a.port.cmp(&b.port))
    });
    result
}

/// Background discovery used by the windowed viewer.
///
/// Sends a fresh, sorted source list about twice per second. Sources expire
/// after five seconds without an announcement. Dropping the handle stops it.
pub struct DiscoveryHandle {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Drop for DiscoveryHandle {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

const LIVE_EXPIRY: Duration = Duration::from_secs(5);
const PUBLISH_INTERVAL: Duration = Duration::from_millis(500);

/// Start a discovery thread that publishes source updates on `tx`.
pub fn spawn(tx: Sender<Vec<Announcement>>) -> Result<DiscoveryHandle> {
    let socket = bind_socket()?;
    socket
        .set_read_timeout(Some(Duration::from_millis(250)))
        .ok();

    let stop = Arc::new(AtomicBool::new(false));
    let thread = {
        let stop = Arc::clone(&stop);
        thread::Builder::new()
            .name("teleport-discovery".into())
            .spawn(move || discovery_loop(socket, tx, stop))
            .context("spawning discovery thread")?
    };

    Ok(DiscoveryHandle {
        stop,
        thread: Some(thread),
    })
}

fn discovery_loop(socket: UdpSocket, tx: Sender<Vec<Announcement>>, stop: Arc<AtomicBool>) {
    let mut found: BTreeMap<(String, Ipv4Addr, u16), Announcement> = BTreeMap::new();
    let mut buf = [0u8; 2048];
    let mut last_publish = Instant::now() - PUBLISH_INTERVAL;
    let subnets = local_subnets();

    while !stop.load(Ordering::Relaxed) {
        match socket.recv_from(&mut buf) {
            Ok((len, src)) => {
                let IpAddr::V4(address) = src.ip() else {
                    continue;
                };
                let Some(announcement) = parse_announcement(&buf[..len], address) else {
                    continue;
                };
                found.insert(
                    (
                        announcement.name.to_lowercase(),
                        announcement.address,
                        announcement.port,
                    ),
                    announcement,
                );
            }
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) => {}
            Err(e) => log::debug!("discovery receive error: {e}"),
        }

        let now = Instant::now();
        found.retain(|_, announcement| now.duration_since(announcement.last_seen) <= LIVE_EXPIRY);

        if last_publish.elapsed() >= PUBLISH_INTERVAL {
            last_publish = now;
            let sources = dedupe_sources(found.values().cloned().collect(), &subnets);
            if tx.send(sources).is_err() {
                break;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_real_payload() {
        let payload = br#"{"Name":"studio","Port":9998,"AudioAndVideo":true,"Version":"1.0.0"}"#;
        let a = parse_announcement(payload, Ipv4Addr::new(192, 168, 1, 10)).unwrap();
        assert_eq!(a.name, "studio");
        assert_eq!(a.port, 9998);
        assert!(a.audio_and_video);
        assert_eq!(a.version, "1.0.0");
        assert_eq!(a.stream_addr().to_string(), "192.168.1.10:9998");
    }

    #[test]
    fn rejects_payloads_without_port() {
        let payload = br#"{"Name":"studio"}"#;
        assert!(parse_announcement(payload, Ipv4Addr::LOCALHOST).is_none());
    }

    #[test]
    fn rejects_garbage() {
        assert!(parse_announcement(b"not json", Ipv4Addr::LOCALHOST).is_none());
    }

    fn source(name: &str, address: Ipv4Addr, port: u16) -> Announcement {
        Announcement {
            name: name.to_string(),
            address,
            port,
            audio_and_video: true,
            version: "test".to_string(),
            last_seen: Instant::now(),
        }
    }

    #[test]
    fn dedupes_interfaces_and_prefers_local_subnet() {
        let local = vec![(
            u32::from(Ipv4Addr::new(192, 168, 1, 0)),
            u32::from(Ipv4Addr::new(255, 255, 255, 0)),
        )];
        let sources = vec![
            source("studio", Ipv4Addr::new(10, 0, 0, 5), 9998),
            source("studio", Ipv4Addr::new(192, 168, 1, 20), 9998),
            source("other", Ipv4Addr::new(172, 16, 0, 2), 9998),
        ];

        let deduped = dedupe_sources(sources, &local);
        assert_eq!(deduped.len(), 2);
        let studio = deduped.iter().find(|s| s.name == "studio").unwrap();
        assert_eq!(studio.address, Ipv4Addr::new(192, 168, 1, 20));
    }
}
