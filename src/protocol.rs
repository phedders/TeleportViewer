//! Wire protocol of the OBS Teleport plugin.
//!
//! A sender listens on a TCP port and pushes a sequence of self-describing
//! packets. Every packet starts with a 16-byte [`Header`], followed by a
//! type-specific header and the payload.
//!
//! All integers and floats are little endian. This is the same layout the
//! plugin writes with Go's `encoding/binary`.
//!
//! ```text
//! +--------+-----------+--------+---------------------+-------------+
//! | type   | timestamp | size   | type specific hdr   | payload     |
//! | [4]u8  | u64 (ns)  | i32    | 16 or 88 bytes      | size bytes  |
//! +--------+-----------+--------+---------------------+-------------+
//! ```
//!
//! `JPEG` packets carry an [`ImageHeader`] and a baseline JPEG image.
//! `WAVE` packets carry a [`WaveHeader`] and raw interleaved PCM samples.
//! `ANJA` packets are used by the plugin as marker packets and are ignored.

use std::fmt;
use std::io::{self, Read};

/// Upper bound for a single payload. Guards against corrupt length fields.
pub const MAX_PAYLOAD: usize = 64 * 1024 * 1024;

/// Number of bytes in the common packet header.
pub const HEADER_LEN: usize = 16;

/// Number of bytes in the JPEG-specific header.
pub const IMAGE_HEADER_LEN: usize = 88;

/// Number of bytes in the WAVE-specific header.
pub const WAVE_HEADER_LEN: usize = 16;

/// Packet type tag.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// A JPEG encoded video frame.
    Jpeg,
    /// Interleaved PCM audio.
    Wave,
    /// Marker packet used by obs-teleport, no payload semantics.
    Anja,
    /// A tag this viewer does not know about. The payload is skipped.
    Unknown([u8; 4]),
}

impl Kind {
    fn from_bytes(b: [u8; 4]) -> Self {
        match &b {
            b"JPEG" => Kind::Jpeg,
            b"WAVE" => Kind::Wave,
            b"ANJA" => Kind::Anja,
            _ => Kind::Unknown(b),
        }
    }
}

impl fmt::Debug for Kind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Kind::Jpeg => f.write_str("JPEG"),
            Kind::Wave => f.write_str("WAVE"),
            Kind::Anja => f.write_str("ANJA"),
            Kind::Unknown(tag) => write!(f, "Unknown({:?})", String::from_utf8_lossy(tag)),
        }
    }
}

/// The 16-byte common packet header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Header {
    pub kind: Kind,
    /// OBS presentation timestamp in nanoseconds.
    pub timestamp_ns: u64,
    /// Payload size in bytes (not including this header or the type header).
    pub size: u32,
}

impl Header {
    /// Parse a packet header from exactly [`HEADER_LEN`] bytes.
    pub fn parse(buf: &[u8; HEADER_LEN]) -> io::Result<Self> {
        let tag = [buf[0], buf[1], buf[2], buf[3]];
        let timestamp_ns = u64::from_le_bytes(buf[4..12].try_into().unwrap());
        let size = i32::from_le_bytes(buf[12..16].try_into().unwrap());

        if size < 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("negative packet size: {size}"),
            ));
        }
        let size = size as u32;
        if size as usize > MAX_PAYLOAD {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("packet size {size} exceeds limit of {MAX_PAYLOAD}"),
            ));
        }

        Ok(Self {
            kind: Kind::from_bytes(tag),
            timestamp_ns,
            size,
        })
    }

    /// Serialize a header. Mostly useful for tests and synthetic streams.
    pub fn to_bytes(self) -> [u8; HEADER_LEN] {
        let tag = match self.kind {
            Kind::Jpeg => *b"JPEG",
            Kind::Wave => *b"WAVE",
            Kind::Anja => *b"ANJA",
            Kind::Unknown(tag) => tag,
        };
        let mut out = [0u8; HEADER_LEN];
        out[0..4].copy_from_slice(&tag);
        out[4..12].copy_from_slice(&self.timestamp_ns.to_le_bytes());
        out[12..16].copy_from_slice(&(self.size as i32).to_le_bytes());
        out
    }
}

/// Color metadata attached to every JPEG packet.
///
/// The viewer currently ignores this because the JPEG itself already carries
/// the converted RGB data. It is kept so future color management (HDR, BT.2020)
/// can be implemented without touching the parser.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ImageHeader {
    pub color_matrix: [f32; 16],
    pub color_range_min: [f32; 3],
    pub color_range_max: [f32; 3],
}

impl Default for ImageHeader {
    fn default() -> Self {
        let mut color_matrix = [0.0; 16];
        color_matrix[0] = 1.0;
        color_matrix[5] = 1.0;
        color_matrix[10] = 1.0;
        color_matrix[15] = 1.0;
        Self {
            color_matrix,
            color_range_min: [0.0, 0.0, 0.0],
            color_range_max: [1.0, 1.0, 1.0],
        }
    }
}

impl ImageHeader {
    /// Parse the 88-byte JPEG header.
    pub fn parse(buf: &[u8; IMAGE_HEADER_LEN]) -> Self {
        let mut floats = [0f32; 22];
        for (dst, chunk) in floats.iter_mut().zip(buf.chunks_exact(4)) {
            *dst = f32::from_le_bytes(chunk.try_into().unwrap());
        }

        let mut color_matrix = [0f32; 16];
        color_matrix.copy_from_slice(&floats[..16]);

        let mut color_range_min = [0f32; 3];
        color_range_min.copy_from_slice(&floats[16..19]);

        let mut color_range_max = [0f32; 3];
        color_range_max.copy_from_slice(&floats[19..22]);

        Self {
            color_matrix,
            color_range_min,
            color_range_max,
        }
    }

    /// True if the sender flagged the frame as full range.
    pub fn is_full_range(&self) -> bool {
        self.color_range_min == [0.0, 0.0, 0.0] && self.color_range_max == [1.0, 1.0, 1.0]
    }

    /// Serialize the header. Mostly useful for tests and synthetic streams.
    pub fn to_bytes(self) -> [u8; IMAGE_HEADER_LEN] {
        let mut out = [0u8; IMAGE_HEADER_LEN];
        let mut offset = 0;
        for value in self
            .color_matrix
            .iter()
            .chain(self.color_range_min.iter())
            .chain(self.color_range_max.iter())
        {
            out[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
            offset += 4;
        }
        out
    }
}

/// Audio sample format, matching libobs' `audio_format` enum.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(i32)]
pub enum AudioFormat {
    Unknown = 0,
    U8 = 1,
    S16 = 2,
    S32 = 3,
    F32 = 4,
    U8Planar = 5,
    S16Planar = 6,
    S32Planar = 7,
    F32Planar = 8,
}

impl AudioFormat {
    pub fn from_i32(value: i32) -> Option<Self> {
        Some(match value {
            0 => Self::Unknown,
            1 => Self::U8,
            2 => Self::S16,
            3 => Self::S32,
            4 => Self::F32,
            5 => Self::U8Planar,
            6 => Self::S16Planar,
            7 => Self::S32Planar,
            8 => Self::F32Planar,
            _ => return None,
        })
    }

    pub fn is_planar(self) -> bool {
        matches!(
            self,
            Self::U8Planar | Self::S16Planar | Self::S32Planar | Self::F32Planar
        )
    }

    pub fn bytes_per_sample(self) -> usize {
        match self {
            Self::U8 | Self::U8Planar => 1,
            Self::S16 | Self::S16Planar => 2,
            Self::S32 | Self::S32Planar | Self::F32 | Self::F32Planar => 4,
            Self::Unknown => 0,
        }
    }
}

/// The 16-byte header of a WAVE packet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WaveHeader {
    pub format: i32,
    pub sample_rate: i32,
    pub speakers: i32,
    pub frames: i32,
}

impl WaveHeader {
    /// Parse the 16-byte WAVE header.
    pub fn parse(buf: &[u8; WAVE_HEADER_LEN]) -> Self {
        Self {
            format: i32::from_le_bytes(buf[0..4].try_into().unwrap()),
            sample_rate: i32::from_le_bytes(buf[4..8].try_into().unwrap()),
            speakers: i32::from_le_bytes(buf[8..12].try_into().unwrap()),
            frames: i32::from_le_bytes(buf[12..16].try_into().unwrap()),
        }
    }

    /// Serialize the header. Mostly useful for tests and synthetic streams.
    pub fn to_bytes(self) -> [u8; WAVE_HEADER_LEN] {
        let mut out = [0u8; WAVE_HEADER_LEN];
        out[0..4].copy_from_slice(&self.format.to_le_bytes());
        out[4..8].copy_from_slice(&self.sample_rate.to_le_bytes());
        out[8..12].copy_from_slice(&self.speakers.to_le_bytes());
        out[12..16].copy_from_slice(&self.frames.to_le_bytes());
        out
    }

    pub fn audio_format(&self) -> Option<AudioFormat> {
        AudioFormat::from_i32(self.format)
    }

    pub fn channels(&self) -> usize {
        self.speakers.max(0) as usize
    }

    pub fn sample_rate(&self) -> u32 {
        self.sample_rate.max(0) as u32
    }

    pub fn frame_count(&self) -> usize {
        self.frames.max(0) as usize
    }
}

/// One decoded packet from the wire.
#[derive(Debug, Clone, PartialEq)]
pub struct Packet {
    pub header: Header,
    pub body: Body,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Body {
    Jpeg {
        image_header: ImageHeader,
        data: Vec<u8>,
    },
    Wave {
        wave_header: WaveHeader,
        data: Vec<u8>,
    },
    Anja {
        data: Vec<u8>,
    },
    Unknown {
        tag: [u8; 4],
        data: Vec<u8>,
    },
}

impl Body {
    /// The payload bytes without the type-specific header.
    pub fn data(&self) -> &[u8] {
        match self {
            Body::Jpeg { data, .. }
            | Body::Wave { data, .. }
            | Body::Anja { data }
            | Body::Unknown { data, .. } => data,
        }
    }
}

/// Read one packet from `reader`.
///
/// Returns `Ok(None)` if the stream ends cleanly at a packet boundary.
pub fn read_packet<R: Read>(reader: &mut R) -> io::Result<Option<Packet>> {
    let mut header_buf = [0u8; HEADER_LEN];
    if !read_exact_or_eof(reader, &mut header_buf)? {
        return Ok(None);
    }

    let header = Header::parse(&header_buf)?;

    let body = match header.kind {
        Kind::Jpeg => {
            let mut image_buf = [0u8; IMAGE_HEADER_LEN];
            reader.read_exact(&mut image_buf)?;
            let image_header = ImageHeader::parse(&image_buf);
            let data = read_payload(reader, header.size)?;
            Body::Jpeg { image_header, data }
        }
        Kind::Wave => {
            let mut wave_buf = [0u8; WAVE_HEADER_LEN];
            reader.read_exact(&mut wave_buf)?;
            let wave_header = WaveHeader::parse(&wave_buf);
            let data = read_payload(reader, header.size)?;
            Body::Wave { wave_header, data }
        }
        Kind::Anja => Body::Anja {
            data: read_payload(reader, header.size)?,
        },
        Kind::Unknown(tag) => Body::Unknown {
            tag,
            data: read_payload(reader, header.size)?,
        },
    };

    Ok(Some(Packet { header, body }))
}

fn read_payload<R: Read>(reader: &mut R, size: u32) -> io::Result<Vec<u8>> {
    let mut data = vec![0u8; size as usize];
    reader.read_exact(&mut data)?;
    Ok(data)
}

/// Fill `buf` completely. Returns `false` only when EOF happens before the
/// first byte, which is the normal way a sender closes the connection.
fn read_exact_or_eof<R: Read>(reader: &mut R, buf: &mut [u8]) -> io::Result<bool> {
    let mut filled = 0;
    while filled < buf.len() {
        match reader.read(&mut buf[filled..]) {
            Ok(0) => {
                return if filled == 0 {
                    Ok(false)
                } else {
                    Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "stream ended in the middle of a packet header",
                    ))
                };
            }
            Ok(n) => filled += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn header_round_trip() {
        let header = Header {
            kind: Kind::Jpeg,
            timestamp_ns: 0x1122_3344_5566_7788,
            size: 1234,
        };
        let bytes = header.to_bytes();
        assert_eq!(bytes.len(), HEADER_LEN);
        let parsed = Header::parse(&bytes).unwrap();
        assert_eq!(parsed, header);
    }

    #[test]
    fn rejects_negative_size() {
        let mut bytes = [0u8; HEADER_LEN];
        bytes[0..4].copy_from_slice(b"JPEG");
        bytes[12..16].copy_from_slice(&(-1i32).to_le_bytes());
        assert!(Header::parse(&bytes).is_err());
    }

    #[test]
    fn rejects_oversized_payload() {
        let mut bytes = [0u8; HEADER_LEN];
        bytes[0..4].copy_from_slice(b"JPEG");
        bytes[12..16].copy_from_slice(&((MAX_PAYLOAD as i32) + 1).to_le_bytes());
        assert!(Header::parse(&bytes).is_err());
    }

    #[test]
    fn unknown_tag_is_preserved() {
        let mut bytes = [0u8; HEADER_LEN];
        bytes[0..4].copy_from_slice(b"NOPE");
        let header = Header::parse(&bytes).unwrap();
        assert_eq!(header.kind, Kind::Unknown(*b"NOPE"));
    }

    #[test]
    fn parses_wave_packet() {
        let wave = WaveHeader {
            format: AudioFormat::F32 as i32,
            sample_rate: 48_000,
            speakers: 2,
            frames: 3,
        };
        let samples: Vec<f32> = vec![0.0, 0.1, 0.2, 0.3, 0.4, 0.5];
        let payload: Vec<u8> = samples.iter().flat_map(|s| s.to_le_bytes()).collect();

        let mut stream = Vec::new();
        stream.extend_from_slice(
            &Header {
                kind: Kind::Wave,
                timestamp_ns: 42,
                size: payload.len() as u32,
            }
            .to_bytes(),
        );
        stream.extend_from_slice(&wave.to_bytes());
        stream.extend_from_slice(&payload);

        let packet = read_packet(&mut Cursor::new(stream)).unwrap().unwrap();
        assert_eq!(packet.header.timestamp_ns, 42);
        assert_eq!(
            packet.body,
            Body::Wave {
                wave_header: wave,
                data: payload,
            }
        );
    }

    #[test]
    fn parses_jpeg_packet_and_clean_eof() {
        let image = ImageHeader::default();
        let mut image_bytes = Vec::new();
        for f in image.color_matrix {
            image_bytes.extend_from_slice(&f.to_le_bytes());
        }
        for f in image.color_range_min {
            image_bytes.extend_from_slice(&f.to_le_bytes());
        }
        for f in image.color_range_max {
            image_bytes.extend_from_slice(&f.to_le_bytes());
        }

        let payload = vec![0xff, 0xd8, 0xff, 0xd9];
        let mut stream = Header {
            kind: Kind::Jpeg,
            timestamp_ns: 7,
            size: payload.len() as u32,
        }
        .to_bytes()
        .to_vec();
        stream.extend_from_slice(&image_bytes);
        stream.extend_from_slice(&payload);

        let mut cursor = Cursor::new(stream);
        let packet = read_packet(&mut cursor).unwrap().unwrap();
        match packet.body {
            Body::Jpeg { image_header, data } => {
                assert_eq!(image_header, image);
                assert_eq!(data, payload);
            }
            other => panic!("unexpected body: {other:?}"),
        }

        // A clean EOF after a full packet is not an error.
        assert!(read_packet(&mut cursor).unwrap().is_none());
    }

    #[test]
    fn audio_format_properties() {
        assert_eq!(AudioFormat::from_i32(4), Some(AudioFormat::F32));
        assert_eq!(AudioFormat::from_i32(7), Some(AudioFormat::S32Planar));
        assert_eq!(AudioFormat::from_i32(99), None);
        assert!(AudioFormat::F32Planar.is_planar());
        assert!(!AudioFormat::F32.is_planar());
        assert_eq!(AudioFormat::S16.bytes_per_sample(), 2);
    }
}
