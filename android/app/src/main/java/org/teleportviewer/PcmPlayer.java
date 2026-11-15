package org.teleportviewer;

import android.media.AudioAttributes;
import android.media.AudioFormat;
import android.media.AudioTrack;
import android.util.Log;

import java.util.ArrayDeque;

/**
 * Plays the raw PCM carried in Teleport WAVE packets.
 *
 * Packets are queued and written on a dedicated audio thread, so a slow or
 * full audio sink can never stall the TCP reader. The queue is capped by
 * duration; old audio is dropped to keep playback close to real time.
 */
final class PcmPlayer {
    private static final String TAG = "TeleportAudio";
    private static final int MAX_FRAMES = 1 << 20;

    private final ArrayDeque<AudioPacket> queue = new ArrayDeque<>();
    private final Thread worker;

    private volatile boolean running = true;
    private long maxQueueMs = 300;
    private long queuedMs;
    private AudioTrack track;
    private int trackRate = -1;
    private int trackChannels = -1;
    private boolean broken;

    PcmPlayer() {
        worker = new Thread(this::playbackLoop, "teleport-audio");
        worker.setDaemon(true);
        worker.start();
    }

    void setMaxQueueMs(long maxQueueMs) {
        synchronized (queue) {
            this.maxQueueMs = maxQueueMs;
        }
    }

    /** Queue one WAVE packet. Never blocks. */
    void enqueue(int format, int sampleRate, int speakers, int frames, byte[] data) {
        if (!running || broken || !valid(format, sampleRate, speakers, frames, data)) {
            return;
        }

        long durationMs = Math.max(1, frames * 1000L / sampleRate);
        AudioPacket packet =
                new AudioPacket(format, sampleRate, speakers, frames, data, durationMs);

        synchronized (queue) {
            if (!running) {
                return;
            }
            while (!queue.isEmpty() && queuedMs + durationMs > maxQueueMs) {
                queuedMs -= queue.removeFirst().durationMs;
            }
            queue.addLast(packet);
            queuedMs += durationMs;
            queue.notifyAll();
        }
    }

    /** Drop queued audio, for example after reconnecting. */
    void flush() {
        synchronized (queue) {
            queue.clear();
            queuedMs = 0;
        }
    }

    /** Stop the audio thread and release the device. */
    void close() {
        running = false;
        synchronized (queue) {
            queue.clear();
            queuedMs = 0;
            queue.notifyAll();
        }

        AudioTrack current = track;
        if (current != null) {
            try {
                current.pause();
            } catch (RuntimeException ignored) {
                // Already stopped.
            }
        }

        try {
            worker.join(800);
        } catch (InterruptedException e) {
            Thread.currentThread().interrupt();
        }

        releaseTrack();
    }

    private void playbackLoop() {
        while (running) {
            AudioPacket packet;
            synchronized (queue) {
                while (running && queue.isEmpty()) {
                    try {
                        queue.wait();
                    } catch (InterruptedException e) {
                        Thread.currentThread().interrupt();
                        return;
                    }
                }
                if (!running) {
                    return;
                }
                packet = queue.removeFirst();
                queuedMs -= packet.durationMs;
            }

            play(packet);
        }
    }

    private void play(AudioPacket packet) {
        if (broken || !running) {
            return;
        }

        int channels = packet.speakers == 1 ? 1 : 2;
        try {
            if (track == null
                    || trackRate != packet.sampleRate
                    || trackChannels != channels) {
                open(packet.sampleRate, channels);
            }

            float[] samples = decode(
                    packet.format,
                    packet.data,
                    packet.speakers,
                    packet.frames,
                    channels);
            if (samples == null || samples.length == 0) {
                return;
            }

            int written = track.write(samples, 0, samples.length, AudioTrack.WRITE_BLOCKING);
            if (written < 0) {
                Log.w(TAG, "AudioTrack.write returned " + written);
            }
        } catch (RuntimeException e) {
            broken = true;
            releaseTrack();
            Log.w(TAG, "audio disabled: " + e);
        }
    }

    private void open(int sampleRate, int channels) {
        int channelMask = channels == 1
                ? AudioFormat.CHANNEL_OUT_MONO
                : AudioFormat.CHANNEL_OUT_STEREO;

        int minBuffer = AudioTrack.getMinBufferSize(
                sampleRate, channelMask, AudioFormat.ENCODING_PCM_FLOAT);
        if (minBuffer <= 0) {
            minBuffer = sampleRate * channels * 4 / 4; // ~250 ms
        }
        int bufferSize = Math.max(minBuffer, 4096);

        AudioAttributes attributes = new AudioAttributes.Builder()
                .setUsage(AudioAttributes.USAGE_MEDIA)
                .setContentType(AudioAttributes.CONTENT_TYPE_MOVIE)
                .build();

        AudioFormat audioFormat = new AudioFormat.Builder()
                .setEncoding(AudioFormat.ENCODING_PCM_FLOAT)
                .setSampleRate(sampleRate)
                .setChannelMask(channelMask)
                .build();

        AudioTrack next = new AudioTrack.Builder()
                .setAudioAttributes(attributes)
                .setAudioFormat(audioFormat)
                .setBufferSizeInBytes(bufferSize)
                .setTransferMode(AudioTrack.MODE_STREAM)
                .build();

        if (next.getState() != AudioTrack.STATE_INITIALIZED) {
            next.release();
            throw new IllegalStateException("AudioTrack is not initialized");
        }

        try {
            next.play();
        } catch (RuntimeException e) {
            next.release();
            throw e;
        }

        releaseTrack();
        track = next;
        trackRate = sampleRate;
        trackChannels = channels;
        Log.i(TAG, "audio output: " + sampleRate + " Hz, " + channels + " ch");
    }

    private void releaseTrack() {
        AudioTrack current = track;
        track = null;
        trackRate = -1;
        trackChannels = -1;
        if (current != null) {
            try {
                current.pause();
                current.flush();
            } catch (RuntimeException ignored) {
                // Stream may already be stopped.
            }
            try {
                current.stop();
            } catch (RuntimeException ignored) {
                // Stream may already be stopped.
            }
            current.release();
        }
    }

    private static boolean valid(
            int format, int sampleRate, int speakers, int frames, byte[] data) {
        int bytesPerSample = bytesPerSample(format);
        if (bytesPerSample == 0) {
            return false;
        }
        if (sampleRate < 8000 || sampleRate > 384000) {
            return false;
        }
        if (speakers < 1 || speakers > 64) {
            return false;
        }
        if (frames < 1 || frames > MAX_FRAMES) {
            return false;
        }
        long expected = (long) frames * speakers * bytesPerSample;
        return data.length >= expected;
    }

    private static int bytesPerSample(int format) {
        switch (format) {
            case 1: // u8
            case 5: // u8 planar
                return 1;
            case 2: // s16
            case 6: // s16 planar
                return 2;
            case 3: // s32
            case 7: // s32 planar
            case 4: // f32
            case 8: // f32 planar
                return 4;
            default:
                return 0;
        }
    }

    private static float[] decode(
            int format, byte[] data, int speakers, int frames, int outChannels) {
        boolean planar = format >= 5 && format <= 8;
        float[] out = new float[frames * outChannels];

        for (int frame = 0; frame < frames; frame++) {
            if (outChannels == 1) {
                float sum = 0f;
                for (int channel = 0; channel < speakers; channel++) {
                    int index = planar ? channel * frames + frame : frame * speakers + channel;
                    sum += sample(format, data, index);
                }
                out[frame] = sum / speakers;
            } else if (speakers == 1) {
                float value = sample(format, data, frame);
                out[frame * 2] = value;
                out[frame * 2 + 1] = value;
            } else {
                out[frame * 2] = sample(format, data, frame * speakers);
                out[frame * 2 + 1] = sample(format, data, frame * speakers + 1);
            }
        }

        return out;
    }

    private static float sample(int format, byte[] data, int index) {
        int bytesPerSample = bytesPerSample(format);
        int offset = index * bytesPerSample;

        switch (format) {
            case 1: // u8
            case 5: // u8 planar
                return ((data[offset] & 0xff) - 128) / 128f;
            case 2: // s16
            case 6: // s16 planar
                return (short) ((data[offset] & 0xff) | (data[offset + 1] << 8)) / 32768f;
            case 3: // s32
            case 7: // s32 planar
                return int32(data, offset) / 2147483648f;
            case 4: // f32
            case 8: // f32 planar
                return Float.intBitsToFloat(int32(data, offset));
            default:
                return 0f;
        }
    }

    private static int int32(byte[] data, int offset) {
        return (data[offset] & 0xff)
                | ((data[offset + 1] & 0xff) << 8)
                | ((data[offset + 2] & 0xff) << 16)
                | ((data[offset + 3] & 0xff) << 24);
    }

    private static final class AudioPacket {
        final int format;
        final int sampleRate;
        final int speakers;
        final int frames;
        final byte[] data;
        final long durationMs;

        AudioPacket(
                int format,
                int sampleRate,
                int speakers,
                int frames,
                byte[] data,
                long durationMs) {
            this.format = format;
            this.sampleRate = sampleRate;
            this.speakers = speakers;
            this.frames = frames;
            this.data = data;
            this.durationMs = durationMs;
        }
    }
}
