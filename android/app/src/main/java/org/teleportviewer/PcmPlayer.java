package org.teleportviewer;

import android.media.AudioAttributes;
import android.media.AudioFormat;
import android.media.AudioTrack;
import android.util.Log;

/**
 * Plays the raw PCM carried in Teleport WAVE packets.
 *
 * Handles every libobs sample format, converts to interleaved float and writes
 * to an {@link AudioTrack} in streaming mode. Audio is best effort: a failure
 * disables audio but never stops video.
 */
final class PcmPlayer {
    private static final String TAG = "TeleportAudio";
    private static final int MAX_FRAMES = 1 << 20;

    private AudioTrack track;
    private int trackRate = -1;
    private int trackChannels = -1;
    private boolean broken;

    synchronized void write(int format, int sampleRate, int speakers, int frames, byte[] data) {
        if (broken || !valid(format, sampleRate, speakers, frames, data)) {
            return;
        }

        int channels = speakers == 1 ? 1 : 2;
        try {
            if (track == null || trackRate != sampleRate || trackChannels != channels) {
                open(sampleRate, channels);
            }

            float[] samples = decode(format, data, speakers, frames, channels);
            if (samples == null || samples.length == 0) {
                return;
            }

            int written = track.write(samples, 0, samples.length, AudioTrack.WRITE_BLOCKING);
            if (written < 0) {
                Log.w(TAG, "AudioTrack.write returned " + written);
            }
        } catch (RuntimeException e) {
            broken = true;
            release();
            Log.w(TAG, "audio disabled: " + e);
        }
    }

    synchronized void release() {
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

        release();
        track = next;
        trackRate = sampleRate;
        trackChannels = channels;
        Log.i(TAG, "audio output: " + sampleRate + " Hz, " + channels + " ch");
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
            case 1:
            case 2:
                return 1;
            case 3:
            case 4:
                return 2;
            case 5:
            case 6:
            case 7:
            case 8:
                return 4;
            default:
                return 0;
        }
    }

    private static float[] decode(
            int format, byte[] data, int speakers, int frames, int outChannels) {
        boolean planar = format == 2 || format == 4 || format == 6 || format == 8;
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
            case 2: // u8 planar
                return ((data[offset] & 0xff) - 128) / 128f;
            case 3: // s16
            case 4: // s16 planar
                return (short) ((data[offset] & 0xff) | (data[offset + 1] << 8)) / 32768f;
            case 5: // s32
            case 6: // s32 planar
                return int32(data, offset) / 2147483648f;
            case 7: // f32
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
}
