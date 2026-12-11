//! Turn timestamped, 16 kHz mono blocks into independent requests per source.
use super::{
    is_effectively_silent_full_system_source_audio, FullSystemLiveChunk,
    FullSystemTranscriptionSource as Source, FullSystemTranscriptionSourceSamples as Block,
};
use crate::audio_toolkit::{SileroVad, VoiceActivityDetector};
use std::collections::VecDeque;
use tauri::Manager;

pub(super) const SAMPLE_NS: u64 = 62_500;
const FRAME: usize = 480; // 30 ms Silero input
const LEAD: usize = 8 * FRAME;
const PAUSE: usize = 15 * FRAME;
pub(super) const LIMIT: usize = 330 * FRAME;

#[derive(Default)]
pub(super) struct SpeechTrack {
    detector: Option<SileroVad>,
    pending: Vec<f32>,
    start_ns: u64,
    analyzed: usize,
    last_voice: Option<usize>,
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

pub(super) fn mix(recording: &mut Vec<f32>, origin_ns: u64, block: &Block) {
    let skip = origin_ns
        .saturating_sub(block.capture_ns)
        .div_ceil(SAMPLE_NS) as usize;
    if skip >= block.samples.len() {
        return;
    }
    let start = (block.capture_ns.saturating_sub(origin_ns) / SAMPLE_NS) as usize;
    let samples = &block.samples[skip..];
    recording.resize(recording.len().max(start + samples.len()), 0.0);
    for (output, sample) in recording[start..].iter_mut().zip(samples) {
        *output = (*output + *sample).clamp(-1.0, 1.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
        let mut recording = vec![];
        let mut mic = SpeechTrack::default();
        let mut ready = VecDeque::new();
        let mut push = |start, count, value, source| {
            let block = Block {
                capture_ns: start * SAMPLE_NS,
                samples: vec![value; count],
                source,
            };
            mix(&mut recording, 0, &block);
            block
        };
        mic.push(push(0, 480, 0.25, Source::Microphone), &mut ready);
        mic.expire(Source::Microphone, 600_000_000, &mut ready);
        assert_eq!(ready.len(), 1);
        mic.push(push(16_000, 480, 0.5, Source::Microphone), &mut ready);
        push(16_100, 200, 0.25, Source::SystemAudio);
        assert!(recording[480..16_000].iter().all(|s| *s == 0.0));
        assert_eq!(recording[16_000], 0.5);
        assert_eq!(recording[16_100], 0.75);
        assert_eq!(recording.len(), 16_480);
        mic.flush(Source::Microphone, &mut ready);
        assert_eq!(ready[1].source_samples[0].capture_ns, 1_000_000_000);
    }
}
