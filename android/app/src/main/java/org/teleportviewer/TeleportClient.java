package org.teleportviewer;

import android.graphics.Bitmap;
import android.graphics.BitmapFactory;
import android.os.SystemClock;
import android.util.Log;

import java.io.BufferedInputStream;
import java.io.EOFException;
import java.io.IOException;
import java.io.InputStream;
import java.net.InetSocketAddress;
import java.net.Socket;
import java.nio.charset.StandardCharsets;

/**
 * TCP receiver for the OBS Teleport protocol. Runs on its own thread,
 * decodes JPEG frames to Bitmaps and feeds WAVE packets to {@link PcmPlayer}.
 */
public final class TeleportClient {
    private static final String TAG = "TeleportClient";
    private static final int CONNECT_TIMEOUT_MS = 2000;
    private static final int RETRY_DELAY_MS = 500;
    private static final int READ_BUFFER = 256 * 1024;
    private static final int MAX_PAYLOAD = 64 * 1024 * 1024;
    private static final int IMAGE_HEADER_LEN = 88;
    private static final int WAVE_HEADER_LEN = 16;

    public interface Listener {
        void onVideo(Bitmap frame);

        void onStatus(String status);
    }

    private final PcmPlayer audio = new PcmPlayer();

    private volatile boolean running;
    private volatile Socket socket;
    private Thread thread;

    public void start(final String host, final int port, final Listener listener) {
        if (running) {
            return;
        }
        running = true;

        thread = new Thread(new Runnable() {
            @Override
            public void run() {
                loop(host, port, listener);
            }
        }, "teleport-client");
        thread.setDaemon(true);
        thread.start();
    }

    public void stop() {
        running = false;

        Socket current = socket;
        if (current != null) {
            try {
                current.close();
            } catch (IOException ignored) {
                // Already closed.
            }
        }

        Thread currentThread = thread;
        thread = null;
        if (currentThread != null) {
            try {
                currentThread.join(1500);
            } catch (InterruptedException e) {
                Thread.currentThread().interrupt();
            }
        }

        audio.release();
    }

    private void loop(String host, int port, Listener listener) {
        int failures = 0;

        while (running) {
            Socket connection = new Socket();
            socket = connection;

            try {
                connection.connect(new InetSocketAddress(host, port), CONNECT_TIMEOUT_MS);
                connection.setTcpNoDelay(true);
                failures = 0;
                listener.onStatus("Connected - waiting for video");
                readStream(connection.getInputStream(), listener);
            } catch (IOException e) {
                if (running) {
                    failures++;
                    if (failures > 1) {
                        Log.d(TAG, "connection lost: " + e);
                    }
                    listener.onStatus(failures == 1
                            ? "Connecting to " + host + ":" + port + "..."
                            : "Reconnecting...");
                }
            } finally {
                try {
                    connection.close();
                } catch (IOException ignored) {
                    // Already closed.
                }
                if (socket == connection) {
                    socket = null;
                }
            }

            if (!running) {
                break;
            }

            try {
                Thread.sleep(RETRY_DELAY_MS);
            } catch (InterruptedException e) {
                Thread.currentThread().interrupt();
                break;
            }
        }

        audio.release();
    }

    private void readStream(InputStream input, Listener listener) throws IOException {
        BufferedInputStream in = new BufferedInputStream(input, READ_BUFFER);
        byte[] header = new byte[16];
        byte[] scratch = new byte[16 * 1024];

        long frames = 0;
        long lastStats = SystemClock.elapsedRealtime();
        int width = 0;
        int height = 0;

        while (running && readFullyOrEof(in, header)) {
            String tag = new String(header, 0, 4, StandardCharsets.US_ASCII);
            // Timestamp at offset 4 is not needed for playback.
            int size = int32(header, 12);
            if (size < 0 || size > MAX_PAYLOAD) {
                throw new IOException("invalid packet size: " + size);
            }

            if (tag.equals("JPEG")) {
                readFully(in, new byte[IMAGE_HEADER_LEN]);
                byte[] jpeg = new byte[size];
                readFully(in, jpeg);

                Bitmap bitmap = BitmapFactory.decodeByteArray(jpeg, 0, jpeg.length);
                if (bitmap != null) {
                    width = bitmap.getWidth();
                    height = bitmap.getHeight();
                    frames++;
                    listener.onVideo(bitmap);

                    long now = SystemClock.elapsedRealtime();
                    long elapsed = now - lastStats;
                    if (elapsed >= 1000) {
                        int fps = Math.round(frames * 1000f / elapsed);
                        listener.onStatus(width + "x" + height + " - " + fps + " fps");
                        frames = 0;
                        lastStats = now;
                    }
                }
            } else if (tag.equals("WAVE")) {
                byte[] waveHeader = new byte[WAVE_HEADER_LEN];
                readFully(in, waveHeader);
                byte[] pcm = new byte[size];
                readFully(in, pcm);

                audio.write(
                        int32(waveHeader, 0),
                        int32(waveHeader, 4),
                        int32(waveHeader, 8),
                        int32(waveHeader, 12),
                        pcm);
            } else {
                if (size > 0) {
                    skipFully(in, size, scratch);
                }
            }
        }
    }

    private static boolean readFullyOrEof(InputStream in, byte[] buffer) throws IOException {
        int offset = 0;
        while (offset < buffer.length) {
            int read = in.read(buffer, offset, buffer.length - offset);
            if (read < 0) {
                if (offset == 0) {
                    return false;
                }
                throw new EOFException("stream ended in the middle of a header");
            }
            offset += read;
        }
        return true;
    }

    private static void readFully(InputStream in, byte[] buffer) throws IOException {
        if (!readFullyOrEof(in, buffer)) {
            throw new EOFException("stream ended in the middle of a packet");
        }
    }

    private void skipFully(InputStream in, int size, byte[] scratch) throws IOException {
        int left = size;
        while (left > 0 && running) {
            int chunk = Math.min(left, scratch.length);
            int read = in.read(scratch, 0, chunk);
            if (read < 0) {
                throw new EOFException("stream ended while skipping a packet");
            }
            left -= read;
        }
    }

    private static int int32(byte[] data, int offset) {
        return (data[offset] & 0xff)
                | ((data[offset + 1] & 0xff) << 8)
                | ((data[offset + 2] & 0xff) << 16)
                | ((data[offset + 3] & 0xff) << 24);
    }
}
