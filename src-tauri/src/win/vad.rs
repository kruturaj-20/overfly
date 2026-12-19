//! Adaptive EMA noise-floor Voice Activity Detector (VAD), 1.5x RMS Double-Talk EchoGate,
//! and 16 kHz mono RIFF/WAVE encoder for native Rust WASAPI voice capture.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

pub const CAPTURE_SAMPLE_RATE: u32 = 16_000;
pub const PLAYBACK_SAMPLE_RATE: u32 = 24_000;
pub const VAD_BLOCK_SAMPLES: usize = 320; // 20 ms at 16 kHz

const MIN_FLOOR: f64 = 55.0;
const MAX_FLOOR: f64 = 480.0;
const PRE_ROLL_BLOCKS: usize = 12; // 240 ms pre-roll so first syllable is never clipped
const ONSET_CONSECUTIVE_BLOCKS: usize = 2; // 40 ms speech onset
const TRAILING_SILENCE_BLOCKS: usize = 34; // 680 ms trailing silence — snappy voice response without clipping words
const MAX_UTTERANCE_SAMPLES: usize = 16_000 * 25; // 25s safety cap

pub fn block_rms(samples: &[i16]) -> f64 {
    if samples.is_empty() {
        return 0.0;
    }
    let sum_sq: f64 = samples
        .iter()
        .map(|&s| {
            let v = s as f64;
            v * v
        })
        .sum();
    (sum_sq / samples.len() as f64).sqrt()
}

pub fn block_power(samples: &[i16]) -> f64 {
    if samples.is_empty() {
        return 0.0;
    }
    let sum_sq: f64 = samples
        .iter()
        .map(|&s| {
            let v = s as f64;
            v * v
        })
        .sum();
    sum_sq / samples.len() as f64
}

#[derive(Debug, Clone, PartialEq)]
pub enum VadOutcome {
    Idle { level: f32 },
    Speaking { level: f32, just_started: bool },
    UtteranceComplete { samples: Vec<i16> },
}

/// Asymmetric-EMA ambient noise-floor VAD with pre-roll ring buffer and hysteresis release.
pub struct AdaptiveVad {
    floor: f64,
    pre_roll: VecDeque<Vec<i16>>,
    loud_streak: usize,
    silent_streak: usize,
    in_speech: bool,
    captured: Vec<i16>,
    total_blocks: usize,
}

impl Default for AdaptiveVad {
    fn default() -> Self {
        Self::new()
    }
}

impl AdaptiveVad {
    pub fn new() -> Self {
        Self {
            floor: MIN_FLOOR,
            pre_roll: VecDeque::with_capacity(PRE_ROLL_BLOCKS + 1),
            loud_streak: 0,
            silent_streak: 0,
            in_speech: false,
            captured: Vec::new(),
            total_blocks: 0,
        }
    }

    pub fn is_speaking(&self) -> bool {
        self.in_speech
    }

    pub fn captured_samples(&self) -> &[i16] {
        &self.captured
    }

    /// Consumes a 20 ms 16 kHz mono block and updates VAD state.
    pub fn push_block(&mut self, block: &[i16]) -> VadOutcome {
        self.total_blocks += 1;
        let rms = block_rms(block);
        let level = ((rms / 1800.0) as f32).clamp(0.0, 1.0);

        // Update adaptive ambient noise floor when below speech threshold
        if !self.in_speech && (rms < 3.0 * self.floor || rms <= MAX_FLOOR) {
            let alpha = if rms > self.floor { 0.40 } else { 0.05 };
            self.floor = (self.floor * (1.0 - alpha) + rms * alpha).clamp(MIN_FLOOR, MAX_FLOOR);
        }

        if !self.in_speech {
            if self.pre_roll.len() >= PRE_ROLL_BLOCKS {
                self.pre_roll.pop_front();
            }
            self.pre_roll.push_back(block.to_vec());

            if rms >= 3.0 * self.floor {
                self.loud_streak += 1;
                if self.loud_streak >= ONSET_CONSECUTIVE_BLOCKS {
                    self.in_speech = true;
                    self.silent_streak = 0;
                    self.captured.clear();
                    for chunk in self.pre_roll.drain(..) {
                        self.captured.extend_from_slice(&chunk);
                    }
                    return VadOutcome::Speaking {
                        level,
                        just_started: true,
                    };
                }
            } else {
                self.loud_streak = 0;
            }
            return VadOutcome::Idle { level };
        }

        // Actively recording speech
        self.captured.extend_from_slice(block);
        if rms < 2.0 * self.floor {
            self.silent_streak += 1;
        } else {
            self.silent_streak = 0;
        }

        if self.silent_streak >= TRAILING_SILENCE_BLOCKS || self.captured.len() >= MAX_UTTERANCE_SAMPLES {
            let samples = std::mem::take(&mut self.captured);
            self.in_speech = false;
            self.loud_streak = 0;
            self.silent_streak = 0;
            return VadOutcome::UtteranceComplete { samples };
        }

        VadOutcome::Speaking {
            level,
            just_started: false,
        }
    }

    /// Force-flushes whatever audio has been recorded so far (e.g., user clicked Mic to finish early).
    pub fn finish_now(&mut self) -> Vec<i16> {
        self.in_speech = false;
        self.loud_streak = 0;
        self.silent_streak = 0;
        if !self.captured.is_empty() {
            std::mem::take(&mut self.captured)
        } else {
            let mut out = Vec::new();
            for chunk in self.pre_roll.drain(..) {
                out.extend_from_slice(&chunk);
            }
            out
        }
    }
}

/// Energy-ratio double-talk EchoGate for duplex Gemini Live audio (adapted cleanly from DeskDive):
/// drops quiet speaker bleed during playback (+ 150 ms echo tail) while letting deliberate
/// human barge-in (>1.5x speaker RMS, i.e. 2.25x power) punch straight through with a 400 ms hold.
struct PlaybackChunk {
    start: Instant,
    end: Instant,
    power: f64,
}

const ECHO_TAIL: Duration = Duration::from_millis(150);
const VOICE_HOLD: Duration = Duration::from_millis(400);
const SILENCE_POWER: f64 = 64.0 * 64.0;
const DOUBLE_TALK_POWER_RATIO: f64 = 2.25; // 1.5x RMS
const MAX_PLAYBACK_CHUNKS: usize = 512;

pub struct EchoGate {
    chunks: VecDeque<PlaybackChunk>,
    tail_end: Option<Instant>,
    voice_hold_until: Option<Instant>,
}

impl Default for EchoGate {
    fn default() -> Self {
        Self::new()
    }
}

impl EchoGate {
    pub fn new() -> Self {
        Self {
            chunks: VecDeque::new(),
            tail_end: None,
            voice_hold_until: None,
        }
    }

    pub fn record_playback_24k(&mut self, samples: &[i16], now: Instant) {
        if samples.is_empty() {
            return;
        }
        let dur = Duration::from_secs_f64(samples.len() as f64 / PLAYBACK_SAMPLE_RATE as f64);
        let start = self.tail_end.map_or(now, |t| t.max(now));
        let end = start + dur;
        self.tail_end = Some(end);

        let power = block_power(samples);
        if power >= SILENCE_POWER {
            if self.chunks.len() >= MAX_PLAYBACK_CHUNKS {
                self.chunks.pop_front();
            }
            self.chunks.push_back(PlaybackChunk { start, end, power });
        }
    }

    pub fn on_interrupted(&mut self) {
        self.chunks.clear();
        self.tail_end = None;
        self.voice_hold_until = None;
    }

    /// Returns `true` if server-side voice activity / interruption events should be honored
    /// (blocks false echo triggers during active speaker playback + tail unless human barge-in won).
    pub fn allows_activity(&mut self, now: Instant) -> bool {
        while self
            .chunks
            .front()
            .is_some_and(|c| now >= c.end + ECHO_TAIL)
        {
            self.chunks.pop_front();
        }
        let speaker_active = self
            .chunks
            .iter()
            .any(|c| now >= c.start && now < c.end + ECHO_TAIL);
        if !speaker_active {
            return true;
        }
        self.voice_hold_until.is_some_and(|until| now < until)
    }

    /// Returns `true` if the mic block should be forwarded to the duplex voice model.
    pub fn allow_mic_block(&mut self, samples: &[i16], now: Instant) -> bool {
        while self
            .chunks
            .front()
            .is_some_and(|c| now >= c.end + ECHO_TAIL)
        {
            self.chunks.pop_front();
        }

        let max_speaker_power = self
            .chunks
            .iter()
            .filter(|c| now >= c.start && now < c.end + ECHO_TAIL)
            .map(|c| c.power)
            .fold(0.0_f64, f64::max);

        if max_speaker_power <= 0.0 {
            return true;
        }

        let mic_power = block_power(samples);
        if mic_power >= max_speaker_power * DOUBLE_TALK_POWER_RATIO && mic_power >= SILENCE_POWER * 4.0 {
            self.voice_hold_until = Some(now + VOICE_HOLD);
            return true;
        }

        self.voice_hold_until.is_some_and(|until| now < until)
    }
}

/// Encodes mono 16 kHz signed 16-bit PCM into a standard RIFF/WAVE byte buffer.
pub fn encode_wav_16k_mono(samples: &[i16]) -> Vec<u8> {
    let data_bytes = (samples.len() * 2) as u32;
    let mut buf = Vec::with_capacity(44 + data_bytes as usize);
    buf.extend_from_slice(b"RIFF");
    buf.extend_from_slice(&(36 + data_bytes).to_le_bytes());
    buf.extend_from_slice(b"WAVE");
    buf.extend_from_slice(b"fmt ");
    buf.extend_from_slice(&16u32.to_le_bytes()); // PCM chunk size
    buf.extend_from_slice(&1u16.to_le_bytes()); // PCM format
    buf.extend_from_slice(&1u16.to_le_bytes()); // mono
    buf.extend_from_slice(&CAPTURE_SAMPLE_RATE.to_le_bytes());
    buf.extend_from_slice(&(CAPTURE_SAMPLE_RATE * 2).to_le_bytes()); // byte rate
    buf.extend_from_slice(&2u16.to_le_bytes()); // block align
    buf.extend_from_slice(&16u16.to_le_bytes()); // bits per sample
    buf.extend_from_slice(b"data");
    buf.extend_from_slice(&data_bytes.to_le_bytes());
    for &s in samples {
        buf.extend_from_slice(&s.to_le_bytes());
    }
    buf
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adaptive_vad_detects_speech_with_preroll_and_trailing_silence() {
        let mut vad = AdaptiveVad::new();
        let quiet = vec![40i16; VAD_BLOCK_SAMPLES];
        let speech = vec![2400i16; VAD_BLOCK_SAMPLES];

        // Ambient baseline
        for _ in 0..4 {
            assert!(matches!(vad.push_block(&quiet), VadOutcome::Idle { .. }));
        }
        // 2 loud blocks trigger onset with pre-roll preserved
        assert!(matches!(vad.push_block(&speech), VadOutcome::Idle { .. }));
        assert!(matches!(
            vad.push_block(&speech),
            VadOutcome::Speaking { just_started: true, .. }
        ));
        assert!(vad.is_speaking());

        // Trailing silence completes utterance cleanly
        let mut completed = None;
        for _ in 0..(TRAILING_SILENCE_BLOCKS + 2) {
            if let VadOutcome::UtteranceComplete { samples } = vad.push_block(&quiet) {
                completed = Some(samples);
                break;
            }
        }
        let samples = completed.expect("VAD should complete utterance after trailing silence");
        assert!(samples.len() > VAD_BLOCK_SAMPLES * 5);

        let wav = encode_wav_16k_mono(&samples);
        assert_eq!(&wav[0..4], b"RIFF");
        assert_eq!(&wav[8..12], b"WAVE");
        assert_eq!(wav.len(), 44 + samples.len() * 2);
    }

    #[test]
    fn echo_gate_blocks_speaker_bleed_but_allows_loud_barge_in() {
        let mut gate = EchoGate::new();
        let t0 = Instant::now();
        let speaker = vec![2000i16; 2400]; // 100ms at 24kHz
        gate.record_playback_24k(&speaker, t0);

        // Quiet echo bleed (~1000 RMS < 1.5x of 2000) is blocked
        let bleed = vec![1000i16; VAD_BLOCK_SAMPLES];
        assert!(!gate.allow_mic_block(&bleed, t0 + Duration::from_millis(50)));

        // Deliberate loud human barge-in (~4000 RMS > 1.5x of 2000) punches through
        let barge_in = vec![4000i16; VAD_BLOCK_SAMPLES];
        assert!(!gate.allows_activity(t0 + Duration::from_millis(55)));
        assert!(gate.allow_mic_block(&barge_in, t0 + Duration::from_millis(60)));
        assert!(gate.allows_activity(t0 + Duration::from_millis(70)));

        // Interruption clears chunks, tail, AND voice_hold_until cleanly
        gate.on_interrupted();
        assert!(gate.voice_hold_until.is_none());
    }

    #[test]
    fn continuous_vad_emits_multiple_back_to_back_utterances() {
        let mut vad = AdaptiveVad::new();
        let quiet = vec![35i16; VAD_BLOCK_SAMPLES];
        let speech = vec![2600i16; VAD_BLOCK_SAMPLES];
        let mut completed_count = 0usize;

        for _utterance in 0..2 {
            for _ in 0..4 {
                let _ = vad.push_block(&quiet);
            }
            for _ in 0..4 {
                let _ = vad.push_block(&speech);
            }
            for _ in 0..(TRAILING_SILENCE_BLOCKS + 2) {
                if matches!(vad.push_block(&quiet), VadOutcome::UtteranceComplete { .. }) {
                    completed_count += 1;
                    break;
                }
            }
        }
        assert_eq!(completed_count, 2);
    }
}
