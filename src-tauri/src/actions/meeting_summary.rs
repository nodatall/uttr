//! Summary order is independent of display and feed order. Index the original
//! text instead of storing a second growing copy of the meeting.
use super::{
    append_labeled_live_text, FullSystemLiveRuntime, FullSystemTranscriptionSource as Source,
    LabeledTranscriptSegment,
};
use std::{ops::Range, sync::atomic::Ordering};

struct Turn {
    start_ns: u64,
    source: Source,
    text: Range<usize>,
    ends_chunk: bool,
}

impl Turn {
    fn key(&self) -> (u64, bool) {
        (self.start_ns, self.source == Source::SystemAudio)
    }
}

#[derive(Default)]
pub(super) struct MeetingTranscript {
    pub(super) text: String,
    last_source: Option<Source>,
    turns: Vec<Turn>,
    attempted_turns: usize,
}

pub(super) struct SummaryRequest {
    pub(super) transcript: String,
    pub(super) completed_chunks: u64,
}

impl MeetingTranscript {
    // Transcript-only meetings don't need a second index for summary requests.
    pub(super) fn append_text(&mut self, segments: &[LabeledTranscriptSegment]) {
        for segment in segments {
            append_labeled_live_text(
                &mut self.text,
                &mut self.last_source,
                segment.source,
                segment.text.trim(),
            );
        }
    }

    pub(super) fn append(&mut self, segments: &[LabeledTranscriptSegment]) {
        // Each source completes one request at a time. Preserve provider order
        // on ties within a source and put the microphone first across sources.
        let last = segments
            .iter()
            .enumerate()
            .max_by_key(|(_, s)| (s.start_ns, s.source == Source::SystemAudio))
            .map(|(index, _)| index);
        for (index, segment) in segments.iter().enumerate() {
            let text = segment.text.trim();
            append_labeled_live_text(&mut self.text, &mut self.last_source, segment.source, text);
            let turn = Turn {
                start_ns: segment.start_ns,
                source: segment.source,
                text: self.text.len() - text.len()..self.text.len(),
                ends_chunk: last == Some(index),
            };
            let index = self
                .turns
                .partition_point(|other| other.key() <= turn.key());
            self.turns.insert(index, turn);
        }
    }

    fn request(&mut self, pending_ns: Option<u64>) -> Option<SummaryRequest> {
        let settled = pending_ns.map_or(self.turns.len(), |start| {
            self.turns.partition_point(|turn| turn.start_ns < start)
        });
        // The transcript is append-only. Never resend the same prefix, or
        // regress if an unexpectedly late audio block moves the cutoff back.
        if settled <= self.attempted_turns {
            return None;
        }
        let turns = &self.turns[..settled];
        let completed_chunks = turns.iter().filter(|turn| turn.ends_chunk).count() as u64;
        if completed_chunks == 0 {
            return None;
        }

        // Every current route asks for the transcript so far. A short overlap
        // cannot recover an early fact omitted by a prior summary.
        let mut transcript = String::with_capacity(self.text.len());
        let mut last = None;
        for turn in turns {
            append_labeled_live_text(
                &mut transcript,
                &mut last,
                turn.source,
                &self.text[turn.text.clone()],
            );
        }
        self.attempted_turns = settled;
        Some(SummaryRequest {
            transcript,
            completed_chunks,
        })
    }
}

impl FullSystemLiveRuntime {
    // Snapshot on the speech worker, before spawning the provider task. Only
    // the worker moves audio between queues until Stop takes over and drains.
    pub(super) fn summary_request(&self, final_update: bool) -> Option<SummaryRequest> {
        if !self.summaries_enabled || self.summary_disabled.load(Ordering::Relaxed) {
            return None;
        }
        let mut transcript = self.transcript.lock().unwrap();
        if transcript.attempted_turns == transcript.turns.len() {
            return None;
        }
        let pending_ns = if final_update {
            None
        } else {
            self.pending_audio_start_ns()
        };
        transcript.request(pending_ns)
    }

    fn pending_audio_start_ns(&self) -> Option<u64> {
        let audio = self.audio_state.lock().unwrap();
        let queued = self.pending.lock().unwrap();
        [
            audio.microphone.pending_start_ns(),
            audio.system.pending_start_ns(),
            audio.stage.pending_start_ns(),
        ]
        .into_iter()
        .flatten()
        .chain(
            audio
                .in_flight
                .iter()
                .flat_map(|item| &item.chunk.source_samples)
                .map(|block| block.capture_ns),
        )
        .chain(
            queued
                .iter()
                .flat_map(|delta| &delta.sources)
                .map(|block| block.capture_ns),
        )
        .min()
    }
}

#[cfg(test)]
mod tests {
    use super::super::{
        append_full_system_live_audio_delta,
        commit_full_system_live_transcription_segments as commit, flush_full_system_live_audio,
        mark_full_system_live_transcription_failure, queue_capture_delta, record_summary_result,
        take_next_full_system_live_chunk, FullSystemLiveChunk,
        FullSystemSessionTranscriptionSamples, FullSystemTranscriptionSourceSamples as Block,
        LiveSummaryResult, MeetingPart, TRANSCRIPTION_FAILURE_NOTICE,
    };
    use super::*;
    use std::sync::Arc;
    use Source::{Microphone, SystemAudio};

    fn turn(start_ns: u64, source: Source, text: &str) -> LabeledTranscriptSegment {
        LabeledTranscriptSegment {
            start_ns,
            end_ns: start_ns + 1,
            source,
            text: text.into(),
            approximate: false,
        }
    }

    #[test]
    fn meetings_save_only_transcripts_and_never_request_summaries() {
        let runtime = FullSystemLiveRuntime::new();
        commit(&runtime, &[turn(1, Microphone, "First.")]);
        assert!(runtime.summary_request(false).is_none());
        assert!(runtime.summary_request(true).is_none());
        assert_eq!(runtime.summary_status(), MeetingPart::Unavailable);
        let text = runtime.meeting_text();
        assert_eq!(text.transcript, "Me: First.");
        assert!(text.summary.is_none() && text.prompt.is_none());
    }

    #[tokio::test]
    async fn earlier_audio_blocks_later_turns_through_every_queue_until_settled() {
        let runtime = FullSystemLiveRuntime {
            summaries_enabled: true,
            ..FullSystemLiveRuntime::new()
        };
        let block = Block {
            source: Microphone,
            capture_ns: 10,
            samples: vec![0.5; 480],
        };
        let delta = FullSystemSessionTranscriptionSamples {
            sources: vec![block.clone()],
            mixed: None,
        };
        queue_capture_delta(&runtime, delta).unwrap();
        commit(&runtime, &[turn(5, SystemAudio, "Opening.")]);
        commit(
            &runtime,
            &[
                turn(10, SystemAudio, "Correction."),
                turn(30, SystemAudio, "Closing."),
            ],
        );
        let request = runtime.summary_request(false).unwrap();
        assert_eq!(request.transcript, "Them: Opening.");
        assert_eq!(request.completed_chunks, 1);
        assert!(runtime.summary_request(false).is_none());

        let delta = runtime.pending.lock().unwrap().pop_front().unwrap();
        append_full_system_live_audio_delta(&runtime, delta).unwrap();
        assert!(runtime.summary_request(false).is_none());
        flush_full_system_live_audio(&runtime, None).unwrap();
        assert!(runtime.summary_request(false).is_none());
        let task = take_next_full_system_live_chunk(&runtime, |_, _| {
            Arc::new(tokio::sync::Mutex::new(tauri::async_runtime::spawn(
                async { Ok(vec![]) },
            )))
        })
        .unwrap()
        .unwrap();
        assert!(runtime.summary_request(false).is_none());
        // A delayed, earlier block can arrive behind the in-flight one.
        runtime
            .audio_state
            .lock()
            .unwrap()
            .stage
            .enqueue(FullSystemLiveChunk {
                source_samples: vec![Block {
                    capture_ns: 8,
                    ..block
                }],
            })
            .unwrap();
        assert_eq!(runtime.pending_audio_start_ns(), Some(8));
        super::super::await_full_system_live_transcription_task(&task.transcription_task)
            .await
            .unwrap();
        runtime.audio_state.lock().unwrap().in_flight.clear();
        runtime
            .audio_state
            .lock()
            .unwrap()
            .stage
            .pop_ready(None)
            .unwrap();
        commit(
            &runtime,
            &[turn(10, Microphone, "€20"), turn(10, Microphone, "each.")],
        );
        let request = runtime.summary_request(false).unwrap();
        assert_eq!(
            request.transcript,
            "Them: Opening.\n\nMe: €20 each.\n\nThem: Correction. Closing."
        );
        assert_eq!(request.completed_chunks, 3);
        assert_eq!(
            runtime.meeting_text().transcript,
            "Them: Opening. Correction. Closing.\n\nMe: €20 each."
        );
        assert!(runtime.summary_request(true).is_none());
    }

    #[test]
    fn a_partial_chunk_can_settle_without_another_transcription() {
        let mut transcript = MeetingTranscript::default();
        transcript.append(&[turn(1, Microphone, "First.")]);
        transcript.append(&[
            turn(2, SystemAudio, "Second."),
            turn(4, SystemAudio, "Fourth."),
        ]);
        let partial = transcript.request(Some(3)).unwrap();
        assert_eq!(partial.transcript, "Me: First.\n\nThem: Second.");
        assert_eq!(partial.completed_chunks, 1);
        assert!(transcript.request(Some(3)).is_none());
        // The other track settled to silence. No new chunk count or text.
        let complete = transcript.request(None).unwrap();
        assert_eq!(complete.transcript, "Me: First.\n\nThem: Second. Fourth.");
        assert_eq!(complete.completed_chunks, 2);
        assert!(transcript.request(None).is_none());
    }

    #[test]
    fn failed_and_invalid_attempts_keep_valid_context_and_skip_unchanged_stop() {
        let runtime = FullSystemLiveRuntime {
            summaries_enabled: true,
            ..FullSystemLiveRuntime::new()
        };
        let reply = |text: &str| {
            Ok(LiveSummaryResult {
                summary: text.into(),
                provider_label: "fixture".into(),
            })
        };
        commit(&runtime, &[turn(1, Microphone, "First.")]);
        let first = runtime.summary_request(false).unwrap();
        commit(&runtime, &[turn(3, Microphone, "Third.")]);
        record_summary_result(
            &runtime,
            first.completed_chunks,
            reply(r#"{"current_gist":"First."}"#),
        );
        assert_eq!(runtime.summary_status(), MeetingPart::Pending);
        let previous = runtime.summary_text.lock().unwrap().clone().unwrap();
        mark_full_system_live_transcription_failure(&runtime, false);
        for (result, text) in [
            (reply("not json"), "Fourth."),
            (Err("timeout".into()), "Fifth."),
        ] {
            let next = runtime.summary_request(false).unwrap();
            record_summary_result(&runtime, next.completed_chunks, result);
            assert!(runtime.summary_request(false).is_none());
            assert!(runtime.summary_request(true).is_none());
            assert_eq!(runtime.summarized_chunks.load(Ordering::Acquire), 1);
            assert_eq!(
                runtime.summary_text.lock().unwrap().as_ref(),
                Some(&previous)
            );
            assert!(runtime
                .meeting_text()
                .summary
                .unwrap()
                .contains(TRANSCRIPTION_FAILURE_NOTICE));
            commit(&runtime, &[turn(4, Microphone, text)]);
        }
        commit(&runtime, &[turn(2, SystemAudio, "Second.")]);
        let final_request = runtime.summary_request(true).unwrap();
        assert_eq!(
            final_request.transcript,
            "Me: First.\n\nThem: Second.\n\nMe: Third. Fourth. Fifth."
        );
        record_summary_result(
            &runtime,
            final_request.completed_chunks,
            reply(r#"{"current_gist":"Done."}"#),
        );
        assert_eq!(runtime.summary_status(), MeetingPart::Ready);
        assert!(runtime.summary_request(true).is_none());
    }
}
