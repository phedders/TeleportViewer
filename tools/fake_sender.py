#!/usr/bin/env python3
"""Synthetic OBS Teleport sender for testing without OBS.

It speaks the same TCP packet format and multicast announcements as the
obs-teleport plugin:

    ./tools/fake_sender.py --port 9998

Then point the viewer at it:

    cargo run -- --connect 127.0.0.1:9998
    cargo run -- --http 127.0.0.1:8080 --connect 127.0.0.1:9998

Requires Pillow (python3-pil) for JPEG generation.
"""

from __future__ import annotations

import argparse
import json
import math
import socket
import struct
import threading
import time
from pathlib import Path

from PIL import Image, ImageDraw, ImageFont

MULTICAST = ("239.255.255.250", 9999)
AUDIO_FORMAT_FLOAT = 7


def make_frames(width: int, height: int, count: int) -> list[bytes]:
    """Pre-render a looping sequence of JPEG frames."""
    frames: list[bytes] = []
    font = ImageFont.load_default(size=max(18, height // 24))
    small = ImageFont.load_default(size=max(12, height // 48))

    for index in range(count):
        image = Image.new("RGB", (width, height), (16, 18, 26))
        draw = ImageDraw.Draw(image)

        # Classic color bars in the top third.
        bars = [
            (192, 192, 192),
            (192, 192, 0),
            (0, 192, 192),
            (0, 192, 0),
            (192, 0, 192),
            (192, 0, 0),
            (0, 0, 192),
        ]
        bar_w = width / len(bars)
        for i, color in enumerate(bars):
            draw.rectangle(
                [i * bar_w, 0, (i + 1) * bar_w, height * 0.28],
                fill=color,
            )

        # Moving box, so a frozen stream is obvious.
        t = index / count
        box = height * 0.2
        x = (width - box) * (0.5 + 0.5 * math.sin(t * 2 * math.pi))
        y = height * 0.36 + (height * 0.12) * math.cos(t * 2 * math.pi)
        draw.rectangle([x, y, x + box, y + box], outline=(255, 255, 255), width=3)

        draw.text(
            (width * 0.03, height * 0.34),
            "OBS Teleport test stream",
            font=font,
            fill=(255, 255, 255),
        )
        draw.text(
            (width * 0.03, height * 0.40),
            f"frame {index + 1:02d}/{count}   {width}x{height}",
            font=small,
            fill=(160, 220, 255),
        )
        draw.text(
            (width * 0.03, height * 0.44),
            "synthetic sender - no OBS required",
            font=small,
            fill=(160, 160, 160),
        )

        out = Path("/tmp") / "teleport-fake-frame.jpg"
        image.save(out, format="JPEG", quality=85)
        frames.append(out.read_bytes())

    return frames


def jpeg_packet(timestamp_ns: int, jpeg: bytes) -> bytes:
    # ImageHeader: 16 float color matrix (identity), min 0,0,0, max 1,1,1.
    matrix = (
        1.0, 0.0, 0.0, 0.0,
        0.0, 1.0, 0.0, 0.0,
        0.0, 0.0, 1.0, 0.0,
        0.0, 0.0, 0.0, 1.0,
    )
    image_header = struct.pack("<22f", *matrix, 0.0, 0.0, 0.0, 1.0, 1.0, 1.0)
    header = struct.pack("<4sQi", b"JPEG", timestamp_ns, len(jpeg))
    return header + image_header + jpeg


def wave_packet(timestamp_ns: int, phase: float, frames: int = 1024) -> tuple[bytes, float]:
    samples: list[float] = []
    step = 2 * math.pi * 440.0 / 48_000.0
    for _ in range(frames):
        value = 0.05 * math.sin(phase)
        phase += step
        samples.extend((value, value))

    pcm = struct.pack(f"<{len(samples)}f", *samples)
    wave_header = struct.pack("<iiii", AUDIO_FORMAT_FLOAT, 48_000, 2, frames)
    header = struct.pack("<4sQi", b"WAVE", timestamp_ns, len(pcm))
    return header + wave_header + pcm, phase


class FakeSender:
    def __init__(self, host: str, port: int, name: str, fps: int, frames: list[bytes]):
        self.host = host
        self.port = port
        self.name = name
        self.fps = fps
        self.frames = frames
        self.clients: list[socket.socket] = []
        self.lock = threading.Lock()
        self.running = True

    def serve(self) -> None:
        with socket.create_server((self.host, self.port)) as server:
            actual_port = server.getsockname()[1]
            print(f"fake sender '{self.name}' listening on {self.host}:{actual_port}", flush=True)

            if self.name != "-":
                threading.Thread(
                    target=self.announce, args=(actual_port,), daemon=True
                ).start()

            while self.running:
                client, address = server.accept()
                client.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
                print(f"viewer connected from {address[0]}:{address[1]}", flush=True)
                with self.lock:
                    self.clients.append(client)

    def announce(self, port: int) -> None:
        payload = json.dumps(
            {
                "Name": self.name,
                "Port": port,
                "AudioAndVideo": True,
                "Version": "fake-1.0",
            }
        ).encode()
        sock = socket.socket(socket.AF_INET, socket.SOCK_DGRAM, socket.IPPROTO_UDP)
        sock.setsockopt(socket.IPPROTO_IP, socket.IP_MULTICAST_TTL, 2)
        sock.setsockopt(socket.IPPROTO_IP, socket.IP_MULTICAST_LOOP, 1)

        while self.running:
            try:
                sock.sendto(payload, MULTICAST)
            except OSError as err:
                print(f"announce failed: {err}", flush=True)
            time.sleep(1)

    def send(self, packet: bytes) -> None:
        dead: list[socket.socket] = []
        with self.lock:
            for client in self.clients:
                try:
                    client.sendall(packet)
                except OSError:
                    dead.append(client)
            for client in dead:
                self.clients.remove(client)
                client.close()

    def stream(self) -> None:
        start = time.monotonic()
        frame_index = 0
        phase = 0.0
        audio_budget = 0.0
        audio_rate = 48_000 / 1024

        while True:
            deadline = start + frame_index / self.fps
            now = time.monotonic()
            if deadline > now:
                time.sleep(deadline - now)

            elapsed_ns = int((time.monotonic() - start) * 1e9)
            self.send(jpeg_packet(elapsed_ns, self.frames[frame_index % len(self.frames)]))

            audio_budget += audio_rate / self.fps
            while audio_budget >= 1.0:
                packet, phase = wave_packet(elapsed_ns, phase)
                self.send(packet)
                audio_budget -= 1.0

            frame_index += 1


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--host", default="0.0.0.0")
    parser.add_argument("--port", type=int, default=9998)
    parser.add_argument("--name", default="fake-teleport")
    parser.add_argument("--fps", type=int, default=30)
    parser.add_argument("--width", type=int, default=1280)
    parser.add_argument("--height", type=int, default=720)
    parser.add_argument("--frames", type=int, default=60)
    args = parser.parse_args()

    frames = make_frames(args.width, args.height, args.frames)
    sender = FakeSender(args.host, args.port, args.name, args.fps, frames)
    threading.Thread(target=sender.stream, daemon=True).start()
    sender.serve()


if __name__ == "__main__":
    main()
