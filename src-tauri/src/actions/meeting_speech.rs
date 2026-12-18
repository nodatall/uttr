//! Turn timestamped, 16 kHz mono blocks into independent requests per source.
use super::{
    is_effectively_silent_full_system_source_audio, FullSystemLiveChunk,
    FullSystemTranscriptionSource as Source, FullSystemTranscriptionSourceSamples as Block,
};
use crate::audio_toolkit::{SileroVad, VoiceActivityDetector};
use std::collections::{BTreeMap, VecDeque};
use tauri::Manager;

pub(super) const SAMPLE_NS: u64 = 62_500;
const FRAME: usize = 480; // 30 ms Silero input
const LEAD: usize = 8 * FRAME;
const PAUSE: usize = 15 * FRAME;
const TARGET_DBFS: f32 = -22.;
const MAX_BOOST_DB: f32 = 24.;
pub(super) const LIMIT: usize = 330 * FRAME;

#[derive(Default)]
pub(super) struct SpeechTrack {
    detector: Option<SileroVad>,
    pending: Vec<f32>,
    start_ns: u64,
    analyzed: usize,
    last_voice: Option<usize>,
    // Half-dB steps below full scale. Keep only counts, never the meeting.
    speech_levels: BTreeMap<u8, u32>,
}

impl SpeechTrack {
    pub(super) fn new(app: &tauri::AppHandle) -> Self {
        let detector = app
            .path()
            .resolve(
                "resources/models/silero_vad_v4.onnx",
                tauri::path::BaseDirectory::Resource,
            )
            .ok()
            .and_then(|path| SileroVad::new(path, 0.22).ok());
        if detector.is_none() {
            log::warn!("Meeting VAD unavailable, using audio levels for pauses");
        }
        Self {
            detector,
            ..Self::default()
        }
    }

    fn end_ns(&self) -> u64 {
        self.start_ns + self.pending.len() as u64 * SAMPLE_NS
    }

    pub(super) fn pending_start_ns(&self) -> Option<u64> {
        // Even the silent lead can still become part of the next phrase.
        (!self.pending.is_empty()).then_some(self.start_ns)
    }

    pub(super) fn playback_gain(&self) -> f32 {
        let frames: u32 = self.speech_levels.values().sum();
        // Don't turn a stray click or an unconfirmed input into loud noise.
        if frames < 10 {
            return 1.;
        }
        // Use the louder third of voiced frames to avoid pauses and isolated
        // peaks. One fixed gain for the whole source avoids audible pumping.
        let mut rank = frames / 3;
        for (&bin, &count) in &self.speech_levels {
            if rank < count {
                let gain_db = (TARGET_DBFS + bin as f32 * 0.5).min(MAX_BOOST_DB);
                return 10_f32.powf(gain_db / 20.);
            }
            rank -= count;
        }
        1.
    }

    pub(super) fn push(&mut self, block: Block, ready: &mut VecDeque<FullSystemLiveChunk>) {
        if self.end_ns().abs_diff(block.capture_ns) > SAMPLE_NS {
            self.flush(block.source, ready);
        }
        if self.pending.is_empty() {
            self.start_ns = block.capture_ns;
        }
        self.pending.extend(block.samples);
        while self.analyzed + FRAME <= self.pending.len() {
            let frame = &self.pending[self.analyzed..self.analyzed + FRAME];
            let voice = self
                .detector
                .as_mut()
                .and_then(|vad| vad.is_voice(frame).ok())
                .unwrap_or_else(|| !is_effectively_silent_full_system_source_audio(frame));
            self.analyzed += FRAME;
            if voice {
                let power = frame.iter().map(|s| s * s).sum::<f32>() / FRAME as f32;
                let dbfs = 10. * power.log10();
                if dbfs >= -55. {
                    let bin = (-2. * dbfs).round() as u8;
                    *self.speech_levels.entry(bin).or_default() += 1;
                }
                self.last_voice = Some(self.analyzed);
            }
            if let Some(last) = self.last_voice {
                if self.analyzed - last >= PAUSE || self.analyzed >= LIMIT {
                    self.finish_phrase(block.source, self.analyzed, ready);
                }
            } else if self.analyzed >= 2 * LEAD {
                self.pending.drain(..LEAD);
                self.start_ns += LEAD as u64 * SAMPLE_NS;
                self.analyzed -= LEAD;
            }
        }
    }

    // A muted/disconnected device or borrowed microphone can stop producing
    // packets altogether. Don't wait for the next packet to close its turn.
    pub(super) fn expire(
        &mut self,
        source: Source,
        now_ns: u64,
        ready: &mut VecDeque<FullSystemLiveChunk>,
    ) {
        if now_ns.saturating_sub(self.end_ns()) >= PAUSE as u64 * SAMPLE_NS {
            self.flush(source, ready);
        }
    }

    pub(super) fn flush(&mut self, source: Source, ready: &mut VecDeque<FullSystemLiveChunk>) {
        if self.last_voice.is_some()
            || !is_effectively_silent_full_system_source_audio(&self.pending[self.analyzed..])
        {
            self.finish_phrase(source, self.pending.len(), ready);
        }
        self.pending.clear();
        self.analyzed = 0;
        self.last_voice = None;
    }

    fn finish_phrase(
        &mut self,
        source: Source,
        count: usize,
        ready: &mut VecDeque<FullSystemLiveChunk>,
    ) {
        let samples = self.pending.drain(..count).collect();
        ready.push_back(FullSystemLiveChunk {
            source_samples: vec![Block {
                capture_ns: self.start_ns,
                source,
                samples,
            }],
        });
        self.start_ns += count as u64 * SAMPLE_NS;
        self.last_voice = None;
        self.analyzed = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn playback_ignores_silence_and_brief_noise_and_limits_quiet_speech_boost() {
        let mut track = SpeechTrack::default();
        let mut ready = VecDeque::new();
        let mut samples = vec![0.0001; 100 * FRAME];
        samples[0] = 1.;
        track.push(
            Block {
                source: Source::Microphone,
                capture_ns: 0,
                samples,
            },
            &mut ready,
        );
        assert_eq!(track.playback_gain(), 1.);
        track.push(
            Block {
                source: Source::Microphone,
                capture_ns: track.end_ns(),
                samples: vec![0.004; 30 * FRAME],
            },
            &mut ready,
        );
        assert!((20. * track.playback_gain().log10() - 24.).abs() < 0.01);
    }

    #[test]
    fn meeting_pause_closes_one_source_while_the_other_continues_and_stop_flushes() {
        let mut mic = SpeechTrack::default();
        let mut system = SpeechTrack::default();
        let mut ready = VecDeque::new();
        let block = |source, index: usize, value| Block {
            capture_ns: index as u64 * FRAME as u64 * SAMPLE_NS,
            source,
            samples: vec![value; FRAME],
        };
        for index in 0..100 {
            mic.push(
                block(
                    Source::Microphone,
                    index,
                    if (60..75).contains(&index) { 0.25 } else { 0.0 },
                ),
                &mut ready,
            );
            system.push(block(Source::SystemAudio, index, 0.1), &mut ready);
            if index < 89 {
                assert!(ready.is_empty());
            }
        }
        assert_eq!(ready.len(), 1);
        let phrase = &ready[0].source_samples[0];
        assert_eq!(phrase.source, Source::Microphone);
        assert_eq!(
            phrase.capture_ns + phrase.samples.len() as u64 * SAMPLE_NS,
            2_700_000_000
        );
        mic.flush(Source::Microphone, &mut ready);
        system.flush(Source::SystemAudio, &mut ready);
        assert_eq!(ready.len(), 2);
        assert_eq!(ready[1].source_samples[0].source, Source::SystemAudio);
    }

    #[test]
    fn meeting_borrow_gap_expires_speech_and_late_system_blocks_mix_in_place() {
        let mut stage = super::super::meeting_audio::AudioStage::temporary();
        let mut mic = SpeechTrack::default();
        let mut ready = VecDeque::new();
        let mut push = |start, count, value, source| {
            let block = Block {
                capture_ns: start * SAMPLE_NS,
                samples: vec![value; count],
                source,
            };
            stage.mix(0, &block).unwrap();
            block
        };
        mic.push(push(0, 480, 0.25, Source::Microphone), &mut ready);
        mic.expire(Source::Microphone, 600_000_000, &mut ready);
        assert_eq!(ready.len(), 1);
        mic.push(push(16_000, 480, 0.5, Source::Microphone), &mut ready);
        push(16_100, 200, 0.25, Source::SystemAudio);
        let recording = stage.read_mix();
        assert!(recording[480..16_000].iter().all(|s| *s == 0.0));
        assert_eq!(recording[16_000], 0.5);
        assert_eq!(recording[16_100], 0.75);
        assert_eq!(recording.len(), 16_480);
        mic.flush(Source::Microphone, &mut ready);
        assert_eq!(ready[1].source_samples[0].capture_ns, 1_000_000_000);
    }
}
