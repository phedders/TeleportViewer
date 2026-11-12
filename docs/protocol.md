# OBS Teleport wire format

This is the protocol spoken by the OBS Teleport plugin
(`fzwoch/obs-teleport`). It was derived from the plugin sources and validated
against live senders and the synthetic sender in `tools/fake_sender.py`.

Everything is **little endian**. There is no version negotiation and no
handshake: a client connects to the sender's TCP port and packets start
flowing immediately.

## Discovery

Senders announce themselves once per second:

- UDP, IPv4
- group `239.255.255.250`, port `9999` (the SSDP group, also used by the
  `peerdiscovery` Go library)
- TTL 2, one datagram per multicast-capable interface
- payload: JSON

```json
{"Name":"studio-pc","Port":9998,"AudioAndVideo":true,"Version":"1.0.0"}
```

`Port` is the TCP port the sender listens on. The sender's address is the
source address of the UDP datagram (the JSON does not contain it). The plugin's
receiver treats an announcement as alive for 5 seconds and removes it after
that.

The multicast announcements are only for discovery. Video/audio always use a
separate TCP connection.

## TCP packets

The sender accepts multiple clients and writes the same packet stream to each.
Packets are not framed with a length prefix beyond the header below. The
connection stays open until the sender stops or the network fails.

Common header, 16 bytes:

| Offset | Size | Type      | Field                                  |
|-------:|-----:|-----------|----------------------------------------|
| 0      | 4    | `[u8;4]`  | type tag: `JPEG`, `WAVE`, `ANJA`       |
| 4      | 8    | `u64`     | presentation timestamp, nanoseconds    |
| 12     | 4    | `i32`     | payload size in bytes                  |

Timestamp is an OBS timestamp. Its zero point is arbitrary; to derive relative
timestamps subtract the first timestamp after connecting (as the plugin does).

A `size < 0` or an implausibly large size means the stream is corrupt.

### JPEG packets

Tag `JPEG`. Immediately after the common header:

| Offset | Size | Type        | Field                          |
|-------:|-----:|-------------|--------------------------------|
| 16     | 64   | `[f32;16]`  | 4x4 color matrix               |
| 80     | 12   | `[f32;3]`   | color range minimum            |
| 92     | 12   | `[f32;3]`   | color range maximum            |
| 104    | size | bytes       | baseline JPEG image            |

The type-specific header is 88 bytes, so the JPEG starts at offset 104 from the
packet start. The viewer ignores the color matrix for now because the sender
already encoded RGB/YUV into JPEG.

Full range is indicated by `min == {0,0,0}` and `max == {1,1,1}`; otherwise the
video is partial range.

### WAVE packets

Tag `WAVE`. Immediately after the common header:

| Offset | Size | Type  | Field                                   |
|-------:|-----:|-------|-----------------------------------------|
| 16     | 4    | `i32` | sample format (libobs `audio_format`)   |
| 20     | 4    | `i32` | sample rate (Hz)                        |
| 24     | 4    | `i32` | channel count (`speakers`)              |
| 28     | 4    | `i32` | frame count                             |
| 32     | size | bytes | PCM payload                             |

`size == bytes_per_sample * channels * frames`.

Sample formats (`libobs` enum values):

| Value | Format        | Bytes/sample | Layout          |
|------:|---------------|-------------:|-----------------|
| 0     | unknown       | -            | -               |
| 1     | u8            | 1            | interleaved     |
| 2     | u8 planar     | 1            | planar          |
| 3     | s16           | 2            | interleaved     |
| 4     | s16 planar    | 2            | planar          |
| 5     | s32           | 4            | interleaved     |
| 6     | s32 planar    | 4            | planar          |
| 7     | f32           | 4            | interleaved     |
| 8     | f32 planar    | 4            | planar          |

Planar layout is `channel0[frames]`, `channel1[frames]`, ... (all frames of the
first channel, then all frames of the second, and so on).

OBS commonly sends format 7 (interleaved f32). The plugin's `ToWAVE` converts
planar OBS audio to interleaved before writing the packet.

### ANJA packets

Tag `ANJA`. Marker packets with no documented payload semantics. Read `size`
bytes and ignore them.

Unknown tags should also be read and skipped using `size`, which allows the
format to evolve.

## Effective behaviour

- A sender only starts producing media once at least one client is connected.
- If all clients disconnect, the sender stops its output.
- Per-client send queues are bounded; the plugin drops frames for clients that
  fall too far behind.
- A fixed TCP port is optional in OBS; port `0` means "pick a free port". Use
  discovery, or set a fixed port for direct connections.
- The plugin logs a warning when sender and receiver versions differ, but the
  packet format itself carries no explicit version field.

## Reference implementation notes

The original plugin is written in Go and C, using libturbojpeg for the
JPEG encode/decode. A receiver does not need turbojpeg: any baseline JPEG
decoder works. This project uses the pure-Rust `jpeg-decoder` crate and passes
JPEG frames through untouched in HTTP mode.
