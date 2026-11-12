//! End-to-end tests for the MJPEG HTTP client.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::mpsc::sync_channel;
use std::thread;
use std::time::{Duration, Instant};

use jpeg_encoder::{ColorType, Encoder};
use teleport_viewer::http::serve_listener;
use teleport_viewer::protocol::{Body, Header, ImageHeader, Kind, Packet};
use teleport_viewer::transport::Event;

fn test_jpeg() -> Vec<u8> {
    let pixels = vec![96u8; 16 * 16 * 3];
    let mut out = Vec::new();
    Encoder::new(&mut out, 80)
        .encode(&pixels, 16, 16, ColorType::Rgb)
        .unwrap();
    out
}

fn packet(jpeg: Vec<u8>) -> Packet {
    Packet {
        header: Header {
            kind: Kind::Jpeg,
            timestamp_ns: 1,
            size: jpeg.len() as u32,
        },
        body: Body::Jpeg {
            image_header: ImageHeader::default(),
            data: jpeg,
        },
    }
}

fn request_bytes(addr: SocketAddr, path: &str) -> Vec<u8> {
    let mut stream = TcpStream::connect(addr).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    write!(
        stream,
        "GET {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n"
    )
    .unwrap();
    stream.flush().unwrap();

    let mut response = Vec::new();
    stream.read_to_end(&mut response).unwrap();
    response
}

fn request_text(addr: SocketAddr, path: &str) -> String {
    String::from_utf8_lossy(&request_bytes(addr, path)).into_owned()
}

fn body(response: &[u8]) -> &[u8] {
    let split = response
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .expect("response has headers");
    &response[split + 4..]
}

fn wait_for_frame(addr: SocketAddr) {
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let response = request_text(addr, "/status");
        let json: serde_json::Value =
            serde_json::from_slice(body(response.as_bytes())).expect("valid status JSON");
        if json["frames"].as_u64().unwrap_or(0) >= 1 {
            return;
        }
        assert!(Instant::now() < deadline, "server never received a frame");
        thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn serves_status_snapshot_and_mjpeg() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let (tx, rx) = sync_channel(8);

    thread::spawn(move || {
        let _ = serve_listener(listener, rx, "unit-test".into());
    });

    tx.send(Event::Packet(packet(test_jpeg()))).unwrap();
    wait_for_frame(addr);

    let status = request_text(addr, "/status");
    let json: serde_json::Value = serde_json::from_slice(body(status.as_bytes())).unwrap();
    assert_eq!(json["name"].as_str(), Some("unit-test"));
    assert_eq!(json["width"].as_u64(), Some(16));
    assert_eq!(json["height"].as_u64(), Some(16));
    assert_eq!(json["connected"].as_bool(), Some(false));

    let snapshot = request_bytes(addr, "/snapshot.jpg");
    assert!(snapshot.starts_with(b"HTTP/1.1 200 OK"));
    assert!(
        String::from_utf8_lossy(&snapshot[..snapshot.len().min(200)])
            .contains("Content-Type: image/jpeg")
    );
    assert_eq!(&body(&snapshot)[..2], &[0xff, 0xd8]);

    // MJPEG streams forever, so read until the first complete JPEG part.
    let mut stream = TcpStream::connect(addr).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    stream
        .write_all(b"GET /stream.mjpg HTTP/1.1\r\nHost: localhost\r\n\r\n")
        .unwrap();

    let mut response = Vec::new();
    let mut chunk = [0u8; 4096];
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline {
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                response.extend_from_slice(&chunk[..n]);
                let header_end = response
                    .windows(4)
                    .position(|window| window == b"\r\n\r\n")
                    .map(|pos| pos + 4);
                if let Some(header_end) = header_end {
                    if response[header_end..].windows(2).any(|w| w == [0xff, 0xd9]) {
                        break;
                    }
                }
            }
            Err(err)
                if matches!(
                    err.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                break;
            }
            Err(err) => panic!("MJPEG read error: {err}"),
        }
    }

    let header_text = String::from_utf8_lossy(&response[..response.len().min(400)]);
    assert!(header_text.contains("multipart/x-mixed-replace"));
    assert!(header_text.contains("boundary=frame"));
    assert!(response.windows(2).any(|w| w == [0xff, 0xd8]));
    assert!(response.windows(2).any(|w| w == [0xff, 0xd9]));
    assert!(String::from_utf8_lossy(&response).contains("--frame"));

    // Unknown routes are a clean 404.
    let missing = request_text(addr, "/nope");
    assert!(missing.starts_with("HTTP/1.1 404 Not Found"));
}
