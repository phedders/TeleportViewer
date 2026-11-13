package org.teleportviewer;

import android.content.Context;
import android.graphics.Bitmap;
import android.graphics.BitmapFactory;
import android.net.ConnectivityManager;
import android.net.LinkAddress;
import android.net.LinkProperties;
import android.net.Network;
import android.net.NetworkCapabilities;
import android.os.SystemClock;
import android.util.Log;

import java.io.BufferedInputStream;
import java.io.EOFException;
import java.io.IOException;
import java.io.InputStream;
import java.net.Inet4Address;
import java.net.InetAddress;
import java.net.InetSocketAddress;
import java.net.Socket;
import java.nio.charset.StandardCharsets;

/**
 * TCP receiver for the OBS Teleport protocol. Runs on its own thread,
 * decodes JPEG frames to Bitmaps and feeds WAVE packets to {@link PcmPlayer}.
 */
public final class TeleportClient {
    private static final String TAG = "TeleportClient";
    private static final int CONNECT_TIMEOUT_MS = 3000;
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
    private final Context context;

    private volatile boolean running;
    private volatile Socket socket;
    private Thread thread;
    private String lastRoute;

    public TeleportClient(Context context) {
        this.context = context.getApplicationContext();
    }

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
        boolean preferBound = true;

        while (running) {
            Socket connection = new Socket();
            socket = connection;
            boolean bound = false;
            boolean connected = false;

            try {
                InetAddress destination = InetAddress.getByName(host);

                // Android may keep mobile data as the default network when the
                // Wi-Fi network has no internet access. That would send the LAN
                // connection out of the wrong interface. Bind explicitly to the
                // network that owns the destination subnet (falling back to
                // Wi-Fi/Ethernet).
                if (preferBound) {
                    Network network = findNetworkFor(destination);
                    if (network != null) {
                        try {
                            network.bindSocket(connection);
                            bound = true;
                            logRoute(network, destination);
                        } catch (IOException | SecurityException e) {
                            Log.w(TAG, "could not bind socket to " + network + ": " + e);
                        }
                    }
                }

                connection.connect(
                        new InetSocketAddress(destination, port), CONNECT_TIMEOUT_MS);
                connected = true;
                try {
                    connection.setTcpNoDelay(true);
                    connection.setKeepAlive(true);
                } catch (IOException ignored) {
                    // Not fatal.
                }

                failures = 0;
                preferBound = true;
                listener.onStatus("Connected - waiting for video");
                readStream(connection.getInputStream(), listener);
            } catch (IOException e) {
                if (running) {
                    failures++;
                    if (failures == 1 || failures % 10 == 0) {
                        Log.w(TAG, "connection to " + host + ":" + port + " failed"
                                + (bound ? " (bound to local network)" : " (default route)"), e);
                    }

                    String prefix = connected
                            ? "Connection lost: "
                            : (failures == 1 ? "Connecting: " : "Reconnecting: ");
                    String reason = describe(e);
                    listener.onStatus(prefix + reason + hintFor(reason));

                    // Alternate between the explicit local network and the
                    // system default when establishing a connection fails.
                    // If we were already connected, binding was fine, so keep
                    // the same preference for the next attempt.
                    if (!connected) {
                        preferBound = !bound;
                    }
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

    private void logRoute(Network network, InetAddress destination) {
        ConnectivityManager manager =
                (ConnectivityManager) context.getSystemService(Context.CONNECTIVITY_SERVICE);
        LinkProperties properties =
                manager == null ? null : manager.getLinkProperties(network);

        StringBuilder route = new StringBuilder();
        if (properties != null) {
            if (properties.getInterfaceName() != null) {
                route.append(properties.getInterfaceName()).append(' ');
            }
            for (LinkAddress link : properties.getLinkAddresses()) {
                route.append(link.getAddress().getHostAddress())
                        .append('/')
                        .append(link.getPrefixLength())
                        .append(' ');
            }
        }
        route.append("-> ").append(destination.getHostAddress());

        String description = route.toString();
        if (description.equals(lastRoute)) {
            return;
        }
        lastRoute = description;
        Log.i(TAG, "using local network " + description);
    }

    private Network findNetworkFor(InetAddress destination) {
        if (destination.isLoopbackAddress()) {
            return null;
        }

        ConnectivityManager manager =
                (ConnectivityManager) context.getSystemService(Context.CONNECTIVITY_SERVICE);
        if (manager == null) {
            return null;
        }

        Network best = null;
        int bestScore = -1;

        try {
            for (Network network : manager.getAllNetworks()) {
                NetworkCapabilities capabilities = manager.getNetworkCapabilities(network);
                if (capabilities == null) {
                    continue;
                }

                LinkProperties properties = manager.getLinkProperties(network);
                if (properties == null) {
                    continue;
                }

                boolean subnetMatch = false;
                for (LinkAddress link : properties.getLinkAddresses()) {
                    if (sameSubnet(link, destination)) {
                        subnetMatch = true;
                        break;
                    }
                }

                int score = subnetMatch ? 100 : 0;
                if (capabilities.hasTransport(NetworkCapabilities.TRANSPORT_WIFI)) {
                    score += 10;
                } else if (capabilities.hasTransport(NetworkCapabilities.TRANSPORT_ETHERNET)) {
                    score += 8;
                } else if (!subnetMatch) {
                    continue;
                }

                if (score > bestScore) {
                    bestScore = score;
                    best = network;
                }
            }
        } catch (RuntimeException e) {
            Log.w(TAG, "could not enumerate networks: " + e);
        }

        return best;
    }

    private static boolean sameSubnet(LinkAddress link, InetAddress destination) {
        InetAddress local = link.getAddress();
        if (!(local instanceof Inet4Address) || !(destination instanceof Inet4Address)) {
            return false;
        }

        int prefix = link.getPrefixLength();
        if (prefix < 0 || prefix > 32) {
            return false;
        }

        int mask = prefix == 0 ? 0 : 0xFFFFFFFF << (32 - prefix);
        return (toInt(local) & mask) == (toInt(destination) & mask);
    }

    private static int toInt(InetAddress address) {
        byte[] bytes = address.getAddress();
        return ((bytes[0] & 0xff) << 24)
                | ((bytes[1] & 0xff) << 16)
                | ((bytes[2] & 0xff) << 8)
                | (bytes[3] & 0xff);
    }

    private static String hintFor(String reason) {
        if ("connection refused".equals(reason)) {
            return " (sender not listening?)";
        }
        if ("timed out".equals(reason)) {
            return " (firewall/VLAN?)";
        }
        if ("no route to host".equals(reason) || "network unreachable".equals(reason)) {
            return " (different network?)";
        }
        return "";
    }

    private static String describe(IOException e) {
        if (e instanceof java.net.SocketTimeoutException) {
            return "timed out";
        }
        if (e instanceof java.net.NoRouteToHostException) {
            return "no route to host";
        }
        if (e instanceof java.net.UnknownHostException) {
            return "unknown host";
        }

        String message = e.getMessage();
        if (message == null || message.trim().isEmpty()) {
            return e.getClass().getSimpleName();
        }
        message = message.trim();
        String lower = message.toLowerCase(java.util.Locale.US);

        if (e instanceof java.net.ConnectException) {
            if (lower.contains("econnrefused") || lower.contains("connection refused")) {
                return "connection refused";
            }
            if (lower.contains("etimedout")) {
                return "timed out";
            }
            return "connection failed";
        }
        if (e instanceof java.net.SocketException) {
            if (lower.contains("enetunreach")) {
                return "network unreachable";
            }
            if (lower.contains("ehostunreach") || lower.contains("enounroute")) {
                return "host unreachable";
            }
        }

        int newline = message.indexOf('\n');
        if (newline > 0) {
            message = message.substring(0, newline);
        }
        if (message.length() > 90) {
            message = message.substring(0, 90) + "...";
        }
        return message;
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
