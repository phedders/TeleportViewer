use std::net::{SocketAddr, ToSocketAddrs};
use std::sync::mpsc;
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use clap::Parser;

use teleport_viewer::discovery::{discover_for, Announcement};
use teleport_viewer::http;
use teleport_viewer::transport::spawn_reader;
use teleport_viewer::window;

/// A standalone viewer for OBS Teleport streams (audio + video).
///
/// By default it searches the LAN for OBS Teleport senders using the same
/// multicast announcements the OBS plugin uses, then opens the first (or the
/// one selected with --stream) in a window. Use --connect to bypass discovery.
///
/// The native window uses winit and works with both Wayland and X11. Pass
/// --http to watch in a browser instead (also works headless).
#[derive(Debug, Parser)]
#[command(name = "teleport-viewer", version, about)]
struct Args {
    /// Connect directly to host:port instead of discovering a sender.
    #[arg(short = 'c', long, value_name = "HOST:PORT")]
    connect: Option<String>,

    /// List discovered streams and exit.
    #[arg(short = 'l', long)]
    list: bool,

    /// Only use discovered streams whose name contains this text.
    #[arg(long, value_name = "NAME")]
    stream: Option<String>,

    /// Seconds to wait for discovery announcements.
    #[arg(long, default_value_t = 5, value_name = "SECONDS")]
    timeout: u64,

    /// Do not play audio (useful on headless or silent machines).
    #[arg(long)]
    no_audio: bool,

    /// Show the HUD at startup (toggle with H or ?).
    #[arg(long)]
    hud: bool,

    /// Serve the stream as MJPEG over HTTP instead of opening a window.
    ///
    /// The optional value is the listen address (default 127.0.0.1:8080).
    #[arg(
        long,
        value_name = "ADDR:PORT",
        num_args = 0..=1,
        default_missing_value = "127.0.0.1:8080"
    )]
    http: Option<String>,

    /// Increase log verbosity (-v for debug, -vv for trace).
    #[arg(short = 'v', long, action = clap::ArgAction::Count)]
    verbose: u8,
}

fn main() {
    let args = Args::parse();

    let level = match args.verbose {
        0 => "info",
        1 => "debug",
        _ => "trace",
    };
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or(level))
        .format_timestamp_millis()
        .init();

    if let Err(err) = run(args) {
        log::error!("{err:#}");
        std::process::exit(1);
    }
}

fn run(args: Args) -> Result<()> {
    if args.list {
        let found = discover_for(Duration::from_secs(args.timeout))?;
        let found = filter_streams(found, args.stream.as_deref());
        print_streams(&found);
        return Ok(());
    }

    let target = resolve_target(&args)?;

    if let Some(http_addr) = &args.http {
        let addr = resolve_addr(http_addr)?;
        let (tx, rx) = mpsc::sync_channel(256);
        let _reader = spawn_reader(target.addr, target.name.clone(), tx);

        if !args.no_audio {
            log::info!("audio is not forwarded in HTTP mode");
        }

        return http::serve(addr, rx, target.name);
    }

    window::run_viewer(target.name, target.addr, !args.no_audio, args.hud)
}

struct Target {
    name: String,
    addr: SocketAddr,
}

fn resolve_target(args: &Args) -> Result<Target> {
    match &args.connect {
        Some(connect) => {
            let addr = resolve_addr(connect)?;
            log::info!("connecting directly to {addr}");
            Ok(Target {
                name: connect.clone(),
                addr,
            })
        }
        None => {
            let found = discover_for(Duration::from_secs(args.timeout))?;
            let mut found = filter_streams(found, args.stream.as_deref());
            found.sort_by(|a, b| a.name.cmp(&b.name));

            if found.is_empty() {
                bail!(
                    "no Teleport streams found. Make sure the sender has Teleport enabled, \
                     both machines are on the same LAN, multicast is allowed by the firewall, \
                     or pass --connect HOST:PORT."
                );
            }

            if found.len() > 1 {
                log::info!(
                    "found {} streams; using {} (use --stream to choose another)",
                    found.len(),
                    found[0].name
                );
            }

            let chosen = found.remove(0);
            let addr = chosen.stream_addr();
            log::info!("using stream {} at {}", chosen.name, addr);
            Ok(Target {
                name: chosen.name,
                addr,
            })
        }
    }
}

fn resolve_addr(text: &str) -> Result<SocketAddr> {
    if let Ok(addr) = text.parse::<SocketAddr>() {
        return Ok(addr);
    }

    text.to_socket_addrs()
        .with_context(|| format!("resolving {text}"))?
        .next()
        .ok_or_else(|| anyhow!("could not resolve an address for {text}"))
}

fn filter_streams(streams: Vec<Announcement>, needle: Option<&str>) -> Vec<Announcement> {
    match needle {
        Some(needle) => {
            let needle = needle.to_lowercase();
            streams
                .into_iter()
                .filter(|s| s.name.to_lowercase().contains(&needle))
                .collect()
        }
        None => streams,
    }
}

fn print_streams(streams: &[Announcement]) {
    if streams.is_empty() {
        println!("No OBS Teleport streams found.");
        println!();
        println!("Checklist:");
        println!("  - OBS Teleport is enabled on the sender (Tools -> Teleport)");
        println!("  - sender and viewer are on the same network");
        println!("  - multicast 239.255.255.250:9999 is allowed by the firewall");
        println!("  - alternatively use: teleport-viewer --connect HOST:PORT");
        return;
    }

    let name_width = streams
        .iter()
        .map(|s| s.name.len())
        .max()
        .unwrap_or(4)
        .max(4);
    let addr_width = streams
        .iter()
        .map(|s| s.stream_addr().to_string().len())
        .max()
        .unwrap_or(11)
        .max(11);

    println!("Discovered {} stream(s):", streams.len());
    println!();
    println!(
        "  {:<name_width$}  {:<addr_width$}  {:<4}  {}",
        "NAME", "ADDRESS", "A/V", "VERSION"
    );
    for stream in streams {
        println!(
            "  {:<name_width$}  {:<addr_width$}  {:<4}  {}",
            stream.name,
            stream.stream_addr(),
            if stream.audio_and_video { "yes" } else { "no" },
            stream.version
        );
    }
}
