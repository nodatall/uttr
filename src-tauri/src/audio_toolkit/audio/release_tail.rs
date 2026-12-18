//! Short-lived evidence for an isolated local Fn release. Observe the native
//! packets before resampling, VAD trimming, normalization or synthetic padding.
use super::recorder::{frame_has_quiet_speech_energy, MonoPacket};
use std::collections::VecDeque;

const WINDOW_MS: u64 = 30;
const MAX_AGE_NS: u64 = 10_000_000;

#[derive(Default)]
pub(super) struct ReleaseTail {
    released_ns: u64,
    end_ns: u64,
    rate: u32,
    samples: VecDeque<f32>,
}

impl ReleaseTail {
    pub(super) fn new(released_ns: u64) -> Self {
        Self {
            released_ns,
            ..Self::default()
        }
    }

    fn window(&self) -> usize {
        (self.rate as u64 * WINDOW_MS).div_ceil(1000) as usize
    }

    pub(super) fn push(&mut self, packet: &MonoPacket) {
        if packet.sample_rate == 0 || packet.capture_ns == 0 || packet.samples.is_empty() {
            self.samples.clear();
            return;
        }
        // Never count a device change or a missing callback as silence.
        if self.rate != packet.sample_rate || packet.capture_ns.abs_diff(self.end_ns) > 1_000_000 {
            self.samples.clear();
        }
        self.rate = packet.sample_rate;
        self.end_ns = packet
            .capture_ns
            .saturating_add(packet.samples.len() as u64 * 1_000_000_000 / self.rate as u64);
        let window = self.window();
        let incoming = &packet.samples[packet.samples.len().saturating_sub(window)..];
        let discard = (self.samples.len() + incoming.len()).saturating_sub(window);
        self.samples.drain(..discard);
        self.samples.extend(incoming);
    }

    pub(super) fn quiet(&mut self, now_ns: u64) -> bool {
        self.end_ns.saturating_sub(self.released_ns) >= WINDOW_MS * 1_000_000
            && now_ns
                .checked_sub(self.end_ns)
                .is_some_and(|age| age <= MAX_AGE_NS)
            && self.samples.len() == self.window()
            && self.samples.iter().all(|s| s.is_finite())
            && !frame_has_quiet_speech_energy(self.samples.make_contiguous())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const UP: u64 = 1_000_000_000;
    const CHECK: u64 = UP + 40_000_000;

    fn packet(ms: u64, rate: u32, value: f32) -> MonoPacket {
        MonoPacket {
            capture_ns: UP + ms * 1_000_000,
            sample_rate: rate,
            samples: vec![value; (rate / 100) as usize],
        }
    }

    #[test]
    fn release_tail_requires_recent_contiguous_real_audio_after_key_up() {
        for rate in [16_000, 44_100, 48_000] {
            let mut tail = ReleaseTail::new(UP);
            for ms in [0, 10] {
                tail.push(&packet(ms, rate, 0.0));
            }
            assert!(!tail.quiet(CHECK));
            tail.push(&packet(20, rate, 0.0));
            assert!(tail.quiet(CHECK));
            assert!(!tail.quiet(CHECK + 1));
            assert!(!tail.quiet(UP + 29_000_000));
            tail.push(&packet(40, rate, 0.0));
            assert!(!tail.quiet(UP + 50_000_000));
        }
    }

    #[test]
    fn release_tail_preserves_speech_and_rejects_bad_or_missing_samples() {
        for level in [0.0013, f32::NAN, f32::INFINITY] {
            let mut tail = ReleaseTail::new(UP);
            for ms in [0, 10, 20] {
                tail.push(&packet(ms, 48_000, level));
            }
            assert!(!tail.quiet(CHECK));
        }
        let mut tail = ReleaseTail::new(UP);
        let mut peak = packet(0, 48_000, 0.0);
        peak.samples[100] = -0.008;
        tail.push(&peak);
        for ms in [10, 20] {
            tail.push(&packet(ms, 48_000, 0.0));
        }
        assert!(!tail.quiet(CHECK));
        tail.push(&packet(30, 48_000, 0.0));
        assert!(tail.quiet(CHECK));
        tail.push(&packet(40, 16_000, 0.0));
        assert!(!tail.quiet(UP + 50_000_000));
    }
}
