//! End-to-end test of the TCP receiver using a synthetic Teleport sender.

use std::io::Write;
use std::net::TcpListener;
use std::sync::mpsc::sync_channel;
use std::time::{Duration, Instant};

use jpeg_encoder::{ColorType, Encoder};
use teleport_viewer::decode::decode_jpeg;
use teleport_viewer::protocol::{AudioFormat, Body, Header, ImageHeader, Kind, WaveHeader};
use teleport_viewer::transport::{spawn_reader, Event};

fn encode_jpeg(width: u16, height: u16) -> Vec<u8> {
    let pixels = vec![128u8; usize::from(width) * usize::from(height) * 3];
    let mut out = Vec::new();
    Encoder::new(&mut out, 80)
        .encode(&pixels, width, height, ColorType::Rgb)
        .unwrap();
    out
}

fn jpeg_packet(timestamp: u64, jpeg: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(
        &Header {
            kind: Kind::Jpeg,
            timestamp_ns: timestamp,
            size: jpeg.len() as u32,
        }
        .to_bytes(),
    );
    out.extend_from_slice(&ImageHeader::default().to_bytes());
    out.extend_from_slice(jpeg);
    out
}

fn wave_packet(timestamp: u64) -> Vec<u8> {
    let samples: [f32; 8] = [0.0, 0.1, 0.2, 0.3, 0.4, 0.5, 0.6, 0.7];
    let payload: Vec<u8> = samples.iter().flat_map(|s| s.to_le_bytes()).collect();

    let mut out = Vec::new();
    out.extend_from_slice(
        &Header {
            kind: Kind::Wave,
            timestamp_ns: timestamp,
            size: payload.len() as u32,
        }
        .to_bytes(),
    );
    out.extend_from_slice(
        &WaveHeader {
            format: AudioFormat::F32 as i32,
            sample_rate: 48_000,
            speakers: 2,
            frames: 4,
        }
        .to_bytes(),
    );
    out.extend_from_slice(&payload);
    out
}

#[test]
fn receives_jpeg_and_wave_packets() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let (tx, rx) = sync_channel(64);
    let _reader = spawn_reader(addr, "test-sender".into(), tx);

    let (mut conn, _) = listener.accept().unwrap();
    let jpeg = encode_jpeg(16, 8);
    let mut stream = Vec::new();
    stream.extend_from_slice(&jpeg_packet(1, &jpeg));
    stream.extend_from_slice(&wave_packet(2));
    conn.write_all(&stream).unwrap();
    conn.flush().unwrap();

    let deadline = Instant::now() + Duration::from_secs(3);
    let mut video = None;
    let mut audio = None;
    let mut connected = false;

    while (video.is_none() || audio.is_none()) && Instant::now() < deadline {
        match rx.recv_timeout(Duration::from_millis(200)) {
            Ok(Event::Connected) => connected = true,
            Ok(Event::Disconnected { reason }) => panic!("unexpected disconnect: {reason}"),
            Ok(Event::Packet(packet)) => match packet.body {
                Body::Jpeg { data, .. } => video = Some(data),
                Body::Wave { wave_header, data } => audio = Some((wave_header, data)),
                other => panic!("unexpected packet: {other:?}"),
            },
            Err(_) => {}
        }
    }

    assert!(connected, "receiver never reported a connection");
    let video = video.expect("no video packet received");
    let (wave_header, audio) = audio.expect("no audio packet received");

    assert_eq!(wave_header.sample_rate, 48_000);
    assert_eq!(wave_header.channels(), 2);
    assert_eq!(wave_header.frame_count(), 4);
    assert_eq!(audio.len(), 8 * 4);

    let frame = decode_jpeg(&video).expect("video payload should decode");
    assert_eq!((frame.width, frame.height), (16, 8));
}
