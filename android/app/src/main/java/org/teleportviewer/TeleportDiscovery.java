package org.teleportviewer;

import android.content.Context;
import android.net.wifi.WifiManager;
import android.os.Handler;
import android.os.Looper;
import android.util.Log;

import org.json.JSONObject;

import java.io.IOException;
import java.net.DatagramPacket;
import java.net.Inet4Address;
import java.net.InetAddress;
import java.net.InetSocketAddress;
import java.net.MulticastSocket;
import java.net.NetworkInterface;
import java.net.SocketException;
import java.net.SocketTimeoutException;
import java.nio.charset.StandardCharsets;
import java.util.ArrayList;
import java.util.Collections;
import java.util.Comparator;
import java.util.List;
import java.util.Map;
import java.util.concurrent.ConcurrentHashMap;

/**
 * Receives OBS Teleport announcements from the multicast group used by the
 * plugin (239.255.255.250:9999) and exposes them as a live list of sources.
 */
public final class TeleportDiscovery {
    private static final String TAG = "TeleportDiscovery";
    public static final String GROUP = "239.255.255.250";
    public static final int PORT = 9999;
    private static final long EXPIRE_MS = 5000;
    private static final long NOTIFY_INTERVAL_MS = 500;

    public interface Listener {
        void onSources(List<Source> sources);

        void onError(String message);
    }

    public static final class Source {
        public final String name;
        public final String host;
        public final int port;
        public final boolean audioVideo;
        public final String version;
        public volatile long lastSeen;

        Source(String name, String host, int port, boolean audioVideo, String version) {
            this.name = name;
            this.host = host;
            this.port = port;
            this.audioVideo = audioVideo;
            this.version = version;
        }

        String key() {
            return host + ":" + port + "/" + name;
        }

        public String detail() {
            String kind = audioVideo ? "video + audio" : "video";
            String suffix = version.isEmpty() ? "" : "   v" + version;
            return host + ":" + port + "   " + kind + suffix;
        }
    }

    private final Context context;
    private final Listener listener;
    private final Handler mainHandler = new Handler(Looper.getMainLooper());
    private final Map<String, Source> sources = new ConcurrentHashMap<>();

    private volatile boolean running;
    private Thread thread;
    private MulticastSocket socket;
    private WifiManager.MulticastLock multicastLock;

    public TeleportDiscovery(Context context, Listener listener) {
        this.context = context.getApplicationContext();
        this.listener = listener;
    }

    public void start() {
        if (running) {
            return;
        }

        sources.clear();
        running = true;
        acquireMulticastLock();

        thread = new Thread(this::loop, "teleport-discovery");
        thread.setDaemon(true);
        thread.start();
    }

    public void stop() {
        running = false;

        MulticastSocket current = socket;
        if (current != null) {
            current.close();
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

        releaseMulticastLock();
    }

    public void restart() {
        stop();
        start();
    }

    private void loop() {
        List<NetworkInterface> joined = new ArrayList<>();
        MulticastSocket socket = null;

        try {
            socket = new MulticastSocket(null);
            socket.setReuseAddress(true);
            socket.bind(new InetSocketAddress(PORT));
            socket.setSoTimeout(500);
            this.socket = socket;

            InetAddress group = InetAddress.getByName(GROUP);
            InetSocketAddress groupAddress = new InetSocketAddress(group, PORT);

            for (NetworkInterface networkInterface : Collections.list(NetworkInterface.getNetworkInterfaces())) {
                if (!networkInterface.isUp()) {
                    continue;
                }
                boolean hasIpv4 = false;
                for (InetAddress address : Collections.list(networkInterface.getInetAddresses())) {
                    if (address instanceof Inet4Address) {
                        hasIpv4 = true;
                        break;
                    }
                }
                if (!hasIpv4) {
                    continue;
                }
                if (!networkInterface.isLoopback() && !networkInterface.supportsMulticast()) {
                    continue;
                }

                try {
                    socket.joinGroup(groupAddress, networkInterface);
                    joined.add(networkInterface);
                    Log.d(TAG, "joined " + GROUP + " on " + networkInterface.getName());
                } catch (IOException e) {
                    Log.d(TAG, "could not join on " + networkInterface.getName() + ": " + e);
                }
            }

            if (joined.isEmpty()) {
                reportError("No multicast-capable network interface. Connect to Wi-Fi.");
            }

            byte[] buffer = new byte[2048];
            long lastNotify = 0;

            while (running) {
                DatagramPacket packet = new DatagramPacket(buffer, buffer.length);
                try {
                    socket.receive(packet);
                    handleAnnouncement(packet);
                } catch (SocketTimeoutException ignored) {
                    // Periodic prune/notify below.
                } catch (IOException e) {
                    if (running) {
                        reportError("Discovery failed: " + e.getMessage());
                    }
                    break;
                }

                long now = System.currentTimeMillis();
                prune(now);
                if (now - lastNotify >= NOTIFY_INTERVAL_MS) {
                    lastNotify = now;
                    notifySources();
                }
            }
        } catch (IOException e) {
            if (running) {
                reportError("Discovery failed: " + e.getMessage());
            }
            Log.w(TAG, "discovery stopped", e);
        } finally {
            if (socket != null) {
                try {
                    socket.close();
                } catch (RuntimeException ignored) {
                    // Already closed.
                }
            }
            this.socket = null;
            notifySources();
        }
    }

    private void handleAnnouncement(DatagramPacket packet) {
        InetAddress address = packet.getAddress();
        if (address == null) {
            return;
        }

        try {
            String json = new String(
                    packet.getData(),
                    packet.getOffset(),
                    packet.getLength(),
                    StandardCharsets.UTF_8);
            JSONObject object = new JSONObject(json);

            int port = object.optInt("Port", 0);
            if (port <= 0 || port > 65535) {
                return;
            }

            String host = address.getHostAddress();
            String name = object.optString("Name", "").trim();
            if (name.isEmpty()) {
                name = host;
            }

            Source source = new Source(
                    name,
                    host,
                    port,
                    object.optBoolean("AudioAndVideo", false),
                    object.optString("Version", ""));
            source.lastSeen = System.currentTimeMillis();
            sources.put(source.key(), source);
        } catch (Exception e) {
            Log.d(TAG, "ignoring malformed announcement: " + e);
        }
    }

    private void prune(long now) {
        for (Map.Entry<String, Source> entry : sources.entrySet()) {
            if (now - entry.getValue().lastSeen > EXPIRE_MS) {
                sources.remove(entry.getKey());
            }
        }
    }

    private void notifySources() {
        List<Source> list = new ArrayList<>(sources.values());
        Collections.sort(list, new Comparator<Source>() {
            @Override
            public int compare(Source left, Source right) {
                int byName = left.name.compareToIgnoreCase(right.name);
                if (byName != 0) {
                    return byName;
                }
                return left.host.compareTo(right.host);
            }
        });

        final List<Source> snapshot = Collections.unmodifiableList(list);
        mainHandler.post(new Runnable() {
            @Override
            public void run() {
                listener.onSources(snapshot);
            }
        });
    }

    private void reportError(String message) {
        Log.w(TAG, message);
        final String text = message;
        mainHandler.post(new Runnable() {
            @Override
            public void run() {
                listener.onError(text);
            }
        });
    }

    private void acquireMulticastLock() {
        try {
            WifiManager wifiManager =
                    (WifiManager) context.getSystemService(Context.WIFI_SERVICE);
            if (wifiManager != null) {
                multicastLock = wifiManager.createMulticastLock("teleport-viewer");
                multicastLock.setReferenceCounted(false);
                multicastLock.acquire();
                Log.d(TAG, "multicast lock acquired");
            }
        } catch (SecurityException | UnsupportedOperationException e) {
            Log.w(TAG, "could not acquire multicast lock", e);
        }
    }

    private void releaseMulticastLock() {
        WifiManager.MulticastLock lock = multicastLock;
        multicastLock = null;
        if (lock != null) {
            try {
                if (lock.isHeld()) {
                    lock.release();
                }
            } catch (RuntimeException e) {
                Log.d(TAG, "could not release multicast lock: " + e);
            }
        }
    }
}
