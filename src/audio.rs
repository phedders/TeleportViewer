//! Audio playback.
//!
//! Incoming audio is raw PCM (usually `AUDIO_FORMAT_FLOAT`), while the output
//! device has its own rate and channel count. This module converts sample
//! formats, maps channels, resamples with linear interpolation and feeds a
//! small ring buffer that the cpal callback drains.
//!
//! Audio is best-effort: if no output device is available the viewer keeps
//! showing video and logs a warning.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use anyhow::{anyhow, bail, Context, Result};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, SampleFormat, SizedSample, Stream, StreamConfig};

use crate::protocol::{AudioFormat, WaveHeader};

/// Maximum amount of audio buffered ahead of playback (~4 seconds).
const MAX_BUFFER_SECONDS: usize = 4;

pub struct AudioPlayer {
    _stream: Stream,
    ring: Arc<Mutex<VecDeque<f32>>>,
    out_rate: u32,
    out_channels: usize,
    resampler: Resampler,
    last_input: Option<(AudioFormat, u32, usize)>,
}

impl AudioPlayer {
    /// Open the default output device and start playback.
    pub fn new() -> Result<Self> {
        let host = cpal::default_host();
        let device = host
            .default_output_device()
            .ok_or_else(|| anyhow!("no default audio output device"))?;
        let supported = device
            .default_output_config()
            .context("querying default output config")?;
        let sample_format = supported.sample_format();
        let config: StreamConfig = supported.into();

        let out_rate = config.sample_rate.0;
        let out_channels = usize::from(config.channels);
        let ring = Arc::new(Mutex::new(VecDeque::new()));
        let stream = build_stream(&device, &config, sample_format, &ring)?;
        stream.play().context("starting audio output stream")?;

        log::info!(
            "audio output: {} Hz, {} channel(s), {sample_format:?}",
            out_rate,
            out_channels
        );

        Ok(Self {
            _stream: stream,
            ring,
            out_rate,
            out_channels,
            resampler: Resampler::default(),
            last_input: None,
        })
    }

    /// Queue one WAVE packet for playback.
    pub fn push_packet(&mut self, header: &WaveHeader, data: &[u8]) -> Result<()> {
        let format = header
            .audio_format()
            .filter(|f| *f != AudioFormat::Unknown)
            .ok_or_else(|| anyhow!("unsupported audio format {}", header.format))?;
        let channels = header.channels();
        let rate = header.sample_rate();

        if channels == 0 || channels > 64 {
            bail!("invalid audio channel count {channels}");
        }
        if !(8_000..=384_000).contains(&rate) {
            bail!("invalid sample rate {rate}");
        }

        if self.last_input != Some((format, rate, channels)) {
            log::info!(
                "audio input: {rate} Hz, {channels} channel(s), {:?}",
                format
            );
            self.last_input = Some((format, rate, channels));
        }

        let pcm = decode_pcm(format, data, channels)?;
        let converted =
            self.resampler
                .process(&pcm, rate, channels, self.out_rate, self.out_channels);

        let cap = self.out_rate as usize * self.out_channels * MAX_BUFFER_SECONDS;

        let mut ring = self.ring.lock().unwrap_or_else(|e| e.into_inner());
        ring.extend(converted);
        if ring.len() > cap {
            let excess = ring.len() - cap;
            ring.drain(..excess);
        }

        Ok(())
    }

    /// Drop any queued audio, for example when switching sources.
    pub fn flush(&self) {
        let mut ring = self.ring.lock().unwrap_or_else(|e| e.into_inner());
        ring.clear();
    }
}

fn build_stream(
    device: &cpal::Device,
    config: &StreamConfig,
    format: SampleFormat,
    ring: &Arc<Mutex<VecDeque<f32>>>,
) -> Result<Stream> {
    match format {
        SampleFormat::F32 => build_stream_typed::<f32>(device, config, ring),
        SampleFormat::I16 => build_stream_typed::<i16>(device, config, ring),
        SampleFormat::U16 => build_stream_typed::<u16>(device, config, ring),
        SampleFormat::I32 => build_stream_typed::<i32>(device, config, ring),
        other => bail!("unsupported output sample format {other:?}"),
    }
}

fn build_stream_typed<T>(
    device: &cpal::Device,
    config: &StreamConfig,
    ring: &Arc<Mutex<VecDeque<f32>>>,
) -> Result<Stream>
where
    T: SizedSample + FromSample<f32>,
{
    let ring = Arc::clone(ring);
    device
        .build_output_stream(
            config,
            move |data: &mut [T], _: &cpal::OutputCallbackInfo| {
                let mut ring = ring.lock().unwrap_or_else(|e| e.into_inner());
                for sample in data.iter_mut() {
                    let value = ring.pop_front().unwrap_or(0.0);
                    *sample = T::from_sample(value);
                }
            },
            |err| log::warn!("audio stream error: {err}"),
            None,
        )
        .context("building audio output stream")
}

/// Decode PCM into interleaved `f32` samples in `[-1.0, 1.0]`.
pub fn decode_pcm(format: AudioFormat, data: &[u8], channels: usize) -> Result<Vec<f32>> {
    let bytes_per_sample = format.bytes_per_sample();
    if bytes_per_sample == 0 {
        bail!("unknown audio sample format");
    }
    if channels == 0 {
        bail!("zero audio channels");
    }
    if data.len() % bytes_per_sample != 0 {
        bail!(
            "audio payload of {} bytes is not aligned to {bytes_per_sample}-byte samples",
            data.len()
        );
    }

    let samples = data.len() / bytes_per_sample;
    if samples % channels != 0 {
        bail!("audio payload has a partial frame ({samples} samples, {channels} channels)");
    }
    let frames = samples / channels;

    let mut out = vec![0.0f32; samples];
    if format.is_planar() {
        for channel in 0..channels {
            for frame in 0..frames {
                out[frame * channels + channel] =
                    decode_sample(format, data, channel * frames + frame);
            }
        }
    } else {
        for (i, sample) in out.iter_mut().enumerate() {
            *sample = decode_sample(format, data, i);
        }
    }

    Ok(out)
}

fn decode_sample(format: AudioFormat, data: &[u8], index: usize) -> f32 {
    match format {
        AudioFormat::U8 | AudioFormat::U8Planar => (f32::from(data[index]) - 128.0) / 128.0,
        AudioFormat::S16 | AudioFormat::S16Planar => {
            let offset = index * 2;
            i16::from_le_bytes([data[offset], data[offset + 1]]) as f32 / 32_768.0
        }
        AudioFormat::S32 | AudioFormat::S32Planar => {
            let offset = index * 4;
            i32::from_le_bytes([
                data[offset],
                data[offset + 1],
                data[offset + 2],
                data[offset + 3],
            ]) as f32
                / 2_147_483_648.0
        }
        AudioFormat::F32 | AudioFormat::F32Planar => {
            let offset = index * 4;
            f32::from_le_bytes([
                data[offset],
                data[offset + 1],
                data[offset + 2],
                data[offset + 3],
            ])
        }
        AudioFormat::Unknown => 0.0,
    }
}

/// Converts input frames (rate and channel count) to the output device format.
#[derive(Default)]
struct Resampler {
    pos: f64,
    step: f64,
    prev: Option<Vec<f32>>,
    in_rate: u32,
    in_channels: usize,
    out_channels: usize,
}

impl Resampler {
    fn process(
        &mut self,
        input: &[f32],
        in_rate: u32,
        in_channels: usize,
        out_rate: u32,
        out_channels: usize,
    ) -> Vec<f32> {
        if in_rate == 0 || in_channels == 0 || out_rate == 0 || out_channels == 0 {
            return Vec::new();
        }

        if self.in_rate != in_rate
            || self.in_channels != in_channels
            || self.out_channels != out_channels
        {
            self.in_rate = in_rate;
            self.in_channels = in_channels;
            self.out_channels = out_channels;
            self.step = f64::from(in_rate) / f64::from(out_rate);
            self.pos = 1.0;
            self.prev = None;
        }

        let frames = input.len() / in_channels;
        if frames == 0 {
            return Vec::new();
        }

        // Channel-map first, so the resampler only deals with output channels.
        let mut mapped = vec![0.0f32; frames * out_channels];
        for frame in 0..frames {
            let src = &input[frame * in_channels..(frame + 1) * in_channels];
            let dst = &mut mapped[frame * out_channels..(frame + 1) * out_channels];
            map_frame(src, in_channels, dst, out_channels);
        }

        // `prev` is kept so interpolation is continuous across packets.
        let prev = match self.prev.take() {
            Some(prev) if prev.len() == out_channels => prev,
            _ => {
                self.pos = 1.0;
                mapped[..out_channels].to_vec()
            }
        };

        let last = frames as f64;
        let mut pos = self.pos;
        let estimated = (last * out_rate as f64 / in_rate as f64).ceil() as usize + 4;
        let mut out = Vec::with_capacity(estimated * out_channels);

        while pos <= last {
            let index = pos.floor() as isize;
            let fraction = (pos - index as f64) as f32;
            let next = (index + 1).min(frames as isize);

            for channel in 0..out_channels {
                let a = sample_at(index, channel, &prev, &mapped, frames, out_channels);
                let b = sample_at(next, channel, &prev, &mapped, frames, out_channels);
                out.push(a + (b - a) * fraction);
            }

            pos += self.step;
        }

        self.prev = Some(mapped[(frames - 1) * out_channels..].to_vec());
        self.pos = pos - last;
        out
    }
}

fn sample_at(
    index: isize,
    channel: usize,
    prev: &[f32],
    mapped: &[f32],
    frames: usize,
    out_channels: usize,
) -> f32 {
    if index < 0 {
        return prev[channel];
    }
    let index = index as usize;
    if index == 0 {
        prev[channel]
    } else {
        let frame = (index - 1).min(frames - 1);
        mapped[frame * out_channels + channel]
    }
}

fn map_frame(src: &[f32], in_channels: usize, dst: &mut [f32], out_channels: usize) {
    match out_channels {
        1 => {
            if in_channels == 1 {
                dst[0] = src[0];
            } else {
                let sum: f32 = src.iter().take(in_channels).sum();
                dst[0] = sum / in_channels as f32;
            }
        }
        2 if in_channels == 1 => {
            dst[0] = src[0];
            dst[1] = src[0];
        }
        2 => {
            dst[0] = src[0];
            dst[1] = src.get(1).copied().unwrap_or(src[0]);
        }
        _ => {
            for (channel, sample) in dst.iter_mut().enumerate() {
                *sample = src.get(channel).copied().unwrap_or(0.0);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_interleaved_stereo_f32() {
        let samples = [0.0f32, 0.5, -0.5, 1.0];
        let data: Vec<u8> = samples.iter().flat_map(|s| s.to_le_bytes()).collect();
        let out = decode_pcm(AudioFormat::F32, &data, 2).unwrap();
        assert_eq!(out, samples);
    }

    #[test]
    fn decodes_planar_stereo_s16() {
        // L: 0, 16384 ; R: -16384, 32767
        let data = [
            0u8, 0, 0, 64, // L
            0, 192, 255, 127, // R
        ];
        let out = decode_pcm(AudioFormat::S16Planar, &data, 2).unwrap();
        assert_eq!(out, vec![0.0, -0.5, 0.5, 32767.0 / 32768.0]);
    }

    #[test]
    fn resampler_preserves_length_for_same_rate() {
        let mut resampler = Resampler::default();
        let input: Vec<f32> = (0..480).map(|i| (i as f32 / 480.0).sin()).collect();
        let out = resampler.process(&input, 48_000, 1, 48_000, 1);
        assert_eq!(out.len(), input.len());
    }

    #[test]
    fn resampler_doubles_for_24k_to_48k() {
        let mut resampler = Resampler::default();
        let input = vec![0.25f32; 240];
        let out = resampler.process(&input, 24_000, 1, 48_000, 1);
        assert!((475..=485).contains(&out.len()), "len = {}", out.len());
        assert!(out.iter().all(|s| (*s - 0.25).abs() < 1e-6));
    }

    #[test]
    fn mono_is_duplicated_to_stereo() {
        let mut resampler = Resampler::default();
        let out = resampler.process(&[0.5, -0.5], 48_000, 1, 48_000, 2);
        assert_eq!(out, vec![0.5, 0.5, -0.5, -0.5]);
    }
}
