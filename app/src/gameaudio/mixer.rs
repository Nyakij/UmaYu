//! Audio playback engine and mixer for game audio.
//!
//! Provides HCA/AWB/ACB decoding, software mixing with volume/fade/looping,
//! lock-free SPSC ring buffering, and real-time WASAPI output via `cpal`.

#![allow(dead_code)]

use std::cell::UnsafeCell;
use std::fs::File;
use std::io::{Cursor, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cridecoder::acb::AfsArchive;
use cridecoder::hca::HcaDecoder;

/// Cygames CriWare HCA global encryption key (`75923756697503` / `0x450F27812E7F`).
pub const CRIWARE_HCA_KEY: u64 = 75923756697503;

/// Length of the procedural track-transition chime.
const CHIME_DURATION_SECS: f32 = 0.16;

/// Attack portion of the chime envelope.
const CHIME_ATTACK_SECS: f32 = 0.012;

/// Peak gain of the chime, low enough to sit under the music.
const CHIME_PEAK_GAIN: f32 = 0.06;

/// Fixed starting pitch of the track-transition chime, in Hz.
const CHIME_START_FREQ_HZ: f32 = 520.0;

/// Length of the click-free fade applied after a transition swap or a seek.
const TRANSITION_FADE_SECS: f32 = 0.02;

/// Time the chime takes to fall from its start pitch to two thirds of it.
const CHIME_RAMP_SECS: f32 = 0.09;

/// Ratio between the chime's end and start pitch.
const CHIME_PITCH_RATIO: f32 = 2.0 / 3.0;

/// Maximum absolute varispeed rate allowed during vinyl scrubbing (`±4×`).
pub(crate) const VINYL_MAX_SCRUB_RATE: f32 = 4.0;
/// Seconds the platter takes to spin up or brake down after releasing a scrub.
const VINYL_RELEASE_RAMP_SECS: f32 = 0.15;
/// Proportional position-error pull window (seconds) keeping the playhead locked to the finger.
const VINYL_POS_TRACK_SECS: f32 = 0.045;
/// Rate slew-limit time constant (seconds) for responsive direct-drive scratch feel.
const VINYL_RATE_SLEW_SECS: f32 = 0.012;
/// Compact mixer chunk size while scrubbing for low-latency reversals.
const VINYL_SCRUB_CHUNK_FRAMES: usize = 512;
/// Maximum queued unread interleaved samples while scrubbing (~46 ms at 44.1 kHz).
const VINYL_MAX_RING_SAMPLES: usize = 2048 * STEREO_SAMPLES_PER_FRAME;
/// Worker sleep interval while vinyl DSP is active (ms).
const VINYL_ACTIVE_SLEEP_MS: u64 = 2;
/// Frequency of the subtle vintage turntable motor rumble, in Hz.
const VINYL_RUMBLE_FREQ_HZ: f32 = 55.0;
/// Duration of the soft stylus-touch micro-thump on grab, in seconds.
const VINYL_THUMP_DURATION_SECS: f32 = 0.022;
/// Frequency of the soft stylus-touch micro-thump, in Hz.
const VINYL_THUMP_FREQ_HZ: f32 = 95.0;
/// Non-zero default seed for the deterministic xorshift64* noise generator.
const VINYL_PRNG_SEED: u64 = 0x5EED_CAFE_BA5E_1979;

/// Operating state of the real-time vinyl turntable DSP processor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum VinylScrubMode {
    Inactive,
    Scrubbing,
    Releasing,
}

/// Zero-allocation real-time vintage turntable DSP for interactive vinyl scrubbing.
///
/// Runs exclusively on the mixer worker thread: provides fractional-frame forward/reverse
/// varispeed stereo playback, warm analog phono low-pass filtering, speed-reactive surface
/// hiss/crackle/motor rumble, a stylus-drop thump on grab, and a smooth spin-up/coast-down
/// ramp on release.
#[derive(Debug, Clone)]
pub(crate) struct VinylTurntableDsp {
    pub(crate) mode: VinylScrubMode,
    pub(crate) playhead_frame: f64,
    pub(crate) current_rate: f32,
    pub(crate) target_rate: f32,
    pub(crate) target_frame: f64,
    pub(crate) was_playing: bool,
    wet: f32,
    release_elapsed: f32,
    release_start_rate: f32,
    thump_phase: f32,
    thump_env: f32,
    lpf_l: f32,
    lpf_r: f32,
    hiss_lpf: f32,
    crackle_env: f32,
    rumble_phase: f32,
    prng: u64,
}

impl VinylTurntableDsp {
    pub(crate) const fn new() -> Self {
        Self {
            mode: VinylScrubMode::Inactive,
            playhead_frame: 0.0,
            current_rate: 0.0,
            target_rate: 0.0,
            target_frame: 0.0,
            was_playing: false,
            wet: 0.0,
            release_elapsed: 0.0,
            release_start_rate: 0.0,
            thump_phase: 0.0,
            thump_env: 0.0,
            lpf_l: 0.0,
            lpf_r: 0.0,
            hiss_lpf: 0.0,
            crackle_env: 0.0,
            rumble_phase: 0.0,
            prng: VINYL_PRNG_SEED,
        }
    }

    pub(crate) fn is_active(&self) -> bool {
        self.mode != VinylScrubMode::Inactive
    }

    pub(crate) fn reset(&mut self) {
        self.mode = VinylScrubMode::Inactive;
        self.current_rate = 0.0;
        self.target_rate = 0.0;
        self.wet = 0.0;
        self.release_elapsed = 0.0;
        self.release_start_rate = 0.0;
        self.thump_env = 0.0;
        self.lpf_l = 0.0;
        self.lpf_r = 0.0;
        self.hiss_lpf = 0.0;
        self.crackle_env = 0.0;
    }

    /// Starts a scrub session from `current_frame`, clamping safely within `max_frame`.
    pub(crate) fn start(&mut self, current_frame: f64, was_playing: bool, max_frame: f64) {
        let max_f = if max_frame.is_finite() {
            max_frame.max(0.0)
        } else {
            0.0
        };
        let pos = if current_frame.is_finite() {
            current_frame.clamp(0.0, max_f)
        } else {
            0.0
        };
        self.mode = VinylScrubMode::Scrubbing;
        self.playhead_frame = pos;
        self.target_frame = pos;
        self.was_playing = was_playing;
        self.current_rate = if was_playing { 0.85 } else { 0.0 };
        self.target_rate = 0.0;
        self.wet = 1.0;
        self.release_elapsed = 0.0;
        self.thump_phase = 0.0;
        self.thump_env = 1.0;
        self.lpf_l = 0.0;
        self.lpf_r = 0.0;
        self.crackle_env = 0.0;
    }

    /// Updates the drag target frame and signed velocity multiplier (`+` CW, `-` CCW).
    pub(crate) fn update(&mut self, target_frame: f64, velocity: f32, max_frame: f64) {
        if self.mode != VinylScrubMode::Scrubbing {
            return;
        }
        let max_f = if max_frame.is_finite() {
            max_frame.max(0.0)
        } else {
            0.0
        };
        if target_frame.is_finite() {
            self.target_frame = target_frame.clamp(0.0, max_f);
        }
        self.target_rate = if velocity.is_finite() {
            velocity.clamp(-VINYL_MAX_SCRUB_RATE, VINYL_MAX_SCRUB_RATE)
        } else {
            0.0
        };
    }

    /// Transitions into the smooth motor spin-up or coast-down ramp back to normal playback.
    pub(crate) fn end(&mut self, target_frame: f64, max_frame: f64) {
        if self.mode != VinylScrubMode::Scrubbing {
            return;
        }
        let max_f = if max_frame.is_finite() {
            max_frame.max(0.0)
        } else {
            0.0
        };
        if target_frame.is_finite() {
            self.target_frame = target_frame.clamp(0.0, max_f);
        }
        self.mode = VinylScrubMode::Releasing;
        self.release_elapsed = 0.0;
        self.release_start_rate = self.current_rate;
        self.target_rate = if self.was_playing { 1.0 } else { 0.0 };
    }

    /// Fast deterministic xorshift64* PRNG returning a sample in `[-1.0, 1.0]`.
    #[inline]
    fn next_noise(&mut self) -> f32 {
        let mut x = self.prng;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.prng = x;
        let v = x.wrapping_mul(0x2545_F491_4F6C_DD1D);
        ((v >> 40) as f32 / (1u32 << 23) as f32) - 1.0
    }

    /// Renders `frames` stereo interleaved frames from `samples` into `out` with zero allocations.
    ///
    /// Returns `(generated_samples, finished_release)`.
    pub(crate) fn render(
        &mut self,
        samples: &[f32],
        sample_rate: u32,
        volume: f32,
        frames: usize,
        out: &mut [f32],
    ) -> (usize, bool) {
        if self.mode == VinylScrubMode::Inactive
            || sample_rate == 0
            || samples.len() < STEREO_SAMPLES_PER_FRAME
            || frames == 0
        {
            return (0, false);
        }

        let max_frame = (samples.len() / STEREO_SAMPLES_PER_FRAME).saturating_sub(1) as f64;
        let sr = sample_rate as f32;
        let dt = 1.0 / sr;
        let slew_alpha = 1.0 - (-dt / VINYL_RATE_SLEW_SECS).exp();
        let pos_kp = 1.0 / (VINYL_POS_TRACK_SECS * sr);
        let safe_vol = if volume.is_finite() {
            volume.clamp(0.0, 3.0)
        } else {
            1.0
        };
        let thump_decay = (-dt / (VINYL_THUMP_DURATION_SECS * 0.35)).exp();
        let rumble_inc = VINYL_RUMBLE_FREQ_HZ / sr;
        let out_frames = frames.min(out.len() / STEREO_SAMPLES_PER_FRAME);

        let mut finished_release = false;

        for frame_idx in 0..out_frames {
            // 1. Update target and slew-limited signed playback rate.
            let desired_rate = match self.mode {
                VinylScrubMode::Scrubbing => {
                    let err = self.target_frame - self.playhead_frame;
                    let corr = (err * f64::from(pos_kp)) as f32;
                    (self.target_rate + corr).clamp(-VINYL_MAX_SCRUB_RATE, VINYL_MAX_SCRUB_RATE)
                }
                VinylScrubMode::Releasing => {
                    self.release_elapsed += dt;
                    let t = (self.release_elapsed / VINYL_RELEASE_RAMP_SECS).clamp(0.0, 1.0);
                    // Cubic ease-out mimics turntable platter motor torque.
                    let eased = 1.0 - (1.0 - t).powi(3);
                    self.wet = (1.0 - eased).max(0.0);
                    if t >= 1.0 {
                        finished_release = true;
                    }
                    self.release_start_rate + (self.target_rate - self.release_start_rate) * eased
                }
                VinylScrubMode::Inactive => 0.0,
            };

            if self.mode == VinylScrubMode::Releasing {
                self.current_rate = desired_rate;
            } else {
                self.current_rate += (desired_rate - self.current_rate) * slew_alpha;
            }

            // 2. Sample stereo PCM with fractional linear interpolation.
            let (raw_l, raw_r) = sample_stereo_lerp(samples, self.playhead_frame);

            // 3. Advance playhead safely within track bounds.
            let prev_frame = self.playhead_frame;
            self.playhead_frame =
                (self.playhead_frame + f64::from(self.current_rate)).clamp(0.0, max_frame);
            let moving = (self.playhead_frame - prev_frame).abs() > 1e-5;
            let abs_speed = if moving { self.current_rate.abs() } else { 0.0 };

            // Attenuate held DC sample when braked under the finger.
            let brake_gain = if self.mode == VinylScrubMode::Scrubbing && abs_speed < 0.08 {
                (abs_speed / 0.08).clamp(0.18, 1.0)
            } else {
                1.0
            };

            // 4. Warm analog phono 1-pole low-pass filter (cutoff scales with speed).
            let cutoff_hz = (2600.0 + abs_speed.min(4.0) * 2400.0).min(sr * 0.42);
            let lpf_coeff = 1.0 - (-std::f32::consts::TAU * cutoff_hz * dt).exp();
            let dry_l = raw_l * brake_gain;
            let dry_r = raw_r * brake_gain;
            self.lpf_l += (dry_l - self.lpf_l) * lpf_coeff;
            self.lpf_r += (dry_r - self.lpf_r) * lpf_coeff;
            let mut sig_l = dry_l * (1.0 - self.wet) + self.lpf_l * self.wet;
            let mut sig_r = dry_r * (1.0 - self.wet) + self.lpf_r * self.wet;

            // 5. Speed-reactive vinyl hiss, crackle/pops, stylus friction & motor rumble.
            if self.wet > 0.001 {
                let speed_norm = (abs_speed / VINYL_MAX_SCRUB_RATE).clamp(0.0, 1.0);
                let white = self.next_noise();
                self.hiss_lpf += (white - self.hiss_lpf) * 0.14;

                let hiss = self.hiss_lpf * (0.005 + 0.022 * speed_norm);
                // Sparse pops: probability grows slightly as the needle whips faster.
                let pop_chance = 0.00055 + 0.0028 * speed_norm;
                let trigger = self.next_noise().abs();
                if trigger > 1.0 - pop_chance {
                    self.crackle_env = 0.08 + 0.14 * speed_norm;
                } else {
                    self.crackle_env *= 0.88;
                }
                let crackle = white * self.crackle_env;

                self.rumble_phase += rumble_inc;
                if self.rumble_phase >= 1.0 {
                    self.rumble_phase -= 1.0;
                }
                let rumble = (self.rumble_phase * std::f32::consts::TAU).sin()
                    * (0.004 + 0.009 * speed_norm);

                let thump = if self.thump_env > 0.001 {
                    self.thump_phase += VINYL_THUMP_FREQ_HZ / sr;
                    if self.thump_phase >= 1.0 {
                        self.thump_phase -= 1.0;
                    }
                    let s = (self.thump_phase * std::f32::consts::TAU).sin() * self.thump_env * 0.09;
                    self.thump_env *= thump_decay;
                    s
                } else {
                    0.0
                };

                let fx = (hiss + crackle + rumble + thump) * self.wet;
                // Slight stereo offset on the surface noise gives it vintage cartridge width.
                sig_l += fx;
                sig_r += fx * 0.92;
            }

            let out_l = (sig_l * safe_vol).clamp(-1.0, 1.0);
            let out_r = (sig_r * safe_vol).clamp(-1.0, 1.0);
            out[frame_idx * STEREO_SAMPLES_PER_FRAME] =
                if out_l.is_finite() { out_l } else { 0.0 };
            out[frame_idx * STEREO_SAMPLES_PER_FRAME + 1] =
                if out_r.is_finite() { out_r } else { 0.0 };

            if finished_release {
                self.mode = VinylScrubMode::Inactive;
                self.wet = 0.0;
                self.current_rate = self.target_rate;
                return ((frame_idx + 1) * STEREO_SAMPLES_PER_FRAME, true);
            }
        }

        (out_frames * STEREO_SAMPLES_PER_FRAME, finished_release)
    }
}

/// Linearly interpolates a stereo interleaved PCM buffer at fractional `frame_pos`.
#[inline]
fn sample_stereo_lerp(samples: &[f32], frame_pos: f64) -> (f32, f32) {
    let total_frames = samples.len() / STEREO_SAMPLES_PER_FRAME;
    if total_frames == 0 || !frame_pos.is_finite() {
        return (0.0, 0.0);
    }
    let max_idx = total_frames - 1;
    let clamped = frame_pos.clamp(0.0, max_idx as f64);
    let i0 = clamped.floor() as usize;
    let i1 = (i0 + 1).min(max_idx);
    let frac = (clamped - i0 as f64) as f32;
    let base0 = i0 * STEREO_SAMPLES_PER_FRAME;
    let base1 = i1 * STEREO_SAMPLES_PER_FRAME;
    let l = samples[base0] + (samples[base1] - samples[base0]) * frac;
    let r = samples[base0 + 1] + (samples[base1 + 1] - samples[base0 + 1]) * frac;
    (l, r)
}

/// Returns the active stereo PCM slice (track or live oke accompaniment) for scrubbing.
fn current_scrub_samples<'a>(
    track: &'a Option<DecodedAudio>,
    live: &'a Option<LivePerformance>,
) -> Option<&'a [f32]> {
    if let Some(t) = track {
        (t.samples.len() >= STEREO_SAMPLES_PER_FRAME).then_some(t.samples.as_slice())
    } else if let Some(l) = live {
        (l.oke_audio.samples.len() >= STEREO_SAMPLES_PER_FRAME)
            .then_some(l.oke_audio.samples.as_slice())
    } else {
        None
    }
}

/// Triangle-wave chime voice: a short pitch-swept blip layered onto the mix on a track switch.
struct ChimeVoice {
    active: bool,
    elapsed: f32,
    start_freq: f32,
    phase: f32,
}

impl ChimeVoice {
    const fn new() -> Self {
        Self {
            active: false,
            elapsed: 0.0,
            start_freq: CHIME_START_FREQ_HZ,
            phase: 0.0,
        }
    }

    /// Starts the chime at its fixed pitch.
    fn trigger(&mut self) {
        self.start_freq = CHIME_START_FREQ_HZ;
        self.elapsed = 0.0;
        self.phase = 0.0;
        self.active = true;
    }

    /// One mono sample of the chime and advances it; `0.0` when the voice is idle.
    fn next_sample(&mut self, sample_rate: u32) -> f32 {
        if !self.active || sample_rate == 0 {
            return 0.0;
        }
        let t = self.elapsed;
        if t >= CHIME_DURATION_SECS {
            self.active = false;
            return 0.0;
        }

        let ratio = (t / CHIME_RAMP_SECS).clamp(0.0, 1.0);
        let freq = self.start_freq * CHIME_PITCH_RATIO.powf(ratio);
        self.phase += freq / sample_rate as f32;
        if self.phase >= 1.0 {
            self.phase -= 1.0;
        }
        let triangle = 4.0 * (self.phase - 0.5).abs() - 1.0;

        // Exponential envelope: fast attack, then a decay to (almost) silence.
        let gain = if t < CHIME_ATTACK_SECS {
            let k = t / CHIME_ATTACK_SECS;
            ChimeVoice::lerp_exp(0.0001, CHIME_PEAK_GAIN, k)
        } else {
            let k = (t - CHIME_ATTACK_SECS) / (CHIME_DURATION_SECS - CHIME_ATTACK_SECS);
            ChimeVoice::lerp_exp(CHIME_PEAK_GAIN, 0.0001, k)
        };

        self.elapsed += 1.0 / sample_rate as f32;
        triangle * gain
    }

    /// Exponential interpolation between two positive gains (`k` in `0.0..=1.0`).
    fn lerp_exp(from: f32, to: f32, k: f32) -> f32 {
        let k = k.clamp(0.0, 1.0);
        (from.ln() + (to.ln() - from.ln()) * k).exp()
    }
}

/// Lock-free Single-Producer Single-Consumer (SPSC) ring buffer.
///
/// Ownership is strict: the producer only ever writes `write_pos` and `discard_until`, the
/// consumer only ever writes `read_pos`. Clearing the buffer is a producer-side handshake —
/// the producer publishes `discard_until` and the consumer jumps over the stale samples on its
/// next callback — so a seek can never be undone by an in-flight audio callback that still holds
/// an older `read_pos`.
pub struct SpscRingBuffer {
    buffer: Box<[UnsafeCell<f32>]>,
    capacity: usize,
    mask: usize,
    read_pos: AtomicUsize,
    write_pos: AtomicUsize,
    /// Monotonic producer-only mark: every sample written before it is stale.
    discard_until: AtomicUsize,
}

unsafe impl Send for SpscRingBuffer {}
unsafe impl Sync for SpscRingBuffer {}

impl SpscRingBuffer {
    /// Creates a new SPSC ring buffer with capacity rounded up to power of two.
    pub fn new(capacity: usize) -> Self {
        let cap = capacity.next_power_of_two().max(1024);
        let mut vec = Vec::with_capacity(cap);
        for _ in 0..cap {
            vec.push(UnsafeCell::new(0.0));
        }
        Self {
            buffer: vec.into_boxed_slice(),
            capacity: cap,
            mask: cap - 1,
            read_pos: AtomicUsize::new(0),
            write_pos: AtomicUsize::new(0),
            discard_until: AtomicUsize::new(0),
        }
    }

    /// Writes audio samples into the buffer. Returns the number of samples written.
    pub fn write(&self, data: &[f32]) -> usize {
        let write = self.write_pos.load(Ordering::Relaxed);
        let read = self.read_pos.load(Ordering::Acquire);
        let available = self.capacity.saturating_sub(write.wrapping_sub(read));
        let count = data.len().min(available);
        if count == 0 {
            return 0;
        }

        for (i, &sample) in data[..count].iter().enumerate() {
            let idx = (write + i) & self.mask;
            unsafe {
                *self.buffer[idx].get() = sample;
            }
        }

        self.write_pos
            .store(write.wrapping_add(count), Ordering::Release);
        count
    }

    /// Reads audio samples from the buffer into the output slice.
    pub fn read(&self, out: &mut [f32]) -> usize {
        let mut read = self.read_pos.load(Ordering::Relaxed);
        // Honour a producer clear before sizing the read: a discard mark at or ahead of the
        // consumer position (within one buffer length) means those samples must be skipped.
        let discard = self.discard_until.load(Ordering::Acquire);
        if discard != read && discard.wrapping_sub(read) <= self.capacity {
            read = discard;
        }
        let write = self.write_pos.load(Ordering::Acquire);
        let available = write.wrapping_sub(read);
        let count = out.len().min(available);

        for (i, item) in out[..count].iter_mut().enumerate() {
            let idx = (read + i) & self.mask;
            *item = unsafe { *self.buffer[idx].get() };
        }

        self.read_pos
            .store(read.wrapping_add(count), Ordering::Release);
        count
    }

    /// Returns the number of samples the producer considers unread, used for free-space checks.
    pub fn available_read(&self) -> usize {
        let read = self.read_pos.load(Ordering::Relaxed);
        let write = self.write_pos.load(Ordering::Acquire);
        write.wrapping_sub(read)
    }

    /// Returns the samples the consumer will really read next: everything after the more
    /// advanced of `read_pos` and `discard_until`. Used for the playback clock, so a backward
    /// seek reports the new position immediately instead of counting the discarded samples.
    pub fn effective_unread_samples(&self) -> usize {
        let mut read = self.read_pos.load(Ordering::Acquire);
        let discard = self.discard_until.load(Ordering::Acquire);
        if discard != read && discard.wrapping_sub(read) <= self.capacity {
            read = discard;
        }
        let write = self.write_pos.load(Ordering::Acquire);
        write.wrapping_sub(read).min(self.capacity)
    }

    /// Discards every buffered sample (producer side; never touches the consumer's `read_pos`).
    ///
    /// The consumer jumps its read cursor to `discard_until` on its next callback, so the samples
    /// written right after this call are heard immediately instead of after the stale ones drain.
    pub fn clear(&self) {
        let write = self.write_pos.load(Ordering::Relaxed);
        self.discard_until.store(write, Ordering::Release);
    }
}

/// Samples per interleaved stereo frame in every decoded buffer.
pub(crate) const STEREO_SAMPLES_PER_FRAME: usize = 2;

/// Turns a raw seek target into a safe position: non-finite values become `0.0` and the result
/// is clamped into `0.0..=duration` when the duration is known.
pub(crate) fn sanitize_seek(position_secs: f32, duration_secs: f32) -> f32 {
    if !position_secs.is_finite() {
        return 0.0;
    }
    let target = position_secs.max(0.0);
    if duration_secs.is_finite() && duration_secs > 0.0 {
        target.min(duration_secs)
    } else {
        target
    }
}

/// The last legal interleaved sample index of a stereo buffer: strictly below
/// `samples.len()` so a frame's right channel always exists, and even so frames stay aligned.
pub(crate) fn last_stereo_sample_index(samples_len: usize) -> usize {
    let last_frame = samples_len.saturating_sub(1) / STEREO_SAMPLES_PER_FRAME;
    last_frame * STEREO_SAMPLES_PER_FRAME
}

/// Converts a position in seconds into a frame-aligned interleaved sample index, clamped to
/// `[0, last legal frame]` of a buffer of `samples_len` stereo samples.
pub(crate) fn seek_sample_index(position_secs: f32, sample_rate: u32, samples_len: usize) -> usize {
    if samples_len < STEREO_SAMPLES_PER_FRAME || sample_rate == 0 {
        return 0;
    }
    let last_index = last_stereo_sample_index(samples_len);
    let secs = if position_secs.is_finite() {
        position_secs.max(0.0)
    } else {
        0.0
    };
    let frame = (secs * sample_rate as f32) as usize;
    (frame * STEREO_SAMPLES_PER_FRAME).min(last_index)
}

/// Interleaved sample count of whichever source the mixer is currently rendering.
fn current_source_samples(track: &Option<DecodedAudio>, live: &Option<LivePerformance>) -> usize {
    if let Some(track) = track {
        track.samples.len()
    } else if let Some(live) = live {
        live.oke_audio.samples.len()
    } else {
        0
    }
}

/// Decoded uncompressed audio buffer with sample metadata.
#[derive(Debug, Clone)]
pub struct DecodedAudio {
    /// Title or cue name of the audio track.
    pub title: String,
    /// Sampling rate in Hz (e.g. 44100, 48000).
    pub sample_rate: u32,
    /// Number of channels (1 = Mono, 2 = Stereo).
    pub channels: u16,
    /// Interleaved PCM 32-bit floating point samples normalized to [-1.0, 1.0].
    pub samples: Vec<f32>,
    /// Loop start index in sample points (interleaved offset), if enabled.
    pub loop_start: Option<usize>,
    /// Loop end index in sample points (interleaved offset), if enabled.
    pub loop_end: Option<usize>,
    /// Track duration in seconds.
    pub duration_secs: f32,
}

impl DecodedAudio {
    /// Resamples the audio to target sample rate using linear interpolation if needed.
    pub fn resample_to(&mut self, target_rate: u32) {
        if self.sample_rate == target_rate || self.sample_rate == 0 || target_rate == 0 {
            return;
        }

        let channels = self.channels as usize;
        let in_rate = self.sample_rate as f64;
        let out_rate = target_rate as f64;
        let in_frames = self.samples.len() / channels;
        let out_frames = ((in_frames as f64) * out_rate / in_rate).round() as usize;

        let mut resampled = Vec::with_capacity(out_frames * channels);
        for out_idx in 0..out_frames {
            let t = (out_idx as f64) * in_rate / out_rate;
            let idx0 = (t.floor() as usize).min(in_frames.saturating_sub(1));
            let idx1 = (idx0 + 1).min(in_frames.saturating_sub(1));
            let frac = (t - idx0 as f64) as f32;

            for ch in 0..channels {
                let s0 = self.samples[idx0 * channels + ch];
                let s1 = self.samples[idx1 * channels + ch];
                resampled.push(s0 + frac * (s1 - s0));
            }
        }

        // Adjust loop points proportionally
        let scale = out_rate / in_rate;
        self.loop_start = self.loop_start.map(|s| {
            let frame = (s / channels) as f64 * scale;
            (frame.round() as usize) * channels
        });
        self.loop_end = self.loop_end.map(|s| {
            let frame = (s / channels) as f64 * scale;
            (frame.round() as usize) * channels
        });

        self.samples = resampled;
        self.sample_rate = target_rate;
    }

    /// Converts mono track to stereo by duplicating channels if needed.
    pub fn ensure_stereo(&mut self) {
        if self.channels == 1 {
            let mut stereo = Vec::with_capacity(self.samples.len() * 2);
            for &sample in &self.samples {
                stereo.push(sample);
                stereo.push(sample);
            }
            self.samples = stereo;
            self.channels = 2;
            self.loop_start = self.loop_start.map(|s| s * 2);
            self.loop_end = self.loop_end.map(|s| s * 2);
        }
    }

    /// Peak-normalizes the audio track to -1 dBFS (target peak 0.891) for single-track playback.
    ///
    /// Increases volume (gain clamped to [1.0, 8.0]) so quiet game BGM matches Live volume;
    /// never attenuates tracks and preserves loop offsets.
    pub fn normalize_loudness(&mut self) {
        let mut peak: f32 = 0.0;
        for &sample in &self.samples {
            let abs = sample.abs();
            if abs > peak {
                peak = abs;
            }
        }

        if peak <= 0.0 || !peak.is_finite() {
            return;
        }

        let gain = (0.891 / peak).clamp(1.0, 8.0);
        if (gain - 1.0).abs() < 1e-6 {
            return;
        }

        for sample in &mut self.samples {
            *sample *= gain;
        }
    }
}

/// Decodes an HCA stream from raw bytes using the specified subkey.
pub fn decode_hca_bytes(
    hca_bytes: &[u8],
    subkey: u16,
    title: Option<&str>,
) -> Result<DecodedAudio, String> {
    let cursor = Cursor::new(hca_bytes);
    let mut decoder = HcaDecoder::from_reader(cursor)
        .map_err(|e| format!("Failed to create HCA decoder: {e}"))?;

    decoder.set_encryption_key(CRIWARE_HCA_KEY, subkey as u64);

    let info = decoder.info().clone();
    let samples = decoder
        .decode_all()
        .map_err(|e| format!("Failed to decode HCA audio: {e}"))?;

    let channels = info.channel_count as u16;
    let sample_rate = info.sampling_rate;
    let total_frames = if channels > 0 {
        samples.len() / (channels as usize)
    } else {
        0
    };
    let duration_secs = if sample_rate > 0 {
        total_frames as f32 / sample_rate as f32
    } else {
        0.0
    };

    let (loop_start, loop_end) = if info.loop_enabled {
        let ch = channels as usize;
        let start_sample = info.loop_start_block as usize * info.samples_per_block * ch;
        let end_sample = if info.loop_end_block > 0 {
            (info.loop_end_block as usize * info.samples_per_block * ch).min(samples.len())
        } else {
            samples.len()
        };
        (Some(start_sample), Some(end_sample))
    } else {
        (None, None)
    };

    let title_str = title.unwrap_or("Track").to_string();

    Ok(DecodedAudio {
        title: title_str,
        sample_rate,
        channels,
        samples,
        loop_start,
        loop_end,
        duration_secs,
    })
}

/// Decodes a wave from a standalone AWB (AFS2 container) file.
pub fn decode_awb_file(awb_path: &Path, cue_index: usize) -> Result<DecodedAudio, String> {
    let file = File::open(awb_path).map_err(|e| format!("Cannot open AWB file: {e}"))?;
    let mut archive = AfsArchive::new(file).map_err(|e| format!("Invalid AFS2 archive: {e}"))?;

    let subkey = archive.subkey;
    if cue_index >= archive.files.len() {
        return Err(format!(
            "Cue index {} out of bounds (total {})",
            cue_index,
            archive.files.len()
        ));
    }

    let entry = archive.files[cue_index];
    let hca_data = archive
        .file_data(entry)
        .map_err(|e| format!("Failed to extract HCA from AWB: {e}"))?;

    let filename = awb_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("track");
    let title = format!("{filename} #{cue_index}");

    decode_hca_bytes(&hca_data, subkey, Some(&title))
}

/// Decodes a wave from an ACB file (using either embedded or external AWB).
pub fn decode_acb_file(acb_path: &Path, cue_index: usize) -> Result<DecodedAudio, String> {
    let file = File::open(acb_path).map_err(|e| format!("Cannot open ACB file: {e}"))?;
    let tracks = cridecoder::acb::extract_acb_to_memory(file, Some(acb_path))
        .map_err(|e| format!("Failed to parse ACB tracks: {e}"))?;

    if tracks.is_empty() {
        return Err("No tracks found in ACB file".to_string());
    }

    let track = if cue_index < tracks.len() {
        &tracks[cue_index]
    } else {
        &tracks[0]
    };

    decode_hca_bytes(&track.data, track.subkey, Some(&track.name))
}

/// Decodes an audio file by inspecting its header magic (AFS2, @UTF, or raw HCA).
pub fn decode_audio_file(file_path: &Path, cue_index: usize) -> Result<DecodedAudio, String> {
    let mut header = [0u8; 4];
    {
        let mut f = File::open(file_path).map_err(|e| format!("Cannot open file: {e}"))?;
        f.read_exact(&mut header)
            .map_err(|e| format!("Failed to read header: {e}"))?;
    }

    match &header {
        b"AFS2" => decode_awb_file(file_path, cue_index),
        b"@UTF" => decode_acb_file(file_path, cue_index),
        b"HCA\0" => {
            let mut data = Vec::new();
            let mut f = File::open(file_path).map_err(|e| format!("Cannot open HCA file: {e}"))?;
            f.read_to_end(&mut data)
                .map_err(|e| format!("Failed to read HCA: {e}"))?;
            decode_hca_bytes(&data, 0, file_path.file_stem().and_then(|s| s.to_str()))
        }
        _ => Err(format!(
            "Unsupported audio container magic: {:?}",
            String::from_utf8_lossy(&header)
        )),
    }
}

/// Information about a single sound track / wave cue inside an audio container.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CueInfo {
    pub index: usize,
    pub name: String,
    pub extension: String,
    pub subkey: u16,
    pub size_bytes: usize,
}

/// Prepares an ACB file and its companion AWB (if present) in a cached working folder
/// so that `cridecoder`'s internal external-AWB resolver can locate the `.awb` file beside the `.acb`.
pub fn prepare_acb_file(
    game_dir: &Path,
    acb_entry: &crate::gameaudio::meta::ManifestEntry,
    awb_entry: Option<&crate::gameaudio::meta::ManifestEntry>,
) -> Result<PathBuf, String> {
    let cache_dir = std::env::var_os("APPDATA")
        .map(|d| {
            PathBuf::from(d)
                .join("UmaYu")
                .join("cache")
                .join("acb_prep")
        })
        .unwrap_or_else(|| std::env::temp_dir().join("umayu_acb_prep"));

    std::fs::create_dir_all(&cache_dir)
        .map_err(|e| format!("Failed to create ACB preparation directory: {e}"))?;

    let base_name = Path::new(&acb_entry.name)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("track");

    let prep_acb = cache_dir.join(format!("{base_name}.acb"));
    let src_acb = acb_entry.file_path(game_dir);

    if !src_acb.exists() {
        return Err(format!(
            "Source ACB file does not exist: {}",
            src_acb.display()
        ));
    }

    if !prep_acb.exists() {
        if std::fs::hard_link(&src_acb, &prep_acb).is_err() {
            let _ = std::fs::copy(&src_acb, &prep_acb);
        }
    }

    if let Some(awb) = awb_entry {
        let src_awb = awb.file_path(game_dir);
        let prep_awb = cache_dir.join(format!("{base_name}.awb"));
        if src_awb.exists() && !prep_awb.exists() {
            if std::fs::hard_link(&src_awb, &prep_awb).is_err() {
                let _ = std::fs::copy(&src_awb, &prep_awb);
            }
        }
    }

    Ok(prep_acb)
}

/// Inspects an audio file and returns the list of cues / tracks inside it.
pub fn inspect_audio_file(file_path: &Path) -> Result<Vec<CueInfo>, String> {
    let mut header = [0u8; 4];
    {
        let mut f = File::open(file_path).map_err(|e| format!("Cannot open file: {e}"))?;
        f.read_exact(&mut header)
            .map_err(|e| format!("Failed to read header: {e}"))?;
    }

    match &header {
        b"@UTF" => {
            let file = File::open(file_path).map_err(|e| format!("Cannot open ACB file: {e}"))?;
            let tracks = cridecoder::acb::extract_acb_to_memory(file, Some(file_path))
                .map_err(|e| format!("Failed to parse ACB tracks: {e}"))?;
            let cues = tracks
                .into_iter()
                .enumerate()
                .map(|(idx, t)| CueInfo {
                    index: idx,
                    name: if t.name.is_empty() {
                        format!("Track #{idx}")
                    } else {
                        t.name
                    },
                    extension: t.extension,
                    subkey: t.subkey,
                    size_bytes: t.data.len(),
                })
                .collect();
            Ok(cues)
        }
        b"AFS2" => {
            let file = File::open(file_path).map_err(|e| format!("Cannot open AWB file: {e}"))?;
            let archive =
                AfsArchive::new(file).map_err(|e| format!("Invalid AFS2 archive: {e}"))?;
            let stem = file_path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("track");
            let cues = (0..archive.files.len())
                .map(|idx| {
                    let entry = archive.files[idx];
                    CueInfo {
                        index: idx,
                        name: format!("{stem} #{idx}"),
                        extension: "hca".to_string(),
                        subkey: archive.subkey,
                        size_bytes: entry.size as usize,
                    }
                })
                .collect();
            Ok(cues)
        }
        b"HCA\0" => {
            let size = std::fs::metadata(file_path)
                .map(|m| m.len() as usize)
                .unwrap_or(0);
            let name = file_path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("Track")
                .to_string();
            Ok(vec![CueInfo {
                index: 0,
                name,
                extension: "hca".to_string(),
                subkey: 0,
                size_bytes: size,
            }])
        }
        _ => Err(format!(
            "Unsupported audio container magic: {:?}",
            String::from_utf8_lossy(&header)
        )),
    }
}

/// Playback state of the audio engine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlaybackState {
    Stopped,
    Playing,
    Paused,
}

/// Individual performer's singing mode in live playback.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum SingingMode {
    /// Follows part triggers (0 = off, 1 = main, 2 = extra).
    Auto,
    /// Force singing main vocal (wave 0) regardless of trigger.
    ForceMain,
    /// Force singing extra vocal (wave 1) regardless of trigger.
    ForceExtra,
    /// Merge and sing both main and extra vocals.
    ForceMerge,
    /// Muted.
    Mute,
}

/// A performer channel in the live multi-track mixer.
#[derive(Debug, Clone)]
pub struct LivePerformerAudio {
    pub chara_id: i32,
    pub name: String,
    pub main_audio: Option<DecodedAudio>,
    pub extra_audio: Option<DecodedAudio>,
    pub mode: SingingMode,
    pub solo: bool,
    pub volume: f32,
    pub main_vocal_enabled: bool,
}

/// Real-time control update for a single performer, keyed by stage slot index.
///
/// Slot index (lineup order) is the stable identity: the same character may
/// stand in several slots, so `chara_id` cannot key these updates.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PerformerControlUpdate {
    pub slot: usize,
    pub mode: SingingMode,
    pub solo: bool,
    pub volume: f32,
    pub main_vocal_enabled: bool,
}

/// Full multi-track live performance session.
#[derive(Debug, Clone)]
pub struct LivePerformance {
    pub music_id: i32,
    pub title: String,
    pub oke_audio: DecodedAudio,
    pub performers: Vec<LivePerformerAudio>,
    pub score: crate::gameaudio::unity::LiveScore,
    pub mute_oke: bool,
    pub mute_vocals: bool,
}

/// Control command sent from UI thread to mixer thread.
pub enum MixerCommand {
    LoadTrack {
        audio: DecodedAudio,
        autoplay: bool,
    },
    LoadLive {
        live: Box<LivePerformance>,
        autoplay: bool,
    },
    Play,
    Pause,
    Stop,
    /// Seek request; `seq` lets the mixer discard results computed for an older request.
    Seek {
        position_secs: f32,
        seq: u64,
    },
    /// Begins interactive vinyl turntable scrubbing from the current track position.
    VinylScrubStart {
        position_secs: f32,
    },
    /// Updates target scrub position and signed rate (`+` CW forward, `-` CCW reverse).
    VinylScrubUpdate {
        target_secs: f32,
        velocity: f32,
    },
    /// Releases interactive vinyl scrubbing, spinning smoothly back to play or pause.
    VinylScrubEnd {
        position_secs: f32,
    },
    SetVolume(f32),
    SetLoop(bool),
    SetOutputRate(u32),
    /// Plays the procedural track-transition chime.
    TriggerChime,
    UpdateLiveControls {
        mute_oke: bool,
        mute_vocals: bool,
        performer_controls: Vec<PerformerControlUpdate>,
    },
}

/// Shared status observables exposed for UI polling.
pub struct SharedAudioStatus {
    pub state: Mutex<PlaybackState>,
    pub position_bits: AtomicU32,
    pub duration_bits: AtomicU32,
    pub volume_bits: AtomicU32,
    pub track_title: Mutex<Option<String>>,
    pub loop_enabled: AtomicBool,
    pub track_ended: AtomicBool,
    /// Monotonic count of seeks asked for by the UI thread.
    pub seek_requested_seq: AtomicU64,
    /// Highest seek request the mixer thread has actually applied.
    pub seek_applied_seq: AtomicU64,
}

impl SharedAudioStatus {
    pub fn new() -> Self {
        Self {
            state: Mutex::new(PlaybackState::Stopped),
            position_bits: AtomicU32::new(0.0f32.to_bits()),
            duration_bits: AtomicU32::new(0.0f32.to_bits()),
            volume_bits: AtomicU32::new(1.0f32.to_bits()),
            track_title: Mutex::new(None),
            loop_enabled: AtomicBool::new(false),
            track_ended: AtomicBool::new(false),
            seek_requested_seq: AtomicU64::new(0),
            seek_applied_seq: AtomicU64::new(0),
        }
    }

    pub fn state(&self) -> PlaybackState {
        *self.state.lock().unwrap()
    }

    pub fn position_secs(&self) -> f32 {
        f32::from_bits(self.position_bits.load(Ordering::Relaxed))
    }

    pub fn duration_secs(&self) -> f32 {
        f32::from_bits(self.duration_bits.load(Ordering::Relaxed))
    }

    pub fn volume(&self) -> f32 {
        f32::from_bits(self.volume_bits.load(Ordering::Relaxed))
    }

    pub fn track_title(&self) -> Option<String> {
        self.track_title.lock().unwrap().clone()
    }

    pub fn is_loop(&self) -> bool {
        self.loop_enabled.load(Ordering::Relaxed)
    }

    pub fn take_track_ended(&self) -> bool {
        self.track_ended.swap(false, Ordering::Relaxed)
    }
}

/// Returns names of all active audio output devices on the host system.
pub fn output_device_names() -> Vec<String> {
    let host = cpal::default_host();
    let mut names = Vec::new();
    if let Ok(devices) = host.output_devices() {
        for d in devices {
            if let Ok(name) = d.name() {
                let trimmed = name.trim().to_string();
                if !trimmed.is_empty() && !names.contains(&trimmed) {
                    names.push(trimmed);
                }
            }
        }
    }
    names.sort();
    names
}

/// Finds an audio output device by name (case-insensitive), or None if not found or empty.
fn find_output_device_by_name(host: &cpal::Host, name: Option<&str>) -> Option<cpal::Device> {
    if let Some(target_name) = name {
        let trimmed = target_name.trim();
        if !trimmed.is_empty() {
            if let Ok(devices) = host.output_devices() {
                for d in devices {
                    if let Ok(d_name) = d.name() {
                        if d_name.eq_ignore_ascii_case(trimmed) {
                            return Some(d);
                        }
                    }
                }
            }
        }
    }
    None
}

/// Builds and starts a stereo cpal output stream on the given device using the provided ring buffer.
fn build_device_stream(
    device: &cpal::Device,
    ring: Arc<SpscRingBuffer>,
) -> Result<(cpal::Stream, u32), String> {
    let default_config = device
        .default_output_config()
        .map_err(|e| format!("Failed to get default output config: {e}"))?;
    let sample_rate = default_config.sample_rate().0;
    let stream_config = cpal::StreamConfig {
        channels: 2,
        sample_rate: cpal::SampleRate(sample_rate),
        buffer_size: cpal::BufferSize::Default,
    };

    let ring_consumer = ring;
    let stream = device
        .build_output_stream(
            &stream_config,
            move |data: &mut [f32], _: &cpal::OutputCallbackInfo| {
                let read = ring_consumer.read(data);
                if read < data.len() {
                    data[read..].fill(0.0);
                }
            },
            |_err| {},
            None,
        )
        .map_err(|e| format!("Failed to build audio stream: {e}"))?;

    stream
        .play()
        .map_err(|e| format!("Failed to start audio stream: {e}"))?;

    Ok((stream, sample_rate))
}

/// Audio playback engine managing mixer thread and cpal WASAPI stream.
pub struct AudioEngine {
    tx_cmd: Sender<MixerCommand>,
    status: Arc<SharedAudioStatus>,
    ring: Arc<SpscRingBuffer>,
    output_sample_rate: u32,
    active_device: Option<String>,
    _cpal_stream: Option<cpal::Stream>,
}

impl AudioEngine {
    /// Initializes audio engine with specified device name (or default if None / not found).
    pub fn new_with_device(name: Option<&str>) -> Self {
        let status = Arc::new(SharedAudioStatus::new());
        let (tx_cmd, rx_cmd) = channel();
        let ring = Arc::new(SpscRingBuffer::new(65536));

        let host = cpal::default_host();
        let device_opt =
            find_output_device_by_name(&host, name).or_else(|| host.default_output_device());

        let mut cpal_stream = None;
        let mut output_sample_rate = 44100u32;
        let mut active_device = None;

        if let Some(device) = device_opt {
            active_device = device.name().ok();
            if let Ok((stream, sample_rate)) = build_device_stream(&device, ring.clone()) {
                cpal_stream = Some(stream);
                output_sample_rate = sample_rate;
            }
        }

        let status_clone = status.clone();
        let ring_producer = ring.clone();
        thread::spawn(move || {
            run_mixer_thread(rx_cmd, status_clone, ring_producer, output_sample_rate);
        });

        Self {
            tx_cmd,
            status,
            ring,
            output_sample_rate,
            active_device,
            _cpal_stream: cpal_stream,
        }
    }

    /// Initializes audio device with default output endpoint and mixer worker thread.
    pub fn new() -> Self {
        Self::new_with_device(None)
    }

    /// Switches audio output to another device by name, or system default if None or empty.
    pub fn swap_output_device(&mut self, name: Option<&str>) -> Result<(), String> {
        let host = cpal::default_host();
        let device = match name {
            Some(n) if !n.trim().is_empty() => find_output_device_by_name(&host, Some(n))
                .ok_or_else(|| format!("Device not found: {n}"))?,
            _ => host
                .default_output_device()
                .ok_or_else(|| "Default audio device not available".to_string())?,
        };

        let (new_stream, new_sample_rate) = build_device_stream(&device, self.ring.clone())?;
        self._cpal_stream = None;
        self._cpal_stream = Some(new_stream);
        self.active_device = device.name().ok();

        if new_sample_rate != self.output_sample_rate {
            self.output_sample_rate = new_sample_rate;
            let _ = self
                .tx_cmd
                .send(MixerCommand::SetOutputRate(new_sample_rate));
        }

        Ok(())
    }

    /// Returns the name of the currently active output device, if known.
    pub fn active_device(&self) -> Option<&str> {
        self.active_device.as_deref()
    }

    /// Returns shared audio status for UI polling.
    pub fn status(&self) -> Arc<SharedAudioStatus> {
        self.status.clone()
    }

    /// Loads and optionally starts playing a decoded audio track.
    pub fn load_track(&self, audio: DecodedAudio, autoplay: bool) {
        let _ = self
            .tx_cmd
            .send(MixerCommand::LoadTrack { audio, autoplay });
    }

    /// Loads a multi-track live performance session.
    pub fn load_live(&self, live: LivePerformance, autoplay: bool) {
        let _ = self.tx_cmd.send(MixerCommand::LoadLive {
            live: Box::new(live),
            autoplay,
        });
    }

    /// Updates live mixer real-time controls (mutes, singing modes, solo, volumes).
    ///
    /// Performer controls are keyed by stage slot index in lineup order.
    pub fn update_live_controls(
        &self,
        mute_oke: bool,
        mute_vocals: bool,
        performer_controls: Vec<PerformerControlUpdate>,
    ) {
        let _ = self.tx_cmd.send(MixerCommand::UpdateLiveControls {
            mute_oke,
            mute_vocals,
            performer_controls,
        });
    }

    /// Resumes playback.
    pub fn play(&self) {
        let _ = self.tx_cmd.send(MixerCommand::Play);
    }

    /// Pauses playback.
    pub fn pause(&self) {
        let _ = self.tx_cmd.send(MixerCommand::Pause);
    }

    /// Stops playback and rewinds to beginning.
    pub fn stop(&self) {
        let _ = self.tx_cmd.send(MixerCommand::Stop);
    }

    /// Seeks to a position in seconds.
    ///
    /// The target is sanitised and clamped here, the position read back by the UI jumps to it
    /// immediately (so rapid rewinds chain correctly), and the request carries a monotonic
    /// sequence number so a chunk the mixer computed for an older request can never overwrite it.
    pub fn seek(&self, position_secs: f32) {
        let duration = self.status.duration_secs();
        let target = sanitize_seek(position_secs, duration);
        let seq = self
            .status
            .seek_requested_seq
            .fetch_add(1, Ordering::AcqRel)
            + 1;
        self.status
            .position_bits
            .store(f32::to_bits(target), Ordering::Release);
        self.status.track_ended.store(false, Ordering::Release);
        let _ = self.tx_cmd.send(MixerCommand::Seek {
            position_secs: target,
            seq,
        });
    }

    /// Sets playback volume in range [0.0, 3.0].
    pub fn set_volume(&self, volume: f32) {
        let _ = self
            .tx_cmd
            .send(MixerCommand::SetVolume(volume.clamp(0.0, 3.0)));
    }

    /// Toggles seamless track looping.
    pub fn set_loop(&self, enabled: bool) {
        let _ = self.tx_cmd.send(MixerCommand::SetLoop(enabled));
    }

    /// Asks the mixer to layer the short procedural transition chime onto the output.
    pub fn trigger_transition_chime(&self) {
        let _ = self.tx_cmd.send(MixerCommand::TriggerChime);
    }

    /// Starts real-time vintage vinyl scrubbing from `position_secs`.
    pub fn vinyl_scrub_start(&self, position_secs: f32) {
        let target = sanitize_seek(position_secs, self.status.duration_secs());
        self.status
            .position_bits
            .store(f32::to_bits(target), Ordering::Release);
        self.status.track_ended.store(false, Ordering::Release);
        let _ = self
            .tx_cmd
            .send(MixerCommand::VinylScrubStart { position_secs: target });
    }

    /// Updates the vinyl scrub target timestamp and signed playback velocity multiplier.
    pub fn vinyl_scrub_update(&self, target_secs: f32, velocity: f32) {
        let target = sanitize_seek(target_secs, self.status.duration_secs());
        let vel = if velocity.is_finite() {
            velocity.clamp(-VINYL_MAX_SCRUB_RATE, VINYL_MAX_SCRUB_RATE)
        } else {
            0.0
        };
        self.status
            .position_bits
            .store(f32::to_bits(target), Ordering::Release);
        let _ = self.tx_cmd.send(MixerCommand::VinylScrubUpdate {
            target_secs: target,
            velocity: vel,
        });
    }

    /// Ends vinyl scrubbing, committing `position_secs` with a smooth platter ramp.
    pub fn vinyl_scrub_end(&self, position_secs: f32) {
        let target = sanitize_seek(position_secs, self.status.duration_secs());
        self.status
            .seek_requested_seq
            .fetch_add(1, Ordering::AcqRel);
        self.status
            .position_bits
            .store(f32::to_bits(target), Ordering::Release);
        self.status.track_ended.store(false, Ordering::Release);
        let _ = self
            .tx_cmd
            .send(MixerCommand::VinylScrubEnd { position_secs: target });
    }
}

/// Applies slot-keyed real-time control updates to performer channels.
///
/// Each update targets the performer at its lineup index; updates pointing
/// past the end of the lineup are ignored. Index keying keeps duplicated
/// characters in different slots independently controllable.
pub(crate) fn apply_performer_controls(
    performers: &mut [LivePerformerAudio],
    controls: &[PerformerControlUpdate],
) {
    for upd in controls {
        if let Some(p) = performers.get_mut(upd.slot) {
            p.mode = upd.mode;
            p.solo = upd.solo;
            p.volume = upd.volume;
            p.main_vocal_enabled = upd.main_vocal_enabled;
        }
    }
}

/// Internal mixer worker thread running audio sample generation loop.
fn run_mixer_thread(
    rx_cmd: Receiver<MixerCommand>,
    status: Arc<SharedAudioStatus>,
    ring: Arc<SpscRingBuffer>,
    mut output_sample_rate: u32,
) {
    let mut current_track: Option<DecodedAudio> = None;
    let mut current_live: Option<LivePerformance> = None;
    let mut current_sample_idx = 0usize;
    let mut is_playing = false;
    let mut volume = 1.0f32;
    let mut is_loop = false;

    // Fade envelope for click-free track transitions
    let mut fade_factor = 1.0f32;
    let mut fade_step = 1.0f32 / (output_sample_rate as f32 * TRANSITION_FADE_SECS).max(1.0);
    let mut pending_swap: Option<(Option<DecodedAudio>, Option<Box<LivePerformance>>, bool)> = None;
    // Highest seek request already applied to `current_sample_idx`, and a target that arrived
    // while a transition swap was still fading out (applied to the incoming track instead).
    let mut applied_seek_seq: u64 = 0;
    let mut pending_seek_secs: Option<f32> = None;

    let chunk_frames = 1024usize;
    let mut chunk_buf = vec![0.0f32; chunk_frames * 2];

    // The transition chime lives on this worker thread: it is a few floats, so it can never
    // stall the real-time output callback.
    let mut chime = ChimeVoice::new();
    // Real-time vintage vinyl scrubbing DSP (zero allocations during active drag).
    let mut vinyl_dsp = VinylTurntableDsp::new();

    loop {
        // 1. Process commands
        while let Ok(cmd) = rx_cmd.try_recv() {
            match cmd {
                MixerCommand::LoadTrack {
                    mut audio,
                    autoplay,
                } => {
                    audio.resample_to(output_sample_rate);
                    audio.ensure_stereo();
                    // A new track invalidates any seek or vinyl scrub that belonged to the old one.
                    pending_seek_secs = None;
                    vinyl_dsp.reset();

                    if is_playing {
                        pending_swap = Some((Some(audio), None, autoplay));
                    } else {
                        current_live = None;
                        current_sample_idx = 0;
                        ring.clear();
                        status
                            .duration_bits
                            .store(f32::to_bits(audio.duration_secs), Ordering::Relaxed);
                        status
                            .position_bits
                            .store(f32::to_bits(0.0), Ordering::Relaxed);
                        *status.track_title.lock().unwrap() = Some(audio.title.clone());
                        current_track = Some(audio);
                        fade_factor = 0.0;
                        is_playing = autoplay;
                        *status.state.lock().unwrap() = if autoplay {
                            PlaybackState::Playing
                        } else {
                            PlaybackState::Stopped
                        };
                    }
                }
                MixerCommand::LoadLive { mut live, autoplay } => {
                    live.oke_audio.resample_to(output_sample_rate);
                    live.oke_audio.ensure_stereo();
                    // A new source invalidates any seek or vinyl scrub meant for the old one.
                    pending_seek_secs = None;
                    vinyl_dsp.reset();

                    for p in &mut live.performers {
                        if let Some(m) = &mut p.main_audio {
                            m.resample_to(output_sample_rate);
                            m.ensure_stereo();
                        }
                        if let Some(e) = &mut p.extra_audio {
                            e.resample_to(output_sample_rate);
                            e.ensure_stereo();
                        }
                    }

                    if is_playing {
                        pending_swap = Some((None, Some(live), autoplay));
                    } else {
                        current_track = None;
                        current_sample_idx = 0;
                        ring.clear();
                        status.duration_bits.store(
                            f32::to_bits(live.oke_audio.duration_secs),
                            Ordering::Relaxed,
                        );
                        status
                            .position_bits
                            .store(f32::to_bits(0.0), Ordering::Relaxed);
                        *status.track_title.lock().unwrap() = Some(live.title.clone());
                        current_live = Some(*live);
                        fade_factor = 0.0;
                        is_playing = autoplay;
                        *status.state.lock().unwrap() = if autoplay {
                            PlaybackState::Playing
                        } else {
                            PlaybackState::Stopped
                        };
                    }
                }
                MixerCommand::UpdateLiveControls {
                    mute_oke,
                    mute_vocals,
                    performer_controls,
                } => {
                    if let Some(live) = &mut current_live {
                        live.mute_oke = mute_oke;
                        live.mute_vocals = mute_vocals;
                        apply_performer_controls(&mut live.performers, &performer_controls);
                    }
                    // Keep a live that is still fading in for a swap in sync,
                    // so control changes made during the transition are kept.
                    if let Some((_, Some(live), _)) = &mut pending_swap {
                        live.mute_oke = mute_oke;
                        live.mute_vocals = mute_vocals;
                        apply_performer_controls(&mut live.performers, &performer_controls);
                    }
                }
                MixerCommand::Play => {
                    vinyl_dsp.reset();
                    if current_track.is_some() || current_live.is_some() {
                        is_playing = true;
                        *status.state.lock().unwrap() = PlaybackState::Playing;
                    }
                }
                MixerCommand::Pause => {
                    vinyl_dsp.reset();
                    is_playing = false;
                    *status.state.lock().unwrap() = PlaybackState::Paused;
                }
                MixerCommand::Stop => {
                    vinyl_dsp.reset();
                    is_playing = false;
                    current_sample_idx = 0;
                    pending_seek_secs = None;
                    ring.clear();
                    status
                        .position_bits
                        .store(f32::to_bits(0.0), Ordering::Relaxed);
                    *status.state.lock().unwrap() = PlaybackState::Stopped;
                }
                MixerCommand::Seek { position_secs, seq } => {
                    vinyl_dsp.reset();
                    applied_seek_seq = seq;
                    status.seek_applied_seq.store(seq, Ordering::Release);
                    status.track_ended.store(false, Ordering::Relaxed);

                    let target = sanitize_seek(position_secs, status.duration_secs());
                    if pending_swap.is_some() {
                        // The incoming track has not started yet: remember the target so it
                        // begins there instead of resetting to 0.0 when the swap commits.
                        pending_seek_secs = Some(target);
                    } else {
                        let total_samples = current_source_samples(&current_track, &current_live);
                        if total_samples > 0 {
                            current_sample_idx =
                                seek_sample_index(target, output_sample_rate, total_samples);
                            ring.clear();
                            // Re-ramp the gain so the jump cannot click.
                            fade_factor = 0.0;
                            let applied_secs = current_sample_idx as f32
                                / STEREO_SAMPLES_PER_FRAME as f32
                                / output_sample_rate as f32;
                            status
                                .position_bits
                                .store(f32::to_bits(applied_secs), Ordering::Release);
                        }
                    }
                }
                MixerCommand::VinylScrubStart { position_secs } => {
                    if let Some(samples) = current_scrub_samples(&current_track, &current_live) {
                        if pending_swap.is_none() {
                            let max_frame =
                                (samples.len() / STEREO_SAMPLES_PER_FRAME).saturating_sub(1) as f64;
                            let target_secs = sanitize_seek(position_secs, status.duration_secs());
                            let start_frame = if is_playing {
                                (current_sample_idx / STEREO_SAMPLES_PER_FRAME)
                                    .saturating_sub(
                                        ring.effective_unread_samples() / STEREO_SAMPLES_PER_FRAME,
                                    ) as f64
                            } else {
                                f64::from(target_secs) * f64::from(output_sample_rate)
                            };
                            ring.clear();
                            vinyl_dsp.start(start_frame, is_playing, max_frame);
                            status.track_ended.store(false, Ordering::Relaxed);
                        }
                    }
                }
                MixerCommand::VinylScrubUpdate {
                    target_secs,
                    velocity,
                } => {
                    if let Some(samples) = current_scrub_samples(&current_track, &current_live) {
                        let max_frame =
                            (samples.len() / STEREO_SAMPLES_PER_FRAME).saturating_sub(1) as f64;
                        let target = sanitize_seek(target_secs, status.duration_secs());
                        let target_frame = f64::from(target) * f64::from(output_sample_rate);
                        vinyl_dsp.update(target_frame, velocity, max_frame);
                    }
                }
                MixerCommand::VinylScrubEnd { position_secs } => {
                    applied_seek_seq = status.seek_requested_seq.load(Ordering::Acquire);
                    status
                        .seek_applied_seq
                        .store(applied_seek_seq, Ordering::Release);
                    if let Some(samples) = current_scrub_samples(&current_track, &current_live) {
                        let max_frame =
                            (samples.len() / STEREO_SAMPLES_PER_FRAME).saturating_sub(1) as f64;
                        let target = sanitize_seek(position_secs, status.duration_secs());
                        let target_frame = f64::from(target) * f64::from(output_sample_rate);
                        if vinyl_dsp.mode == VinylScrubMode::Scrubbing {
                            vinyl_dsp.end(target_frame, max_frame);
                        } else {
                            // If scrub started during a swap or missed start, jump cleanly.
                            current_sample_idx =
                                seek_sample_index(target, output_sample_rate, samples.len());
                            ring.clear();
                            fade_factor = 0.0;
                            status
                                .position_bits
                                .store(f32::to_bits(target), Ordering::Release);
                        }
                    }
                }
                MixerCommand::SetVolume(v) => {
                    let clamped = v.clamp(0.0, 3.0);
                    volume = clamped;
                    status
                        .volume_bits
                        .store(f32::to_bits(clamped), Ordering::Relaxed);
                }
                MixerCommand::SetLoop(lp) => {
                    is_loop = lp;
                    status.loop_enabled.store(lp, Ordering::Relaxed);
                }
                MixerCommand::TriggerChime => {
                    chime.trigger();
                }
                MixerCommand::SetOutputRate(new_rate) => {
                    if new_rate > 0 && new_rate != output_sample_rate {
                        vinyl_dsp.reset();
                        let old_rate = output_sample_rate;
                        output_sample_rate = new_rate;
                        fade_step = 1.0f32 / (output_sample_rate as f32 * 0.02).max(1.0);
                        let scale = new_rate as f64 / old_rate as f64;

                        if let Some(track) = &mut current_track {
                            track.resample_to(new_rate);
                            let frame = (current_sample_idx / 2) as f64 * scale;
                            current_sample_idx =
                                (frame.round() as usize * 2).min(track.samples.len());
                        } else if let Some(live) = &mut current_live {
                            live.oke_audio.resample_to(new_rate);
                            for p in &mut live.performers {
                                if let Some(m) = &mut p.main_audio {
                                    m.resample_to(new_rate);
                                }
                                if let Some(e) = &mut p.extra_audio {
                                    e.resample_to(new_rate);
                                }
                            }
                            let frame = (current_sample_idx / 2) as f64 * scale;
                            current_sample_idx =
                                (frame.round() as usize * 2).min(live.oke_audio.samples.len());
                        }

                        if let Some((next_track, next_live, _)) = &mut pending_swap {
                            if let Some(t) = next_track {
                                t.resample_to(new_rate);
                            }
                            if let Some(l) = next_live {
                                l.oke_audio.resample_to(new_rate);
                                for p in &mut l.performers {
                                    if let Some(m) = &mut p.main_audio {
                                        m.resample_to(new_rate);
                                    }
                                    if let Some(e) = &mut p.extra_audio {
                                        e.resample_to(new_rate);
                                    }
                                }
                            }
                        }

                        ring.clear();
                        let current_secs =
                            (current_sample_idx / 2) as f32 / output_sample_rate as f32;
                        status
                            .position_bits
                            .store(f32::to_bits(current_secs), Ordering::Relaxed);
                    }
                }
            }
        }

        // 2. Audio sample generation
        if vinyl_dsp.is_active() && pending_swap.is_none() {
            if let Some(samples) = current_scrub_samples(&current_track, &current_live) {
                let free_space = ring.capacity.saturating_sub(ring.available_read());
                let chunk_len = VINYL_SCRUB_CHUNK_FRAMES * STEREO_SAMPLES_PER_FRAME;
                if free_space >= chunk_len
                    && ring.effective_unread_samples() < VINYL_MAX_RING_SAMPLES
                {
                    let (generated, finished_release) = vinyl_dsp.render(
                        samples,
                        output_sample_rate,
                        volume,
                        VINYL_SCRUB_CHUNK_FRAMES,
                        &mut chunk_buf,
                    );
                    if generated > 0 {
                        ring.write(&chunk_buf[..generated]);
                    }
                    let play_secs = (vinyl_dsp.playhead_frame / f64::from(output_sample_rate))
                        as f32;
                    if vinyl_dsp.mode == VinylScrubMode::Releasing {
                        status
                            .position_bits
                            .store(f32::to_bits(play_secs), Ordering::Release);
                    }
                    if finished_release {
                        current_sample_idx = seek_sample_index(
                            play_secs,
                            output_sample_rate,
                            samples.len(),
                        );
                        is_playing = vinyl_dsp.was_playing;
                        fade_factor = 1.0;
                        status.track_ended.store(false, Ordering::Release);
                        status
                            .position_bits
                            .store(f32::to_bits(play_secs), Ordering::Release);
                        *status.state.lock().unwrap() = if is_playing {
                            PlaybackState::Playing
                        } else {
                            PlaybackState::Paused
                        };
                    }
                }
            } else {
                vinyl_dsp.reset();
            }
            thread::sleep(Duration::from_millis(VINYL_ACTIVE_SLEEP_MS));
            continue;
        }

        if is_playing || pending_swap.is_some() {
            let available_space = ring.capacity.saturating_sub(ring.available_read());
            if available_space >= chunk_buf.len() {
                let mut generated_samples = 0;

                for frame_idx in 0..chunk_frames {
                    // Apply fade factor
                    if pending_swap.is_some() {
                        fade_factor = (fade_factor - fade_step).max(0.0);
                    } else if fade_factor < 1.0 {
                        fade_factor = (fade_factor + fade_step).min(1.0);
                    }

                    // A: Single-track generation
                    if let Some(track) = &current_track {
                        if current_sample_idx >= track.samples.len()
                            || (track.loop_end.is_some()
                                && current_sample_idx >= track.loop_end.unwrap())
                        {
                            if is_loop {
                                current_sample_idx = track.loop_start.unwrap_or(0);
                            } else {
                                is_playing = false;
                                *status.state.lock().unwrap() = PlaybackState::Stopped;
                                status.track_ended.store(true, Ordering::Relaxed);
                                break;
                            }
                        }

                        let l = track.samples[current_sample_idx] * volume * fade_factor;
                        let r = track.samples[current_sample_idx + 1] * volume * fade_factor;
                        current_sample_idx += 2;

                        chunk_buf[frame_idx * 2] = l.clamp(-1.0, 1.0);
                        chunk_buf[frame_idx * 2 + 1] = r.clamp(-1.0, 1.0);
                        generated_samples += 2;
                    }
                    // B: Live multi-track generation
                    else if let Some(live) = &current_live {
                        let total_len = live.oke_audio.samples.len();
                        if current_sample_idx >= total_len {
                            if is_loop {
                                current_sample_idx = 0;
                            } else {
                                is_playing = false;
                                *status.state.lock().unwrap() = PlaybackState::Stopped;
                                status.track_ended.store(true, Ordering::Relaxed);
                                break;
                            }
                        }

                        let frame_pos = current_sample_idx / 2;
                        let time_ms =
                            ((frame_pos as f64 / output_sample_rate as f64) * 1000.0) as u32;

                        // Oke track
                        let (oke_l, oke_r) = if !live.mute_oke && current_sample_idx + 1 < total_len
                        {
                            (
                                live.oke_audio.samples[current_sample_idx],
                                live.oke_audio.samples[current_sample_idx + 1],
                            )
                        } else {
                            (0.0, 0.0)
                        };

                        // Vocal tracks
                        let (mut vocal_l, mut vocal_r) = (0.0f32, 0.0f32);
                        if !live.mute_vocals && !live.performers.is_empty() {
                            let has_any_solo = live.performers.iter().any(|p| p.solo);
                            let trigger = live.score.part_at(time_ms);
                            let num_members = live.performers.len();

                            let mut active_singers = Vec::with_capacity(num_members);
                            for (stage_idx, performer) in live.performers.iter().enumerate() {
                                if has_any_solo && !performer.solo {
                                    continue;
                                }

                                let csv_idx = crate::gameaudio::unity::stage_pos_to_center_out(
                                    stage_idx,
                                    num_members,
                                );
                                let part_info = trigger
                                    .and_then(|t| t.members.get(csv_idx))
                                    .copied()
                                    .unwrap_or_default();

                                let track_choice = match performer.mode {
                                    SingingMode::Mute => 0,
                                    SingingMode::ForceMain => 1,
                                    SingingMode::ForceExtra => 2,
                                    SingingMode::ForceMerge => 3,
                                    SingingMode::Auto => part_info.track,
                                };

                                if track_choice > 0 {
                                    active_singers.push((
                                        performer,
                                        track_choice,
                                        part_info.volume,
                                    ));
                                }
                            }

                            let k = active_singers.len();
                            let volume_rate = trigger.map(|t| t.volume_rate).unwrap_or(1.0);
                            let norm = if volume_rate == 1.0 || k <= 1 {
                                1.0f32
                            } else {
                                (1.0f32 / (k as f32).sqrt()) * volume_rate
                            };

                            for (performer, track_choice, part_vol) in active_singers {
                                let p_vol = performer.volume
                                    * norm
                                    * if part_vol < 900.0 {
                                        (part_vol / 100.0).clamp(0.0, 2.0)
                                    } else {
                                        1.0
                                    };

                                let mut s_l = 0.0f32;
                                let mut s_r = 0.0f32;

                                if (track_choice == 1 || track_choice == 3)
                                    && performer.main_vocal_enabled
                                {
                                    if let Some(main) = &performer.main_audio {
                                        if current_sample_idx + 1 < main.samples.len() {
                                            s_l += main.samples[current_sample_idx];
                                            s_r += main.samples[current_sample_idx + 1];
                                        }
                                    }
                                }

                                if track_choice == 2 || track_choice == 3 {
                                    let extra_to_use =
                                        performer.extra_audio.as_ref().or_else(|| {
                                            if performer.main_vocal_enabled {
                                                performer.main_audio.as_ref()
                                            } else {
                                                None
                                            }
                                        });
                                    if let Some(extra) = extra_to_use {
                                        if current_sample_idx + 1 < extra.samples.len() {
                                            if track_choice == 3 {
                                                if performer.main_vocal_enabled {
                                                    s_l = (s_l + extra.samples[current_sample_idx])
                                                        * 0.7;
                                                    s_r = (s_r
                                                        + extra.samples[current_sample_idx + 1])
                                                        * 0.7;
                                                } else {
                                                    s_l += extra.samples[current_sample_idx];
                                                    s_r += extra.samples[current_sample_idx + 1];
                                                }
                                            } else {
                                                s_l += extra.samples[current_sample_idx];
                                                s_r += extra.samples[current_sample_idx + 1];
                                            }
                                        }
                                    }
                                }

                                vocal_l += s_l * p_vol;
                                vocal_r += s_r * p_vol;
                            }
                        }

                        let out_l = (oke_l + vocal_l) * volume * fade_factor;
                        let out_r = (oke_r + vocal_r) * volume * fade_factor;
                        current_sample_idx += 2;

                        chunk_buf[frame_idx * 2] = out_l.clamp(-1.0, 1.0);
                        chunk_buf[frame_idx * 2 + 1] = out_r.clamp(-1.0, 1.0);
                        generated_samples += 2;
                    }

                    if pending_swap.is_some() && fade_factor <= 0.0 {
                        break;
                    }
                }

                if generated_samples > 0 {
                    if chime.active {
                        for frame in chunk_buf[..generated_samples].chunks_exact_mut(2) {
                            let blip = chime.next_sample(output_sample_rate);
                            frame[0] = (frame[0] + blip).clamp(-1.0, 1.0);
                            frame[1] = (frame[1] + blip).clamp(-1.0, 1.0);
                        }
                    }

                    ring.write(&chunk_buf[..generated_samples]);
                    // Report audio the output device has already consumed: samples still queued
                    // in the ring have not been heard yet, and samples the producer discarded
                    // (a seek) never will be.
                    let played_frames = (current_sample_idx / STEREO_SAMPLES_PER_FRAME)
                        .saturating_sub(ring.effective_unread_samples() / STEREO_SAMPLES_PER_FRAME);
                    let played_secs = played_frames as f32 / output_sample_rate as f32;
                    // Never let a chunk computed for an older state overwrite the target of a
                    // seek that is still in flight.
                    if applied_seek_seq == status.seek_requested_seq.load(Ordering::Acquire) {
                        status
                            .position_bits
                            .store(f32::to_bits(played_secs), Ordering::Release);
                    }
                }

                if let Some((next_track, next_live, next_autoplay)) = pending_swap.take() {
                    if fade_factor <= 0.0 {
                        current_sample_idx = 0;
                        ring.clear();
                        status
                            .position_bits
                            .store(f32::to_bits(0.0), Ordering::Release);

                        if let Some(track) = next_track {
                            status
                                .duration_bits
                                .store(f32::to_bits(track.duration_secs), Ordering::Relaxed);
                            *status.track_title.lock().unwrap() = Some(track.title.clone());
                            current_track = Some(track);
                            current_live = None;
                        } else if let Some(live) = next_live {
                            status.duration_bits.store(
                                f32::to_bits(live.oke_audio.duration_secs),
                                Ordering::Relaxed,
                            );
                            *status.track_title.lock().unwrap() = Some(live.title.clone());
                            current_live = Some(*live);
                            current_track = None;
                        }

                        // A seek that arrived during the fade belongs to the track that is
                        // starting now, so the new song opens at that position instead of 0:00.
                        if let Some(secs) = pending_seek_secs.take() {
                            let total_samples =
                                current_source_samples(&current_track, &current_live);
                            let target = sanitize_seek(secs, status.duration_secs());
                            current_sample_idx =
                                seek_sample_index(target, output_sample_rate, total_samples);
                            ring.clear();
                            let applied_secs = current_sample_idx as f32
                                / STEREO_SAMPLES_PER_FRAME as f32
                                / output_sample_rate as f32;
                            status
                                .position_bits
                                .store(f32::to_bits(applied_secs), Ordering::Release);
                        }

                        fade_factor = 0.0;
                        is_playing = next_autoplay;
                        *status.state.lock().unwrap() = if next_autoplay {
                            PlaybackState::Playing
                        } else {
                            PlaybackState::Stopped
                        };
                    } else {
                        pending_swap = Some((next_track, next_live, next_autoplay));
                    }
                }
            }
        }

        thread::sleep(Duration::from_millis(5));
    }
}

/// Renders a full multi-track LivePerformance session to 16-bit PCM WAV bytes.
pub fn render_live_mix_pcm16(live: &mut LivePerformance) -> Result<Vec<u8>, String> {
    let sample_rate = live.oke_audio.sample_rate.max(44100);
    live.oke_audio.resample_to(sample_rate);
    live.oke_audio.ensure_stereo();

    for p in &mut live.performers {
        if let Some(m) = &mut p.main_audio {
            m.resample_to(sample_rate);
            m.ensure_stereo();
        }
        if let Some(e) = &mut p.extra_audio {
            e.resample_to(sample_rate);
            e.ensure_stereo();
        }
    }

    let total_frames = live.oke_audio.samples.len() / 2;
    if total_frames == 0 {
        return Err("Live oke track is empty".to_string());
    }

    let mut mixed_samples = Vec::with_capacity(total_frames * 2);
    let num_members = live.performers.len();
    let has_any_solo = live.performers.iter().any(|p| p.solo);

    for frame_idx in 0..total_frames {
        let sample_idx = frame_idx * 2;
        let time_ms = ((frame_idx as f64 / sample_rate as f64) * 1000.0) as u32;

        let (oke_l, oke_r) = if !live.mute_oke && sample_idx + 1 < live.oke_audio.samples.len() {
            (
                live.oke_audio.samples[sample_idx],
                live.oke_audio.samples[sample_idx + 1],
            )
        } else {
            (0.0, 0.0)
        };

        let (mut vocal_l, mut vocal_r) = (0.0f32, 0.0f32);
        if !live.mute_vocals && !live.performers.is_empty() {
            let trigger = live.score.part_at(time_ms);
            let mut active_singers = Vec::with_capacity(num_members);

            for (stage_idx, performer) in live.performers.iter().enumerate() {
                if has_any_solo && !performer.solo {
                    continue;
                }

                let csv_idx =
                    crate::gameaudio::unity::stage_pos_to_center_out(stage_idx, num_members);
                let part_info = trigger
                    .and_then(|t| t.members.get(csv_idx))
                    .copied()
                    .unwrap_or_default();

                let track_choice = match performer.mode {
                    SingingMode::Mute => 0,
                    SingingMode::ForceMain => 1,
                    SingingMode::ForceExtra => 2,
                    SingingMode::ForceMerge => 3,
                    SingingMode::Auto => part_info.track,
                };

                if track_choice > 0 {
                    active_singers.push((performer, track_choice, part_info.volume));
                }
            }

            let k = active_singers.len();
            let volume_rate = trigger.map(|t| t.volume_rate).unwrap_or(1.0);
            let norm = if volume_rate == 1.0 || k <= 1 {
                1.0f32
            } else {
                (1.0f32 / (k as f32).sqrt()) * volume_rate
            };

            for (performer, track_choice, part_vol) in active_singers {
                let p_vol = performer.volume
                    * norm
                    * if part_vol < 900.0 {
                        (part_vol / 100.0).clamp(0.0, 2.0)
                    } else {
                        1.0
                    };
                let mut s_l = 0.0f32;
                let mut s_r = 0.0f32;

                if (track_choice == 1 || track_choice == 3) && performer.main_vocal_enabled {
                    if let Some(main) = &performer.main_audio {
                        if sample_idx + 1 < main.samples.len() {
                            s_l += main.samples[sample_idx];
                            s_r += main.samples[sample_idx + 1];
                        }
                    }
                }

                if track_choice == 2 || track_choice == 3 {
                    let extra_to_use = performer.extra_audio.as_ref().or_else(|| {
                        if performer.main_vocal_enabled {
                            performer.main_audio.as_ref()
                        } else {
                            None
                        }
                    });
                    if let Some(extra) = extra_to_use {
                        if sample_idx + 1 < extra.samples.len() {
                            if track_choice == 3 {
                                if performer.main_vocal_enabled {
                                    s_l = (s_l + extra.samples[sample_idx]) * 0.7;
                                    s_r = (s_r + extra.samples[sample_idx + 1]) * 0.7;
                                } else {
                                    s_l += extra.samples[sample_idx];
                                    s_r += extra.samples[sample_idx + 1];
                                }
                            } else {
                                s_l += extra.samples[sample_idx];
                                s_r += extra.samples[sample_idx + 1];
                            }
                        }
                    }
                }

                vocal_l += s_l * p_vol;
                vocal_r += s_r * p_vol;
            }
        }

        let l = (oke_l + vocal_l).clamp(-1.0, 1.0);
        let r = (oke_r + vocal_r).clamp(-1.0, 1.0);
        mixed_samples.push(l);
        mixed_samples.push(r);
    }

    let mut out_bytes = Vec::new();
    crate::gameaudio::wav::write_wav_pcm16(&mut out_bytes, 2, sample_rate, &mixed_samples)
        .map_err(|e| format!("Failed to encode WAV: {e}"))?;
    Ok(out_bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn performer(chara_id: i32, name: &str) -> LivePerformerAudio {
        LivePerformerAudio {
            chara_id,
            name: name.to_string(),
            main_audio: None,
            extra_audio: None,
            mode: SingingMode::Auto,
            solo: false,
            volume: 1.0,
            main_vocal_enabled: true,
        }
    }

    fn control(slot: usize, mode: SingingMode) -> PerformerControlUpdate {
        PerformerControlUpdate {
            slot,
            mode,
            solo: false,
            volume: 1.0,
            main_vocal_enabled: true,
        }
    }

    #[test]
    fn updates_target_the_exact_slot_not_the_first_matching_chara() {
        // The same Uma standing in two slots must stay independently
        // controllable; the old chara_id-keyed update only ever touched slot 0.
        let mut performers = vec![
            performer(1001, "Special Week"),
            performer(1001, "Special Week"),
            performer(1002, "Silence Suzuka"),
        ];
        apply_performer_controls(&mut performers, &[control(1, SingingMode::ForceMain)]);
        assert_eq!(performers[0].mode, SingingMode::Auto);
        assert_eq!(performers[1].mode, SingingMode::ForceMain);
        assert_eq!(performers[2].mode, SingingMode::Auto);
    }

    #[test]
    fn switching_main_to_another_slot_updates_only_those_slots() {
        // Mirrors the UI single-main rule: the new lead is forced, the old
        // lead reverts to Auto, everyone else is untouched.
        let mut performers = vec![
            performer(1001, "Special Week"),
            performer(1002, "Silence Suzuka"),
            performer(1003, "Tokai Teio"),
        ];
        performers[0].mode = SingingMode::ForceMain;
        apply_performer_controls(
            &mut performers,
            &[
                control(0, SingingMode::Auto),
                control(1, SingingMode::ForceMain),
            ],
        );
        assert_eq!(performers[0].mode, SingingMode::Auto);
        assert_eq!(performers[1].mode, SingingMode::ForceMain);
        assert_eq!(performers[2].mode, SingingMode::Auto);
    }

    #[test]
    fn slots_past_lineup_end_or_without_voice_assets_are_ignored() {
        // A slot with no decoded voice (main_audio/extra_audio None) still
        // accepts mode changes, and stale indices beyond the lineup are
        // dropped instead of panicking.
        let mut performers = vec![performer(0, "No vocal data")];
        apply_performer_controls(
            &mut performers,
            &[
                control(0, SingingMode::Mute),
                control(7, SingingMode::ForceMain),
            ],
        );
        assert_eq!(performers[0].mode, SingingMode::Mute);
        assert!(performers[0].main_audio.is_none());
    }

    #[test]
    fn spsc_clear_discards_stale_samples_and_preserves_post_clear_writes() {
        // A producer-side clear must drop everything already buffered while the consumer
        // keeps owning its read cursor, and samples written afterwards must arrive intact —
        // this is the backward-seek path that used to resurrect ~0.68 s of old audio.
        let ring = SpscRingBuffer::new(1024);
        let stale: Vec<f32> = (0..200).map(|i| i as f32).collect();
        ring.write(&stale);

        ring.clear();
        let post_seek: Vec<f32> = (0..64).map(|i| 1000.0 + i as f32).collect();
        ring.write(&post_seek);

        let mut out = [0.0f32; 64];
        let read = ring.read(&mut out);
        assert_eq!(read, 64);
        assert_eq!(&out[..], &post_seek[..]);
    }

    #[test]
    fn spsc_effective_unread_excludes_discarded_samples() {
        // The playback clock must not count samples a seek already threw away, otherwise the
        // reported position keeps showing the pre-seek timestamp.
        let ring = SpscRingBuffer::new(1024);
        let buffered: Vec<f32> = vec![0.5; 300];
        ring.write(&buffered);
        assert_eq!(ring.effective_unread_samples(), 300);

        ring.clear();
        assert_eq!(ring.effective_unread_samples(), 0);

        ring.write(&vec![0.25; 40]);
        assert_eq!(ring.effective_unread_samples(), 40);
    }

    #[test]
    fn spsc_concurrent_clear_and_read_never_corrupts_bounds() {
        // Interleaved clear/read/write cycles must never expose more than the buffer capacity
        // and must never hand the consumer a sample written before the clear.
        let ring = SpscRingBuffer::new(1024);
        let mut out = [0.0f32; 128];

        for round in 0..8 {
            let chunk: Vec<f32> = (0..300).map(|i| (round * 1000 + i) as f32).collect();
            ring.write(&chunk);
            assert!(ring.available_read() <= ring.capacity);

            // Consumer drains part of it, then a seek clears the rest mid-flight.
            let _ = ring.read(&mut out);
            ring.clear();
            assert!(ring.effective_unread_samples() <= ring.capacity);

            let fresh: Vec<f32> = (0..50).map(|i| 9000.0 + i as f32).collect();
            ring.write(&fresh);
            let read = ring.read(&mut out);
            assert_eq!(read, 50);
            assert_eq!(out[0], 9000.0);
            assert_eq!(out[49], 9049.0);
            assert!(ring.available_read() <= ring.capacity);
        }
    }

    #[test]
    fn seek_sample_index_stays_frame_aligned_and_in_bounds() {
        // 1 s at 48 kHz stereo is 96 000 samples; the last legal index is the last whole frame
        // minus one sample-free slot, so a frame's right channel always exists.
        assert_eq!(seek_sample_index(0.5, 48_000, 96_000), 48_000);
        assert_eq!(seek_sample_index(0.0, 48_000, 96_000), 0);
        assert_eq!(seek_sample_index(-3.0, 48_000, 96_000), 0);
        assert_eq!(seek_sample_index(f32::NAN, 48_000, 96_000), 0);
        assert_eq!(seek_sample_index(9_999.0, 48_000, 96_000), 96_000 - 2);
        assert_eq!(seek_sample_index(1.0, 48_000, 0), 0);
        assert_eq!(seek_sample_index(1.0, 0, 96_000), 0);
        // Every returned index is even, so stereo frames never start mid-pair.
        for secs in [0.01f32, 0.33, 1.7, 12.5] {
            assert_eq!(seek_sample_index(secs, 44_100, 44_100 * 20) % 2, 0);
        }
    }

    fn sine_stereo_samples(frames: usize, sample_rate: u32, freq_hz: f32) -> Vec<f32> {
        let mut out = Vec::with_capacity(frames * 2);
        for i in 0..frames {
            let s = (std::f32::consts::TAU * freq_hz * i as f32 / sample_rate as f32).sin() * 0.4;
            out.push(s);
            out.push(s * 0.8);
        }
        out
    }

    #[test]
    fn vinyl_dsp_forward_and_reverse_varispeed_move_playhead_and_stay_bounded() {
        let sr = 44_100u32;
        let frames = sr as usize * 4;
        let samples = sine_stereo_samples(frames, sr, 220.0);
        let max_frame = (frames - 1) as f64;
        let mut buf = vec![0.0f32; 512 * 2];

        // Forward clockwise scrub moves playhead forward and keeps output finite in [-1, 1].
        let mut dsp = VinylTurntableDsp::new();
        dsp.start(sr as f64, true, max_frame);
        dsp.update(sr as f64 * 2.5, 2.0, max_frame);
        let (n, done) = dsp.render(&samples, sr, 1.0, 512, &mut buf);
        assert_eq!(n, 1024);
        assert!(!done);
        assert!(dsp.playhead_frame > sr as f64);
        assert!(buf.iter().all(|s| s.is_finite() && (-1.0..=1.0).contains(s)));

        // Reverse counter-clockwise scrub moves playhead backward cleanly.
        let before_rev = dsp.playhead_frame;
        dsp.update(sr as f64 * 0.25, -2.5, max_frame);
        for _ in 0..6 {
            let _ = dsp.render(&samples, sr, 1.0, 512, &mut buf);
        }
        assert!(
            dsp.playhead_frame < before_rev,
            "CCW reverse scrub must rewind playhead: {before_rev} -> {}",
            dsp.playhead_frame
        );
        assert!(buf.iter().all(|s| s.is_finite() && (-1.0..=1.0).contains(s)));
    }

    #[test]
    fn vinyl_dsp_clamps_bounds_and_sanitizes_non_finite_inputs() {
        let sr = 44_100u32;
        let frames = 2048usize;
        let samples = sine_stereo_samples(frames, sr, 440.0);
        let max_frame = (frames - 1) as f64;
        let mut buf = vec![0.0f32; 512 * 2];

        let mut dsp = VinylTurntableDsp::new();
        dsp.start(f64::NAN, false, max_frame);
        assert_eq!(dsp.playhead_frame, 0.0);

        dsp.update(f64::NEG_INFINITY, f32::NAN, max_frame);
        assert_eq!(dsp.target_rate, 0.0);

        dsp.update(-5000.0, -4.0, max_frame);
        let _ = dsp.render(&samples, sr, 2.0, 512, &mut buf);
        assert!(dsp.playhead_frame >= 0.0 && dsp.playhead_frame <= max_frame);
        assert!(buf.iter().all(|s| s.is_finite() && (-1.0..=1.0).contains(s)));

        dsp.update(999_999.0, 4.0, max_frame);
        for _ in 0..10 {
            let _ = dsp.render(&samples, sr, 3.0, 512, &mut buf);
        }
        assert!(dsp.playhead_frame >= 0.0 && dsp.playhead_frame <= max_frame);
        assert!(buf.iter().all(|s| s.is_finite() && (-1.0..=1.0).contains(s)));
    }

    #[test]
    fn vinyl_dsp_release_returns_to_inactive_with_correct_play_state() {
        let sr = 44_100u32;
        let frames = sr as usize * 2;
        let samples = sine_stereo_samples(frames, sr, 330.0);
        let max_frame = (frames - 1) as f64;
        let mut buf = vec![0.0f32; 512 * 2];

        let mut dsp = VinylTurntableDsp::new();
        dsp.start(sr as f64 * 0.5, true, max_frame);
        dsp.update(sr as f64 * 0.7, -1.5, max_frame);
        let _ = dsp.render(&samples, sr, 1.0, 512, &mut buf);
        dsp.end(sr as f64 * 0.7, max_frame);
        assert_eq!(dsp.mode, VinylScrubMode::Releasing);

        let mut finished = false;
        for _ in 0..32 {
            let (_, done) = dsp.render(&samples, sr, 1.0, 512, &mut buf);
            if done {
                finished = true;
                break;
            }
        }
        assert!(finished, "release ramp must finish cleanly");
        assert_eq!(dsp.mode, VinylScrubMode::Inactive);
        assert!(dsp.was_playing);
        assert!((dsp.current_rate - 1.0).abs() < 1e-4);
    }
}
