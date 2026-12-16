mod groq_health;
use crate::access::{bootstrap_install_state, refresh_entitlement_state, request_claim_token};
use crate::audio_toolkit::short_tap::contains_only_tap_or_room_tone;
use crate::audio_toolkit::{
    apply_custom_words, filter_transcription_output, trim_proxy_upload_audio, DictationAnalysis,
    SpeechEvidence,
};
use crate::diagnostics::{report_byok_transcription_failure, report_missing_byok_api_key};
use crate::dictation_fallback::ProviderFailure;
use crate::groq_client::{self, DirectTranscriptionProvider};
use crate::managers::audio::AudioRecordingManager;
use crate::managers::model::{
    groq_api_model_name, is_cloud_model_id, openai_api_model_name, EngineType, ModelInfo,
    ModelManager, DEFAULT_LOCAL_MODEL_ID, GROQ_MODEL_WHISPER_LARGE_V3,
};
use crate::settings::{
    get_settings, update_settings, AccessState, AppSettings, ModelUnloadTimeout, TrialState,
};
use anyhow::Result;
use groq_health::{GroqHealth, GroqRoute};
use log::{debug, error, info, warn};
use serde::Serialize;
use std::ops::Range;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant, SystemTime};
use tauri::{AppHandle, Emitter};
use tauri_plugin_opener::OpenerExt;
use tokio::sync::Notify;
use tokio::time::timeout;
use transcribe_rs::{
    engines::{
        moonshine::{
            ModelVariant, MoonshineEngine, MoonshineModelParams, MoonshineStreamingEngine,
            StreamingModelParams,
        },
        parakeet::{
            ParakeetEngine, ParakeetInferenceParams, ParakeetModelParams, TimestampGranularity,
        },
        sense_voice::{
            Language as SenseVoiceLanguage, SenseVoiceEngine, SenseVoiceInferenceParams,
            SenseVoiceModelParams,
        },
        whisper::{WhisperEngine, WhisperInferenceParams},
    },
    TranscriptionEngine,
};

#[derive(Clone, Debug, Serialize)]
pub struct ModelStateEvent {
    pub event_type: String,
    pub model_id: Option<String>,
    pub model_name: Option<String>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct MeetingTranscription {
    pub text: String,
    // Offsets in milliseconds from the start of this request.
    pub offsets: Option<(u64, u64)>,
}

impl From<String> for MeetingTranscription {
    fn from(text: String) -> Self {
        Self {
            text,
            offsets: None,
        }
    }
}

enum LoadedEngine {
    Whisper(WhisperEngine),
    Parakeet(ParakeetEngine),
    Moonshine(MoonshineEngine),
    MoonshineStreaming(MoonshineStreamingEngine),
    SenseVoice(SenseVoiceEngine),
}

const SAMPLE_RATE: usize = 16_000;
const CHUNK_SAMPLES: usize = SAMPLE_RATE * 10;
const CHUNK_OVERLAP_SAMPLES: usize = SAMPLE_RATE * 3 / 2; // 1.5s
const CHUNK_FORCE_WAIT_SAMPLES: usize = SAMPLE_RATE * 2; // 2s of additional speech
const CHUNK_POLL_INTERVAL: Duration = Duration::from_millis(500);
const CHUNK_WARMUP_DURATION: Duration = Duration::from_secs(10);
const STOP_IN_FLIGHT_WAIT: Duration = Duration::from_secs(4);
const INCREMENTAL_TAIL_BASE_TIMEOUT: Duration = Duration::from_secs(6);
const INCREMENTAL_TAIL_TIMEOUT_PER_CHUNK: Duration = Duration::from_secs(4);
const INCREMENTAL_TAIL_MAX_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_TOKEN_OVERLAP: usize = 25;
const MODEL_LOADING_WAIT_TIMEOUT: Duration = Duration::from_secs(12);
const LIVE_TRANSCRIPTION_OVERLAP_SAMPLES: usize = SAMPLE_RATE * 10;
const DIRECT_CHUNK_SAFETY_MARGIN_BYTES: usize = 1 * 1024 * 1024;
const PROXY_CHUNK_SAFETY_MARGIN_BYTES: usize = 4 * 1024 * 1024;
const QUIET_AUDIO_TARGET_RMS: f32 = 0.045;
const QUIET_AUDIO_MAX_PEAK: f32 = 0.92;
const QUIET_AUDIO_MAX_GAIN: f32 = 4.0;
const QUIET_AUDIO_MIN_GAIN: f32 = 1.15;
const MIN_INCREMENTAL_FINALIZATION_CHUNKS: u64 = 2;
const MIN_ONE_CHUNK_INCREMENTAL_FINALIZATION_SAMPLES: usize = SAMPLE_RATE * 15;

// Calibrated and activated together with dictation phrase-filter retirement.
// None collects content-free evidence without rejecting audio during calibration.
// Synchronized eight-phase evidence, including model-only terminal context.
const DICTATION_NO_SPEECH_CUTOFF: Option<f32> = Some(0.16);

pub(crate) fn is_accidental_fn_tap(observed_fn_hold: Option<Duration>) -> bool {
    // This is a gesture policy. Pre-roll, upload padding, speech scores, and
    // recognition output cannot turn a tap into an intentional dictation hold.
    observed_fn_hold.is_some_and(|hold| hold < Duration::from_millis(200))
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum DictationPass {
    Primary,
    GroqRecovery,
}

pub(crate) enum DictationTranscription {
    Text(String),
    /// Terminal speech-gate suppression, possibly after earlier ASR invocations.
    NoSpeech,
}

#[derive(Default)]
struct DictationAttemptStats {
    // Client/engine invocations, not proof that an HTTP request was sent.
    attempted: u64,
    completed: u64,
    scribe_recorded_samples_written: usize,
}

/// Explicit microphone-dictation identity, even when analysis is unavailable.
#[derive(Clone)]
pub(crate) struct DictationRequestContext {
    binding_id: String,
    operation_id: u64,
    analysis: Option<DictationAnalysis>,
    attempts: Arc<Mutex<DictationAttemptStats>>,
    groq: Option<Arc<GroqRoute>>,
}

impl DictationRequestContext {
    pub(crate) fn new(
        binding_id: &str,
        operation_id: u64,
        analysis: Option<DictationAnalysis>,
    ) -> Self {
        Self {
            binding_id: binding_id.to_string(),
            operation_id,
            analysis: analysis.filter(|analysis| analysis.matches(binding_id, operation_id)),
            attempts: Arc::new(Mutex::new(DictationAttemptStats::default())),
            groq: None,
        }
    }

    fn is_standalone_dictation(&self, in_meeting: bool) -> bool {
        self.binding_id == "transcribe" && !in_meeting
    }

    pub(crate) fn local_override(&self) -> Option<&str> {
        self.groq.as_ref()?.local_model.as_deref()
    }

    pub(crate) fn record_direct_timeout(&self) {
        if let Some(route) = &self.groq {
            route.finished(Some(groq_client::DirectTranscriptionErrorKind::Timeout));
        }
    }

    fn matches(&self, binding_id: &str, operation_id: u64) -> bool {
        self.binding_id == binding_id && self.operation_id == operation_id
    }

    pub(crate) fn log_attempt(&self, boundary: &str, samples: usize, completed: bool) {
        let mut stats = self.attempts.lock().unwrap();
        if completed {
            stats.completed += 1;
        } else {
            stats.attempted += 1;
        }
        info!(
            "Dictation ASR invocation operation={} boundary={} samples={} completed={} attempted_total={} completed_total={}",
            self.operation_id, boundary, samples, completed, stats.attempted, stats.completed
        );
    }

    pub(crate) fn record_scribe_write(&self, samples: usize) {
        self.attempts
            .lock()
            .unwrap()
            .scribe_recorded_samples_written += samples;
    }

    #[cfg(test)]
    pub(crate) fn scribe_attempts_for_test(&self) -> (u64, u64, usize) {
        let stats = self.attempts.lock().unwrap();
        (
            stats.attempted,
            stats.completed,
            stats.scribe_recorded_samples_written,
        )
    }

    fn log_skip(&self, boundary: &str) {
        let stats = self.attempts.lock().unwrap();
        info!(
            "Dictation speech gate suppressed operation={} boundary={} attempted_total={} completed_total={} scribe_recorded_samples_written={}",
            self.operation_id, boundary, stats.attempted, stats.completed, stats.scribe_recorded_samples_written
        );
    }

    fn reject_evidence(
        &self,
        evidence: SpeechEvidence,
        ranges: &[Range<usize>],
        boundary: &str,
    ) -> bool {
        let max_score = match evidence {
            SpeechEvidence::Complete { max_score } if max_score.is_finite() => Some(max_score),
            _ => None,
        };
        let reject = DICTATION_NO_SPEECH_CUTOFF
            .zip(max_score)
            .is_some_and(|(cutoff, score)| score < cutoff);
        info!(
            "Dictation speech gate operation={} boundary={} start={} end={} max_score={:?} enabled={} rejected={}",
            self.operation_id, boundary,
            ranges.first().map_or(0, |range| range.start),
            ranges.last().map_or(0, |range| range.end), max_score,
            DICTATION_NO_SPEECH_CUTOFF.is_some(), reject
        );
        if reject {
            self.log_skip(boundary);
        }
        reject
    }

    pub(crate) fn reject_whole_recording(&self, sample_count: usize, boundary: &str) -> bool {
        let evidence = self
            .analysis
            .as_ref()
            .map(DictationAnalysis::whole_recording_evidence)
            .unwrap_or(SpeechEvidence::Unknown);
        self.reject_evidence(evidence, &[0..sample_count], boundary)
    }

    pub(crate) async fn output_evidence(&self) -> SpeechEvidence {
        match &self.analysis {
            Some(analysis) => analysis.output_evidence().await,
            None => SpeechEvidence::Unknown,
        }
    }

    pub(crate) fn reject_output(
        &self,
        evidence: SpeechEvidence,
        samples: &[f32],
        observed_fn_hold: Option<Duration>,
        transcription: &str,
    ) -> bool {
        if is_accidental_fn_tap(observed_fn_hold) {
            self.log_skip("short_fn_hold_output");
            return true;
        }
        if self.reject_evidence(evidence, &[0..samples.len()], "output") {
            return true;
        }
        if should_suppress_thank_you_output(observed_fn_hold, samples, transcription) {
            self.log_skip("tap_or_room_tone_output");
            return true;
        }
        false
    }

    /// Gate this request while preserving all context in admitted audio.
    fn request_audio(
        &self,
        audio: Vec<f32>,
        range: Range<usize>,
    ) -> Option<(Vec<f32>, DictationRequestAudio)> {
        DictationRequestAudio {
            context: self.clone(),
            pass: DictationPass::Primary,
            source_ranges: Some(vec![range]),
            unique_source_ranges: None,
        }
        .filter(audio)
    }

    fn invalidate(&self) {
        if let Some(analysis) = &self.analysis {
            analysis.invalidate();
        }
    }
}

/// Original retained coordinates for the requested PCM.
#[derive(Clone)]
struct DictationRequestAudio {
    context: DictationRequestContext,
    pass: DictationPass,
    source_ranges: Option<Vec<Range<usize>>>,
    // Original coordinates of this upload chunk's non-overlap portion.
    unique_source_ranges: Option<Vec<Range<usize>>>,
}

impl DictationRequestAudio {
    fn valid_ranges(&self, sample_count: usize) -> Option<&[Range<usize>]> {
        let ranges = self.source_ranges.as_deref()?;
        let mut total = 0usize;
        let mut previous_end = 0usize;
        for range in ranges {
            if range.start < previous_end || range.start > range.end {
                return None;
            }
            total = total.checked_add(range.end.checked_sub(range.start)?)?;
            previous_end = range.end;
        }
        (total == sample_count).then_some(ranges)
    }

    fn slice(&self, range: Range<usize>, sample_count: usize) -> Self {
        let source_ranges = self.valid_ranges(sample_count).and_then(|sources| {
            if range.start > range.end || range.end > sample_count {
                return None;
            }
            let mut mapped = Vec::new();
            let mut offset = 0usize;
            for source in sources {
                let end = offset.checked_add(source.len())?;
                let start_in_slice = range.start.max(offset);
                let end_in_slice = range.end.min(end);
                if start_in_slice < end_in_slice {
                    mapped.push(
                        source.start.checked_add(start_in_slice - offset)?
                            ..source.start.checked_add(end_in_slice - offset)?,
                    );
                }
                offset = end;
            }
            Some(mapped)
        });
        Self {
            context: self.context.clone(),
            pass: self.pass,
            source_ranges,
            unique_source_ranges: self.unique_source_ranges.clone(),
        }
    }

    fn surviving_unique_samples(&self, sample_count: usize) -> Option<usize> {
        let ranges = self.valid_ranges(sample_count)?;
        let other_ranges = self.unique_source_ranges.as_deref()?;
        let mut total = 0usize;
        for range in ranges {
            let first = other_ranges.partition_point(|other| other.end <= range.start);
            for other in &other_ranges[first..] {
                if other.start >= range.end {
                    break;
                }
                let start = range.start.max(other.start);
                let end = range.end.min(other.end);
                total = total.checked_add(end.saturating_sub(start))?;
            }
        }
        Some(total)
    }

    fn filter(mut self, audio: Vec<f32>) -> Option<(Vec<f32>, Self)> {
        // Whole-session evidence is independent of request slicing and ASR padding.
        // Unfinished sessions remain Unknown; completed silence cannot bypass the
        // gate through unavailable or mismatched request coordinates.
        if self.context.reject_whole_recording(audio.len(), "request") {
            return None;
        }
        if self.valid_ranges(audio.len()).is_none() {
            warn!(
                "Dictation speech gate operation={} reason=range_mismatch samples={}",
                self.context.operation_id,
                audio.len()
            );
            self.source_ranges = None;
        }
        Some((audio, self))
    }
}

fn log_dictation_attempt(
    dictation: &Option<DictationRequestAudio>,
    boundary: &str,
    samples: usize,
    completed: bool,
) {
    if let Some(request) = dictation {
        request.context.log_attempt(boundary, samples, completed);
    }
}

fn filter_dictation_request(
    audio: Vec<f32>,
    dictation: Option<DictationRequestAudio>,
) -> Option<(Vec<f32>, Option<DictationRequestAudio>)> {
    match dictation {
        Some(request) => request
            .filter(audio)
            .map(|(audio, request)| (audio, Some(request))),
        None => Some((audio, None)),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CloudTranscriptionRoute {
    DirectGroq,
    DirectOpenAi,
    BackendProxy,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ChunkRange {
    start: usize,
    end: usize,
}

struct IncrementalRuntime {
    stop_requested: AtomicBool,
    stop_wake: Notify,
    failure: Mutex<Option<anyhow::Error>>,
    in_flight: AtomicBool,
    next_chunk_start: AtomicUsize,
    chunk_count: AtomicU64,
    assembled_raw: Mutex<String>,
    dictation: Option<DictationRequestContext>,
}

impl IncrementalRuntime {
    fn stop(&self) {
        self.stop_requested.store(true, Ordering::SeqCst);
        // One worker per session. A permit also covers Stop racing entry to a wait.
        self.stop_wake.notify_one();
    }

    async fn wait_for_poll(&self, interval: Duration) {
        let _ = timeout(interval, self.stop_wake.notified()).await;
    }

    fn has_progress(&self, sample_count: usize) -> bool {
        // Do not introduce a join delay for an unfinished short opening.
        (self.in_flight.load(Ordering::SeqCst)
            && sample_count >= MIN_ONE_CHUNK_INCREMENTAL_FINALIZATION_SAMPLES)
            || self.chunk_count.load(Ordering::Relaxed) > 0
            || self.next_chunk_start.load(Ordering::Relaxed) > 0
            || self
                .failure
                .lock()
                .unwrap()
                .as_ref()
                .is_some_and(|err| err.is::<ProviderFailure>())
    }

    fn with_dictation(dictation: Option<DictationRequestContext>) -> Self {
        Self {
            stop_requested: AtomicBool::new(false),
            stop_wake: Notify::new(),
            failure: Mutex::new(None),
            in_flight: AtomicBool::new(false),
            next_chunk_start: AtomicUsize::new(0),
            chunk_count: AtomicU64::new(0),
            assembled_raw: Mutex::new(String::new()),
            dictation,
        }
    }
}

struct IncrementalSession {
    binding_id: String,
    runtime: Arc<IncrementalRuntime>,
    worker_handle: tauri::async_runtime::JoinHandle<()>,
}

fn normalized_silence_hallucination_text(text: &str) -> String {
    text.chars()
        .flat_map(|ch| ch.to_lowercase())
        .map(|ch| if ch.is_alphanumeric() { ch } else { ' ' })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn should_suppress_thank_you_output(
    observed_fn_hold: Option<Duration>,
    samples: &[f32],
    transcription: &str,
) -> bool {
    // A short Fn hold enables the impact check. Stationary room tone can be
    // retained during any hold, and genuine speech can start in the pre-roll.
    const MAX_TAP_HOLD: Duration = Duration::from_secs(1);
    let short_fn_hold = observed_fn_hold.is_some_and(|hold| hold <= MAX_TAP_HOLD);
    normalized_silence_hallucination_text(transcription) == "thank you"
        && contains_only_tap_or_room_tone(samples, short_fn_hold)
}

fn audio_levels(audio: &[f32]) -> Option<(f32, f32)> {
    if audio.is_empty() {
        return None;
    }

    let mut sum_squares = 0.0f64;
    let mut peak = 0.0f32;

    for &sample in audio {
        let abs = sample.abs();
        peak = peak.max(abs);
        sum_squares += f64::from(sample) * f64::from(sample);
    }

    let rms = (sum_squares / audio.len() as f64).sqrt() as f32;
    Some((rms, peak))
}

pub(crate) fn sanitize_transcription_audio(mut audio: Vec<f32>) -> Vec<f32> {
    for sample in &mut audio {
        if !sample.is_finite() {
            *sample = 0.0;
            continue;
        }

        *sample = (*sample).clamp(-1.0, 1.0);
    }

    audio
}

fn quiet_transcription_audio_gain(levels: (f32, f32)) -> Option<f32> {
    if levels.0 <= 0.0 || levels.1 <= 0.0 || is_effectively_silent(levels) {
        return None;
    }

    let rms_gain = QUIET_AUDIO_TARGET_RMS / levels.0;
    let peak_gain = QUIET_AUDIO_MAX_PEAK / levels.1;
    let gain = rms_gain.min(peak_gain).min(QUIET_AUDIO_MAX_GAIN);
    if gain < QUIET_AUDIO_MIN_GAIN {
        return None;
    }

    Some(gain)
}

fn boost_audio_with_gain(audio: &[f32], gain: f32) -> Vec<f32> {
    audio
        .iter()
        .map(|sample| (sample * gain).clamp(-1.0, 1.0))
        .collect()
}

fn prepare_transcription_audio(audio: Vec<f32>) -> Vec<f32> {
    let audio = sanitize_transcription_audio(audio);
    let Some(levels) = audio_levels(&audio) else {
        return audio;
    };
    let Some(gain) = quiet_transcription_audio_gain(levels) else {
        return audio;
    };

    let boosted_audio = boost_audio_with_gain(&audio, gain);
    if let Some((boosted_rms, boosted_peak)) = audio_levels(&boosted_audio) {
        info!(
            "Boosting quiet transcription audio before provider request (gain={:.2}, rms={:.6}->{:.6}, peak={:.6}->{:.6})",
            gain, levels.0, boosted_rms, levels.1, boosted_peak
        );
    }

    boosted_audio
}

fn is_effectively_silent(levels: (f32, f32)) -> bool {
    const MAX_SILENT_RMS: f32 = 0.0035;
    const MAX_SILENT_PEAK: f32 = 0.02;

    levels.0 <= MAX_SILENT_RMS && levels.1 <= MAX_SILENT_PEAK
}

fn is_near_silent_punctuation_candidate(levels: (f32, f32)) -> bool {
    const MAX_PUNCTUATION_RMS: f32 = 0.005;
    const MAX_PUNCTUATION_PEAK: f32 = 0.05;

    levels.0 <= MAX_PUNCTUATION_RMS && levels.1 <= MAX_PUNCTUATION_PEAK
}

fn is_punctuation_only_transcription(text: &str) -> bool {
    let trimmed = text.trim();
    !trimmed.is_empty() && trimmed.chars().all(|ch| ch.is_ascii_punctuation())
}

fn should_suppress_silence_hallucination(levels: Option<(f32, f32)>, transcription: &str) -> bool {
    const MAX_LOW_ENERGY_RMS: f32 = 0.001;
    const MAX_LOW_ENERGY_PEAK: f32 = 0.04;
    const SILENCE_HALLUCINATIONS: &[&str] =
        &["thank you", "thanks for watching", "thank you for watching"];
    const ALWAYS_SUPPRESS_HALLUCINATIONS: &[&str] = &[
        "subtitles by the amara org community",
        "subtitles by amara org community",
    ];

    let normalized = normalized_silence_hallucination_text(transcription);
    if ALWAYS_SUPPRESS_HALLUCINATIONS.contains(&normalized.as_str()) {
        return true;
    }

    let Some(levels) = levels else {
        return false;
    };

    if is_punctuation_only_transcription(transcription) {
        return is_near_silent_punctuation_candidate(levels);
    }

    if !SILENCE_HALLUCINATIONS.contains(&normalized.as_str()) {
        return false;
    }

    // A brief noise spike can exceed the silence peak limit while overall energy stays very low.
    is_effectively_silent(levels)
        || (levels.0 <= MAX_LOW_ENERGY_RMS && levels.1 <= MAX_LOW_ENERGY_PEAK)
}

fn non_silent_empty_transcription_levels(audio: &[f32], transcription: &str) -> Option<(f32, f32)> {
    if !transcription.trim().is_empty() {
        return None;
    }

    let levels = audio_levels(audio)?;
    if is_effectively_silent(levels) {
        None
    } else {
        Some(levels)
    }
}

fn boost_audio_for_quiet_retry(audio: &[f32], levels: (f32, f32)) -> Option<Vec<f32>> {
    if audio.is_empty() {
        return None;
    }

    quiet_transcription_audio_gain(levels).map(|gain| boost_audio_with_gain(audio, gain))
}

fn choose_local_fallback_model_id(
    available_models: Vec<ModelInfo>,
    preferred_local_model_id: Option<&str>,
) -> Option<String> {
    let mut local_models: Vec<_> = available_models
        .into_iter()
        .filter(|model| model.is_downloaded && !is_cloud_model_id(&model.id))
        .collect();

    if let Some(preferred_id) = preferred_local_model_id {
        if local_models.iter().any(|model| model.id == preferred_id) {
            return Some(preferred_id.to_string());
        }
    }

    if local_models
        .iter()
        .any(|model| model.id == DEFAULT_LOCAL_MODEL_ID)
    {
        return Some(DEFAULT_LOCAL_MODEL_ID.to_string());
    }

    if let Some(recommended) = local_models.iter().find(|model| model.is_recommended) {
        return Some(recommended.id.clone());
    }

    const PRIORITY_IDS: &[&str] = &[
        "parakeet-tdt-0.6b-v3",
        "small",
        "turbo",
        "medium",
        "large",
        "parakeet-tdt-0.6b-v2",
        "moonshine-tiny-streaming-en",
        "moonshine-small-streaming-en",
        "moonshine-medium-streaming-en",
        "sense-voice-int8",
        "moonshine-base",
    ];
    for priority_id in PRIORITY_IDS {
        if local_models.iter().any(|model| model.id == *priority_id) {
            return Some((*priority_id).to_string());
        }
    }

    local_models.sort_by(|a, b| a.id.cmp(&b.id));
    local_models.first().map(|model| model.id.clone())
}

fn normalize_stitch_token(token: &str) -> String {
    let trimmed = token.trim_matches(|c: char| !c.is_alphanumeric());
    if trimmed.is_empty() {
        token.trim().to_lowercase()
    } else {
        trimmed.to_lowercase()
    }
}

fn append_stitched_text(existing: &mut String, incoming: &str) {
    let incoming_trimmed = incoming.trim();
    if incoming_trimmed.is_empty() {
        return;
    }

    if existing.trim().is_empty() {
        *existing = incoming_trimmed.to_string();
        return;
    }

    let existing_tokens: Vec<&str> = existing.split_whitespace().collect();
    let incoming_tokens: Vec<&str> = incoming_trimmed.split_whitespace().collect();
    if existing_tokens.is_empty() || incoming_tokens.is_empty() {
        if !existing.ends_with(' ') {
            existing.push(' ');
        }
        existing.push_str(incoming_trimmed);
        return;
    }

    let max_overlap = existing_tokens
        .len()
        .min(incoming_tokens.len())
        .min(MAX_TOKEN_OVERLAP);
    let mut overlap = 0usize;

    for candidate in (1..=max_overlap).rev() {
        let existing_suffix = &existing_tokens[existing_tokens.len() - candidate..];
        let incoming_prefix = &incoming_tokens[..candidate];
        let matches = existing_suffix
            .iter()
            .zip(incoming_prefix.iter())
            .all(|(a, b)| normalize_stitch_token(a) == normalize_stitch_token(b));
        if matches {
            overlap = candidate;
            break;
        }
    }

    let remainder = incoming_tokens[overlap..].join(" ");
    if remainder.is_empty() {
        return;
    }

    if !existing.ends_with(' ') {
        existing.push(' ');
    }
    existing.push_str(&remainder);
}

pub(crate) fn stitch_transcription_text(existing: &mut String, incoming: &str) {
    append_stitched_text(existing, incoming);
}

fn has_enough_incremental_chunks_for_finalization(chunk_count: u64) -> bool {
    chunk_count >= MIN_INCREMENTAL_FINALIZATION_CHUNKS
}

fn has_enough_incremental_progress_for_finalization(chunk_count: u64, sample_count: usize) -> bool {
    has_enough_incremental_chunks_for_finalization(chunk_count)
        || (chunk_count >= 1 && sample_count >= MIN_ONE_CHUNK_INCREMENTAL_FINALIZATION_SAMPLES)
}

// Short openings are reusable only for standalone direct Groq. Proxy
// accounting and all other routes keep the established 15-second rule.
fn incremental_tail_start(
    chunk_count: u64,
    covered: usize,
    sample_count: usize,
    direct_opening: bool,
) -> Option<usize> {
    if covered == 0 || covered > sample_count || sample_count < CHUNK_SAMPLES {
        return None;
    }
    if !has_enough_incremental_progress_for_finalization(chunk_count, sample_count) {
        if !direct_opening || chunk_count != 1 || covered != CHUNK_SAMPLES {
            return None;
        }
        if covered == sample_count {
            return Some(covered);
        }
    }
    Some(covered.saturating_sub(CHUNK_OVERLAP_SAMPLES))
}

fn incremental_tail_timeout(chunk_count: u64) -> Duration {
    let timeout = INCREMENTAL_TAIL_BASE_TIMEOUT
        + INCREMENTAL_TAIL_TIMEOUT_PER_CHUNK.saturating_mul(chunk_count as u32);
    timeout.min(INCREMENTAL_TAIL_MAX_TIMEOUT)
}

fn safe_live_chunk_limit_bytes(route: CloudTranscriptionRoute) -> usize {
    match route {
        CloudTranscriptionRoute::DirectGroq => groq_client::DIRECT_GROQ_UPLOAD_LIMIT_BYTES
            .saturating_sub(DIRECT_CHUNK_SAFETY_MARGIN_BYTES),
        CloudTranscriptionRoute::DirectOpenAi => groq_client::DIRECT_OPENAI_UPLOAD_LIMIT_BYTES
            .saturating_sub(DIRECT_CHUNK_SAFETY_MARGIN_BYTES),
        CloudTranscriptionRoute::BackendProxy => groq_client::PROXY_GROQ_UPLOAD_LIMIT_BYTES
            .saturating_sub(PROXY_CHUNK_SAFETY_MARGIN_BYTES),
    }
}

fn max_live_chunk_samples(limit_bytes: usize) -> Result<usize> {
    if limit_bytes <= groq_client::WAV_HEADER_BYTES {
        return Err(anyhow::anyhow!(
            "Configured Groq upload limit is too small for live transcription chunks."
        ));
    }

    let samples = (limit_bytes - groq_client::WAV_HEADER_BYTES) / groq_client::WAV_BYTES_PER_SAMPLE;
    if samples <= LIVE_TRANSCRIPTION_OVERLAP_SAMPLES {
        return Err(anyhow::anyhow!(
            "Configured Groq upload limit leaves no room for live transcription chunks."
        ));
    }

    Ok(samples)
}

fn plan_live_chunk_ranges(sample_count: usize, limit_bytes: usize) -> Result<Vec<ChunkRange>> {
    if sample_count == 0 {
        return Ok(Vec::new());
    }

    let chunk_samples = max_live_chunk_samples(limit_bytes)?;
    let mut ranges = Vec::new();
    let mut start = 0usize;

    while start < sample_count {
        let end = (start + chunk_samples).min(sample_count);
        ranges.push(ChunkRange { start, end });
        if end == sample_count {
            break;
        }

        let next_start = end.saturating_sub(LIVE_TRANSCRIPTION_OVERLAP_SAMPLES);
        if next_start <= start {
            return Err(anyhow::anyhow!(
                "Failed to plan live transcription chunks without overlap deadlock."
            ));
        }
        start = next_start;
    }

    Ok(ranges)
}

fn live_chunk_unique_audio_seconds(chunk: ChunkRange, current_chunk: u32) -> u32 {
    let unique_start = if current_chunk == 1 {
        chunk.start
    } else {
        chunk
            .start
            .saturating_add(LIVE_TRANSCRIPTION_OVERLAP_SAMPLES)
    };
    let unique_samples = chunk.end.saturating_sub(unique_start);
    if unique_samples == 0 {
        0
    } else {
        unique_samples.div_ceil(SAMPLE_RATE) as u32
    }
}

// A shortcut must not wait behind either a pending load or an active inference.
// Only reserve the background load if we can inspect both states immediately.
fn try_reserve_model_preload<T>(
    is_loading: &Mutex<bool>,
    engine: &Mutex<Option<T>>,
    replace_loaded: bool,
) -> bool {
    let Ok(mut loading) = is_loading.try_lock() else {
        return false;
    };
    if *loading {
        return false;
    }
    let engine = match engine.try_lock() {
        Ok(engine) => engine,
        Err(std::sync::TryLockError::WouldBlock) => return false,
        Err(std::sync::TryLockError::Poisoned(poisoned)) => {
            warn!("Engine mutex was poisoned by a previous panic, recovering");
            poisoned.into_inner()
        }
    };
    if engine.is_some() && !replace_loaded {
        return false;
    }
    *loading = true;
    true
}

#[derive(Clone)]
pub struct TranscriptionManager {
    engine: Arc<Mutex<Option<LoadedEngine>>>,
    model_manager: Arc<ModelManager>,
    app_handle: AppHandle,
    current_model_id: Arc<Mutex<Option<String>>>,
    last_activity: Arc<AtomicU64>,
    shutdown_signal: Arc<AtomicBool>,
    watcher_handle: Arc<Mutex<Option<thread::JoinHandle<()>>>>,
    is_loading: Arc<Mutex<bool>>,
    loading_condvar: Arc<Condvar>,
    incremental_session: Arc<Mutex<Option<IncrementalSession>>>,
    dictation_context: Arc<Mutex<Option<DictationRequestContext>>>,
    groq_health: Arc<Mutex<GroqHealth>>,
    cancel_requested: Arc<AtomicBool>,
    cancel_generation: Arc<AtomicU64>,
}

impl TranscriptionManager {
    pub fn new(app_handle: &AppHandle, model_manager: Arc<ModelManager>) -> Result<Self> {
        let manager = Self {
            engine: Arc::new(Mutex::new(None)),
            model_manager,
            app_handle: app_handle.clone(),
            current_model_id: Arc::new(Mutex::new(None)),
            last_activity: Arc::new(AtomicU64::new(
                SystemTime::now()
                    .duration_since(SystemTime::UNIX_EPOCH)
                    .unwrap()
                    .as_millis() as u64,
            )),
            shutdown_signal: Arc::new(AtomicBool::new(false)),
            watcher_handle: Arc::new(Mutex::new(None)),
            is_loading: Arc::new(Mutex::new(false)),
            loading_condvar: Arc::new(Condvar::new()),
            incremental_session: Arc::new(Mutex::new(None)),
            dictation_context: Arc::new(Mutex::new(None)),
            groq_health: Default::default(),
            cancel_requested: Arc::new(AtomicBool::new(false)),
            cancel_generation: Arc::new(AtomicU64::new(0)),
        };

        // Start the idle watcher
        {
            let app_handle_cloned = app_handle.clone();
            let manager_cloned = manager.clone();
            let shutdown_signal = manager.shutdown_signal.clone();
            let handle = thread::spawn(move || {
                while !shutdown_signal.load(Ordering::Relaxed) {
                    thread::sleep(Duration::from_secs(10)); // Check every 10 seconds

                    // Check shutdown signal again after sleep
                    if shutdown_signal.load(Ordering::Relaxed) {
                        break;
                    }

                    let settings = get_settings(&app_handle_cloned);
                    let timeout_seconds = settings.model_unload_timeout.to_seconds();

                    if let Some(limit_seconds) = timeout_seconds {
                        // Skip polling-based unloading for immediate timeout since transcription handles it directly.
                        if settings.model_unload_timeout == ModelUnloadTimeout::Immediately {
                            continue;
                        }

                        let last = manager_cloned.last_activity.load(Ordering::Relaxed);
                        let now_ms = SystemTime::now()
                            .duration_since(SystemTime::UNIX_EPOCH)
                            .unwrap()
                            .as_millis() as u64;

                        if now_ms.saturating_sub(last) > limit_seconds * 1000 {
                            // idle -> unload
                            if manager_cloned.is_model_loaded() {
                                let unload_start = std::time::Instant::now();
                                debug!("Starting to unload model due to inactivity");

                                if let Ok(()) = manager_cloned.unload_model() {
                                    let _ = app_handle_cloned.emit(
                                        "model-state-changed",
                                        ModelStateEvent {
                                            event_type: "unloaded".to_string(),
                                            model_id: None,
                                            model_name: None,
                                            error: None,
                                        },
                                    );
                                    let unload_duration = unload_start.elapsed();
                                    debug!(
                                        "Model unloaded due to inactivity (took {}ms)",
                                        unload_duration.as_millis()
                                    );
                                }
                            }
                        }
                    }
                }
                debug!("Idle watcher thread shutting down gracefully");
            });
            *manager.watcher_handle.lock().unwrap() = Some(handle);
        }

        Ok(manager)
    }

    /// Lock the engine mutex, recovering from poison if a previous transcription panicked.
    fn lock_engine(&self) -> MutexGuard<'_, Option<LoadedEngine>> {
        self.engine.lock().unwrap_or_else(|poisoned| {
            warn!("Engine mutex was poisoned by a previous panic, recovering");
            poisoned.into_inner()
        })
    }

    pub fn is_model_loaded(&self) -> bool {
        let engine = self.lock_engine();
        engine.is_some()
    }

    pub fn unload_model(&self) -> Result<()> {
        let unload_start = std::time::Instant::now();
        debug!("Starting to unload model");

        {
            let mut engine = self.lock_engine();
            if let Some(ref mut loaded_engine) = *engine {
                match loaded_engine {
                    LoadedEngine::Whisper(ref mut e) => e.unload_model(),
                    LoadedEngine::Parakeet(ref mut e) => e.unload_model(),
                    LoadedEngine::Moonshine(ref mut e) => e.unload_model(),
                    LoadedEngine::MoonshineStreaming(ref mut e) => e.unload_model(),
                    LoadedEngine::SenseVoice(ref mut e) => e.unload_model(),
                }
            }
            *engine = None; // Drop the engine to free memory
            let mut current_model = self.current_model_id.lock().unwrap();
            *current_model = None;
        }

        // Emit unloaded event
        let _ = self.app_handle.emit(
            "model-state-changed",
            ModelStateEvent {
                event_type: "unloaded".to_string(),
                model_id: None,
                model_name: None,
                error: None,
            },
        );

        let unload_duration = unload_start.elapsed();
        debug!(
            "Model unloaded manually (took {}ms)",
            unload_duration.as_millis()
        );
        Ok(())
    }

    /// Unloads the model immediately if the setting is enabled and the model is loaded
    pub fn maybe_unload_immediately(&self, context: &str) {
        let settings = get_settings(&self.app_handle);
        if settings.model_unload_timeout == ModelUnloadTimeout::Immediately
            && self.is_model_loaded()
        {
            info!("Immediately unloading model after {}", context);
            if let Err(e) = self.unload_model() {
                warn!("Failed to immediately unload model: {}", e);
            }
        }
    }

    fn resolve_byok_groq_api_key(&self) -> Option<String> {
        let settings = get_settings(&self.app_handle);
        match crate::byok_secrets::load_groq_api_key(&self.app_handle, &settings) {
            Ok(Some(key)) => {
                let key = key.trim();
                if !key.is_empty() {
                    return Some(key.to_string());
                }
            }
            Ok(None) => {}
            Err(error) => {
                warn!("Failed to load Groq BYOK key: {}", error);
            }
        }

        None
    }

    fn resolve_byok_openai_api_key(&self) -> Option<String> {
        let settings = get_settings(&self.app_handle);
        match crate::byok_secrets::load_openai_api_key(&self.app_handle, &settings) {
            Ok(Some(key)) => {
                let key = key.trim();
                if !key.is_empty() {
                    return Some(key.to_string());
                }
            }
            Ok(None) => {}
            Err(error) => {
                warn!("Failed to load OpenAI BYOK key: {}", error);
            }
        }

        None
    }

    fn sync_cloud_access_state(
        &self,
        trial_state: TrialState,
        access_state: AccessState,
        entitlement_state: crate::settings::EntitlementState,
    ) {
        if let Err(error) = update_settings(&self.app_handle, |settings| {
            settings.anonymous_trial_state = trial_state;
            settings.access_state = access_state;
            settings.entitlement_state = entitlement_state;
        }) {
            warn!("Failed to save cloud access state: {}", error);
        }
    }

    async fn ensure_backend_access_state(&self) -> Result<AppSettings> {
        let settings = get_settings(&self.app_handle);
        if settings.install_token.trim().is_empty() {
            if let Err(error) = bootstrap_install_state(&self.app_handle).await {
                if matches!(
                    settings.access_state,
                    AccessState::Trialing | AccessState::Subscribed
                ) {
                    warn!(
                        "Backend bootstrap failed; continuing with cached access state for fallback eligibility: {}",
                        error
                    );
                    return Ok(settings);
                }

                return Err(anyhow::anyhow!(error));
            }
        } else {
            if let Err(error) = refresh_entitlement_state(&self.app_handle).await {
                if matches!(
                    settings.access_state,
                    AccessState::Trialing | AccessState::Subscribed
                ) {
                    warn!(
                        "Backend entitlement refresh failed; continuing with cached access state for fallback eligibility: {}",
                        error
                    );
                    return Ok(settings);
                }

                return Err(anyhow::anyhow!(error));
            }
        }

        Ok(get_settings(&self.app_handle))
    }

    async fn handle_blocked_proxy(&self, pass: DictationPass) -> Result<String> {
        if pass == DictationPass::GroqRecovery {
            anyhow::bail!("Groq access is unavailable. Check your Uttr subscription or add a Groq API key in Settings.");
        }
        let claim = request_claim_token(&self.app_handle)
            .await
            .map_err(|error| anyhow::anyhow!(error))?;
        if let Err(error) = self
            .app_handle
            .opener()
            .open_url(claim.claim_url, None::<String>)
        {
            warn!("Failed to open claim URL: {}", error);
        }

        Err(anyhow::anyhow!(
            "Your trial has ended. Finish sign-in and checkout in the browser to continue transcription."
        ))
    }

    fn select_local_fallback_model_id(
        &self,
        preferred_local_model_id: Option<&str>,
    ) -> Option<String> {
        choose_local_fallback_model_id(
            self.model_manager.get_available_models(),
            preferred_local_model_id,
        )
    }

    fn transcribe_with_local_engine(
        &self,
        audio: Vec<f32>,
        settings: &AppSettings,
        required_model: Option<&str>,
    ) -> Result<transcribe_rs::TranscriptionResult> {
        // Perform transcription with the appropriate local engine.
        // We use catch_unwind to prevent engine panics from poisoning the mutex,
        // which would make the app hang indefinitely on subsequent operations.
        let result = {
            let mut engine_guard = self.lock_engine();

            if required_model.is_some_and(|id| self.get_current_model().as_deref() != Some(id)) {
                anyhow::bail!("Local speech model changed before transcription. Please try again.");
            }
            // Take the engine out so we own it during transcription.
            // If the engine panics, we simply don't put it back (effectively unloading it)
            // instead of poisoning the mutex.
            let mut engine = match engine_guard.take() {
                Some(e) => e,
                None => {
                    return Err(anyhow::anyhow!(
                        "Model failed to load after auto-load attempt. Please check your model settings."
                    ));
                }
            };

            // Keep other inference workers from seeing an empty engine during
            // simultaneous meeting speech or a quick dictation. The local call
            // runs on the blocking pool and panics are caught below.

            let transcribe_result = catch_unwind(AssertUnwindSafe(
                || -> Result<transcribe_rs::TranscriptionResult> {
                    match &mut engine {
                        LoadedEngine::Whisper(whisper_engine) => {
                            let whisper_language = if settings.selected_language == "auto" {
                                None
                            } else {
                                let normalized = if settings.selected_language == "zh-Hans"
                                    || settings.selected_language == "zh-Hant"
                                {
                                    "zh".to_string()
                                } else {
                                    settings.selected_language.clone()
                                };
                                Some(normalized)
                            };

                            let params = WhisperInferenceParams {
                                language: whisper_language,
                                translate: settings.translate_to_english,
                                ..Default::default()
                            };

                            whisper_engine
                                .transcribe_samples(audio, Some(params))
                                .map_err(|e| anyhow::anyhow!("Whisper transcription failed: {}", e))
                        }
                        LoadedEngine::Parakeet(parakeet_engine) => {
                            let params = ParakeetInferenceParams {
                                timestamp_granularity: TimestampGranularity::Segment,
                                ..Default::default()
                            };
                            parakeet_engine
                                .transcribe_samples(audio, Some(params))
                                .map_err(|e| {
                                    anyhow::anyhow!("Parakeet transcription failed: {}", e)
                                })
                        }
                        LoadedEngine::Moonshine(moonshine_engine) => moonshine_engine
                            .transcribe_samples(audio, None)
                            .map_err(|e| anyhow::anyhow!("Moonshine transcription failed: {}", e)),
                        LoadedEngine::MoonshineStreaming(streaming_engine) => streaming_engine
                            .transcribe_samples(audio, None)
                            .map_err(|e| {
                                anyhow::anyhow!("Moonshine streaming transcription failed: {}", e)
                            }),
                        LoadedEngine::SenseVoice(sense_voice_engine) => {
                            let language = match settings.selected_language.as_str() {
                                "zh" | "zh-Hans" | "zh-Hant" => SenseVoiceLanguage::Chinese,
                                "en" => SenseVoiceLanguage::English,
                                "ja" => SenseVoiceLanguage::Japanese,
                                "ko" => SenseVoiceLanguage::Korean,
                                "yue" => SenseVoiceLanguage::Cantonese,
                                _ => SenseVoiceLanguage::Auto,
                            };
                            let params = SenseVoiceInferenceParams {
                                language,
                                use_itn: true,
                            };
                            sense_voice_engine
                                .transcribe_samples(audio, Some(params))
                                .map_err(|e| {
                                    anyhow::anyhow!("SenseVoice transcription failed: {}", e)
                                })
                        }
                    }
                },
            ));

            match transcribe_result {
                Ok(inner_result) => {
                    // Success or normal error — put the engine back
                    *engine_guard = Some(engine);
                    inner_result?
                }
                Err(panic_payload) => {
                    drop(engine_guard);
                    // Engine panicked — do NOT put it back (it's in an unknown state).
                    // The engine is dropped here, effectively unloading it.
                    let panic_msg = if let Some(s) = panic_payload.downcast_ref::<&str>() {
                        s.to_string()
                    } else if let Some(s) = panic_payload.downcast_ref::<String>() {
                        s.clone()
                    } else {
                        "unknown panic".to_string()
                    };
                    error!(
                        "Transcription engine panicked: {}. Model has been unloaded.",
                        panic_msg
                    );

                    // Clear the model ID so it will be reloaded on next attempt
                    {
                        let mut current_model = self
                            .current_model_id
                            .lock()
                            .unwrap_or_else(|e| e.into_inner());
                        *current_model = None;
                    }

                    let _ = self.app_handle.emit(
                        "model-state-changed",
                        ModelStateEvent {
                            event_type: "unloaded".to_string(),
                            model_id: None,
                            model_name: None,
                            error: Some(format!("Engine panicked: {}", panic_msg)),
                        },
                    );

                    return Err(anyhow::anyhow!(
                        "Transcription engine panicked: {}. The model has been unloaded and will reload on next attempt.",
                        panic_msg
                    ));
                }
            }
        };

        Ok(result)
    }

    fn update_last_activity(&self) {
        self.last_activity.store(
            SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .unwrap()
                .as_millis() as u64,
            Ordering::Relaxed,
        );
    }

    fn wait_for_loading_if_needed(&self) {
        let wait_started = Instant::now();
        let mut is_loading = self.is_loading.lock().unwrap();
        while *is_loading {
            if self.cancel_requested.load(Ordering::Relaxed) {
                break;
            }
            if wait_started.elapsed() >= MODEL_LOADING_WAIT_TIMEOUT {
                warn!(
                    "Timed out waiting {}s for model loading; clearing loading flag to avoid deadlock",
                    MODEL_LOADING_WAIT_TIMEOUT.as_secs()
                );
                *is_loading = false;
                self.loading_condvar.notify_all();
                break;
            }
            let (guard, _) = self
                .loading_condvar
                .wait_timeout(is_loading, Duration::from_millis(25))
                .unwrap();
            is_loading = guard;
        }
    }

    fn apply_transcription_filters(
        &self,
        raw_transcription: String,
        settings: &AppSettings,
    ) -> String {
        let corrected_result = if !settings.custom_words.is_empty() {
            apply_custom_words(
                &raw_transcription,
                &settings.custom_words,
                settings.word_correction_threshold,
            )
        } else {
            raw_transcription
        };

        filter_transcription_output(&corrected_result)
    }

    pub(crate) fn finish_live_dictation(
        &self,
        raw: String,
        samples: &[f32],
    ) -> DictationTranscription {
        let text = self.filter_with_audio_levels(
            raw,
            &get_settings(&self.app_handle),
            audio_levels(samples),
            DICTATION_NO_SPEECH_CUTOFF.is_some(),
        );
        if text.trim().is_empty() {
            DictationTranscription::NoSpeech
        } else {
            DictationTranscription::Text(text)
        }
    }

    fn filter_with_audio_levels(
        &self,
        raw_transcription: String,
        settings: &AppSettings,
        levels: Option<(f32, f32)>,
        retire_phrase_filter: bool,
    ) -> String {
        let mut filtered_result = self.apply_transcription_filters(raw_transcription, settings);
        let suppress = if retire_phrase_filter {
            is_punctuation_only_transcription(&filtered_result)
                && levels.is_some_and(is_near_silent_punctuation_candidate)
        } else {
            should_suppress_silence_hallucination(levels, &filtered_result)
        };
        if suppress {
            info!("Suppressing likely silence hallucination for near-silent audio");
            filtered_result.clear();
        }

        filtered_result
    }

    fn transcribe_raw_local_with_settings(
        &self,
        audio: Vec<f32>,
        settings: &AppSettings,
        dictation: Option<DictationRequestAudio>,
    ) -> Result<DictationTranscription> {
        self.update_last_activity();

        if self.cancel_requested.load(Ordering::Relaxed) {
            return Err(anyhow::anyhow!("Transcription cancelled"));
        }

        if audio.is_empty() {
            return Ok(DictationTranscription::Text(String::new()));
        }

        let audio = prepare_transcription_audio(audio);
        let required_model = dictation
            .as_ref()
            .and_then(|request| request.context.local_override())
            .map(str::to_owned);
        if let Some(model_id) = &required_model {
            self.wait_for_loading_if_needed();
            if self.is_cancel_requested() {
                anyhow::bail!("Transcription cancelled");
            }
            if !self.is_model_loaded() || self.get_current_model().as_ref() != Some(model_id) {
                self.load_model(model_id)?;
            }
        } else {
            self.ensure_local_model_loaded();
        }

        let engine_guard = self.lock_engine();
        if engine_guard.is_none() {
            return Err(anyhow::anyhow!("Model is not loaded for transcription."));
        }
        drop(engine_guard);

        let Some((audio, dictation)) = filter_dictation_request(audio, dictation) else {
            return Ok(DictationTranscription::NoSpeech);
        };
        let sample_count = audio.len();
        log_dictation_attempt(&dictation, "local", sample_count, false);
        let result = self.transcribe_with_local_engine(audio, settings, required_model.as_deref());
        if result.is_ok() {
            log_dictation_attempt(&dictation, "local", sample_count, true);
        }
        result.map(|result| DictationTranscription::Text(result.text))
    }

    async fn transcribe_raw_local_with_settings_async(
        &self,
        audio: Vec<f32>,
        settings: &AppSettings,
        dictation: Option<DictationRequestAudio>,
    ) -> Result<DictationTranscription> {
        let manager = self.clone();
        let settings_owned = settings.clone();
        match tauri::async_runtime::spawn_blocking(move || {
            manager.transcribe_raw_local_with_settings(audio, &settings_owned, dictation)
        })
        .await
        {
            Ok(result) => result,
            Err(join_err) => Err(anyhow::anyhow!(
                "Local transcription task failed to join: {}",
                join_err
            )),
        }
    }

    async fn transcribe_with_direct_groq(
        &self,
        model_id: &str,
        audio: Vec<f32>,
        settings: &AppSettings,
        allow_local_fallback_on_cloud_error: bool,
        dictation: Option<DictationRequestAudio>,
    ) -> Result<DictationTranscription> {
        let groq_model = groq_api_model_name(model_id)
            .ok_or_else(|| anyhow::anyhow!("Unknown Groq model id: {}", model_id))?;
        let api_key = match self.resolve_byok_groq_api_key() {
            Some(api_key) => api_key,
            None => {
                let error = report_missing_byok_api_key(
                    settings,
                    DirectTranscriptionProvider::Groq,
                    model_id,
                    audio.len(),
                    "Groq API key is required for hidden BYOK mode.",
                );
                return Err(anyhow::anyhow!(error.to_string()));
            }
        };

        let Some((audio, dictation)) = filter_dictation_request(audio, dictation) else {
            return Ok(DictationTranscription::NoSpeech);
        };
        let direct = dictation.as_ref().and_then(|request| {
            request
                .context
                .groq
                .as_deref()
                .filter(|route| route.eligible(request.pass))
        });
        if let Some(route) = direct {
            route.started();
        }
        log_dictation_attempt(&dictation, "groq", audio.len(), false);
        let request_started = Instant::now();
        let response = groq_client::transcribe_samples_direct(
            &api_key,
            groq_model,
            &audio,
            &settings.selected_language,
            settings.translate_to_english,
        )
        .await;
        if let Some(route) = direct {
            route.finished(response.as_ref().err().map(|err| err.kind()));
        }
        match response {
            Ok(text) => {
                log_dictation_attempt(&dictation, "groq", audio.len(), true);
                Ok(DictationTranscription::Text(text))
            }
            Err(groq_error) => {
                report_byok_transcription_failure(
                    settings,
                    model_id,
                    audio.len(),
                    request_started.elapsed(),
                    &groq_error,
                );

                if !allow_local_fallback_on_cloud_error {
                    return Err(anyhow::Error::new(groq_error).context("Groq transcription failed"));
                }

                let Some((audio, dictation)) = filter_dictation_request(audio, dictation) else {
                    return Ok(DictationTranscription::NoSpeech);
                };
                let fallback_local_model_id = self
                    .select_local_fallback_model_id(
                        self.get_current_model()
                            .filter(|id| !is_cloud_model_id(id))
                            .or_else(|| {
                                if settings.selected_model.is_empty() {
                                    None
                                } else {
                                    Some(settings.selected_model.clone())
                                }
                            })
                            .as_deref(),
                    )
                    .ok_or_else(|| {
                        anyhow::anyhow!(
                            "Groq transcription failed: {}. No downloaded local model available for fallback.",
                            groq_error
                        )
                    })?;

                let local_engine_loaded = {
                    let engine_guard = self.lock_engine();
                    engine_guard.is_some()
                };
                let current_model = self.get_current_model();
                if current_model.as_deref() != Some(fallback_local_model_id.as_str())
                    || !local_engine_loaded
                {
                    warn!(
                        "Switching transcription to local fallback model '{}' after Groq failure",
                        fallback_local_model_id
                    );
                    self.load_model(&fallback_local_model_id).map_err(|load_error| {
                        anyhow::anyhow!(
                            "Groq transcription failed: {}. Local fallback model '{}' failed to load: {}",
                            groq_error,
                            fallback_local_model_id,
                            load_error
                        )
                    })?;
                }

                self.transcribe_raw_local_with_settings_async(audio, settings, dictation)
                    .await
            }
        }
    }

    async fn transcribe_with_direct_openai(
        &self,
        model_id: &str,
        audio: Vec<f32>,
        settings: &AppSettings,
        allow_local_fallback_on_cloud_error: bool,
        dictation: Option<DictationRequestAudio>,
    ) -> Result<DictationTranscription> {
        let openai_model = openai_api_model_name(model_id)
            .ok_or_else(|| anyhow::anyhow!("Unknown OpenAI model id: {}", model_id))?;
        let api_key = match self.resolve_byok_openai_api_key() {
            Some(api_key) => api_key,
            None => {
                let error = report_missing_byok_api_key(
                    settings,
                    DirectTranscriptionProvider::OpenAi,
                    model_id,
                    audio.len(),
                    "OpenAI API key is required for this model.",
                );
                if dictation.is_some() {
                    return Err(ProviderFailure::OpenAi(error.kind()).into());
                }
                return Err(error.into());
            }
        };

        let Some((audio, dictation)) = filter_dictation_request(audio, dictation) else {
            return Ok(DictationTranscription::NoSpeech);
        };
        log_dictation_attempt(&dictation, "openai", audio.len(), false);
        let request_started = Instant::now();
        match groq_client::transcribe_samples_direct_openai(
            &api_key,
            openai_model,
            &audio,
            &settings.selected_language,
            settings.translate_to_english,
        )
        .await
        {
            Ok(text) => {
                log_dictation_attempt(&dictation, "openai", audio.len(), true);
                if !text.trim().is_empty() {
                    return Ok(DictationTranscription::Text(text));
                }

                let Some((audio, dictation)) = filter_dictation_request(audio, dictation) else {
                    return Ok(DictationTranscription::NoSpeech);
                };
                let Some(levels) = non_silent_empty_transcription_levels(&audio, &text) else {
                    return Ok(DictationTranscription::Text(text));
                };

                warn!(
                    "OpenAI returned an empty transcription for non-silent audio (rms={:.6}, peak={:.6}); retrying quiet audio rescue",
                    levels.0,
                    levels.1
                );

                if let Some(boosted_audio) = boost_audio_for_quiet_retry(&audio, levels) {
                    if let Some((boosted_rms, boosted_peak)) = audio_levels(&boosted_audio) {
                        warn!(
                            "Retrying OpenAI transcription with boosted audio (rms={:.6}, peak={:.6})",
                            boosted_rms, boosted_peak
                        );
                    }

                    log_dictation_attempt(
                        &dictation,
                        "openai-quiet-retry",
                        boosted_audio.len(),
                        false,
                    );
                    match groq_client::transcribe_samples_direct_openai(
                        &api_key,
                        openai_model,
                        &boosted_audio,
                        &settings.selected_language,
                        settings.translate_to_english,
                    )
                    .await
                    {
                        Ok(retry_text) if !retry_text.trim().is_empty() => {
                            log_dictation_attempt(
                                &dictation,
                                "openai-quiet-retry",
                                boosted_audio.len(),
                                true,
                            );
                            return Ok(DictationTranscription::Text(retry_text));
                        }
                        Ok(_) => {
                            log_dictation_attempt(
                                &dictation,
                                "openai-quiet-retry",
                                boosted_audio.len(),
                                true,
                            );
                            warn!(
                                "OpenAI quiet audio rescue still returned an empty transcription"
                            );
                        }
                        Err(retry_error) => {
                            report_byok_transcription_failure(
                                settings,
                                model_id,
                                boosted_audio.len(),
                                request_started.elapsed(),
                                &retry_error,
                            );
                            if dictation.is_some() {
                                return Err(ProviderFailure::OpenAi(retry_error.kind()).into());
                            }
                            warn!("OpenAI quiet audio rescue failed: {}", retry_error);
                        }
                    }
                }

                if dictation.is_some() {
                    return Err(ProviderFailure::OpenAiEmpty.into());
                }

                if self.resolve_byok_groq_api_key().is_some() {
                    warn!(
                        "Retrying empty OpenAI transcription with Groq fallback model '{}'",
                        GROQ_MODEL_WHISPER_LARGE_V3
                    );
                    return self
                        .transcribe_with_direct_groq(
                            GROQ_MODEL_WHISPER_LARGE_V3,
                            audio,
                            settings,
                            allow_local_fallback_on_cloud_error,
                            dictation,
                        )
                        .await;
                }

                if !allow_local_fallback_on_cloud_error {
                    return Err(anyhow::anyhow!(
                        "OpenAI returned an empty transcription for non-silent audio and no cloud fallback is configured."
                    ));
                }

                self.transcribe_with_local_fallback_after_cloud_issue(
                    "OpenAI",
                    "returned an empty transcription for non-silent audio",
                    audio,
                    settings,
                    dictation,
                )
                .await
            }
            Err(openai_error) => {
                report_byok_transcription_failure(
                    settings,
                    model_id,
                    audio.len(),
                    request_started.elapsed(),
                    &openai_error,
                );

                if dictation.is_some() {
                    return Err(ProviderFailure::OpenAi(openai_error.kind()).into());
                }
                if !allow_local_fallback_on_cloud_error {
                    return Err(anyhow::anyhow!(
                        "OpenAI transcription failed during incremental chunking: {}",
                        openai_error
                    ));
                }

                let issue = format!("transcription failed: {}", openai_error);
                self.transcribe_with_local_fallback_after_cloud_issue(
                    "OpenAI", &issue, audio, settings, dictation,
                )
                .await
            }
        }
    }

    async fn transcribe_with_local_fallback_after_cloud_issue(
        &self,
        provider_label: &str,
        issue: &str,
        audio: Vec<f32>,
        settings: &AppSettings,
        dictation: Option<DictationRequestAudio>,
    ) -> Result<DictationTranscription> {
        let Some((audio, dictation)) = filter_dictation_request(audio, dictation) else {
            return Ok(DictationTranscription::NoSpeech);
        };
        let fallback_local_model_id = self
            .select_local_fallback_model_id(
                self.get_current_model()
                    .filter(|id| !is_cloud_model_id(id))
                    .or_else(|| {
                        if settings.selected_model.is_empty() {
                            None
                        } else {
                            Some(settings.selected_model.clone())
                        }
                    })
                    .as_deref(),
            )
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "{} {}. No downloaded local model available for fallback.",
                    provider_label,
                    issue
                )
            })?;

        let local_engine_loaded = {
            let engine_guard = self.lock_engine();
            engine_guard.is_some()
        };
        let current_model = self.get_current_model();
        if current_model.as_deref() != Some(fallback_local_model_id.as_str())
            || !local_engine_loaded
        {
            warn!(
                "Switching transcription to local fallback model '{}' after {} issue: {}",
                fallback_local_model_id, provider_label, issue
            );
            self.load_model(&fallback_local_model_id)
                .map_err(|load_error| {
                    anyhow::anyhow!(
                        "{} {}. Local fallback model '{}' failed to load: {}",
                        provider_label,
                        issue,
                        fallback_local_model_id,
                        load_error
                    )
                })?;
        }

        self.transcribe_raw_local_with_settings_async(audio, settings, dictation)
            .await
    }

    async fn transcribe_with_proxy_groq(
        &self,
        model_id: &str,
        audio: Vec<f32>,
        settings: &AppSettings,
        allow_local_fallback_on_cloud_error: bool,
        mut metadata: groq_client::ProxyTranscriptionMetadata<'_>,
        dictation: Option<DictationRequestAudio>,
    ) -> Result<DictationTranscription> {
        let access = self.ensure_backend_access_state().await?;
        let pass = dictation
            .as_ref()
            .map_or(DictationPass::Primary, |request| request.pass);

        if access.access_state == AccessState::Blocked
            && access.anonymous_trial_state != TrialState::New
        {
            return self
                .handle_blocked_proxy(pass)
                .await
                .map(DictationTranscription::Text);
        }

        let Some((audio, dictation)) = filter_dictation_request(audio, dictation) else {
            return Ok(DictationTranscription::NoSpeech);
        };
        let groq_model = groq_api_model_name(model_id)
            .ok_or_else(|| anyhow::anyhow!("Unknown Groq model id: {}", model_id))?;
        let trimmed_audio = trim_proxy_upload_audio(&audio);

        if trimmed_audio.is_empty() {
            info!(
                "Skipping proxy transcription after trimming produced no uploadable audio ({} samples)",
                audio.len()
            );
            self.maybe_unload_immediately("trimmed proxy audio");
            return Ok(DictationTranscription::Text(String::new()));
        }

        if trimmed_audio.len() != audio.len() {
            debug!(
                "Trimmed proxy upload audio from {} to {} samples",
                audio.len(),
                trimmed_audio.len()
            );
        }

        let upload_dictation = dictation
            .as_ref()
            .map(|request| request.slice(0..trimmed_audio.len(), audio.len()));
        let Some((trimmed_audio, upload_dictation)) =
            filter_dictation_request(trimmed_audio, upload_dictation)
        else {
            return Ok(DictationTranscription::NoSpeech);
        };
        if let Some(unique_samples) = upload_dictation
            .as_ref()
            .and_then(|request| request.surviving_unique_samples(trimmed_audio.len()))
        {
            metadata.audio_seconds = Some(unique_samples.div_ceil(SAMPLE_RATE) as u32);
        }
        log_dictation_attempt(&upload_dictation, "proxy", trimmed_audio.len(), false);
        match groq_client::transcribe_samples_with_metadata(
            access.install_token.trim(),
            groq_model,
            &trimmed_audio,
            &settings.selected_language,
            settings.translate_to_english,
            metadata,
        )
        .await
        {
            Ok(result) => {
                log_dictation_attempt(&upload_dictation, "proxy", trimmed_audio.len(), true);
                self.sync_cloud_access_state(
                    result.trial_state,
                    result.access_state,
                    result.entitlement_state,
                );
                Ok(DictationTranscription::Text(result.text))
            }
            Err(error) => {
                if error.is_blocked() && access.anonymous_trial_state != TrialState::New {
                    return self
                        .handle_blocked_proxy(pass)
                        .await
                        .map(DictationTranscription::Text);
                }

                if error.is_retryable()
                    && allow_local_fallback_on_cloud_error
                    && matches!(
                        access.access_state,
                        AccessState::Trialing | AccessState::Subscribed
                    )
                {
                    let Some((audio, dictation)) = filter_dictation_request(audio, dictation)
                    else {
                        return Ok(DictationTranscription::NoSpeech);
                    };
                    let fallback_local_model_id = self
                        .select_local_fallback_model_id(
                            self.get_current_model()
                                .filter(|id| !is_cloud_model_id(id))
                                .or_else(|| {
                                    if settings.selected_model.is_empty() {
                                        None
                                    } else {
                                        Some(settings.selected_model.clone())
                                    }
                                })
                                .as_deref(),
                        )
                        .ok_or_else(|| {
                            anyhow::anyhow!(
                                "Backend transcription failed: {}. No downloaded local model available for fallback.",
                                error.to_message()
                            )
                        })?;

                    let local_engine_loaded = {
                        let engine_guard = self.lock_engine();
                        engine_guard.is_some()
                    };
                    let current_model = self.get_current_model();
                    if current_model.as_deref() != Some(fallback_local_model_id.as_str())
                        || !local_engine_loaded
                    {
                        warn!(
                            "Switching transcription to local fallback model '{}' after backend proxy failure",
                            fallback_local_model_id
                        );
                        self.load_model(&fallback_local_model_id).map_err(|load_error| {
                            anyhow::anyhow!(
                                "Backend transcription failed: {}. Local fallback model '{}' failed to load: {}",
                                error.to_message(),
                                fallback_local_model_id,
                                load_error
                            )
                        })?;
                    }

                    return self
                        .transcribe_raw_local_with_settings_async(audio, settings, dictation)
                        .await;
                }

                Err(anyhow::anyhow!(error.to_message()))
            }
        }
    }

    async fn transcribe_cloud_with_settings(
        &self,
        model_id: &str,
        audio: Vec<f32>,
        settings: &AppSettings,
        allow_local_fallback_on_cloud_error: bool,
        proxy_metadata: groq_client::ProxyTranscriptionMetadata<'_>,
        route: CloudTranscriptionRoute,
        dictation: Option<DictationRequestAudio>,
    ) -> Result<DictationTranscription> {
        let chunk_limit_bytes = safe_live_chunk_limit_bytes(route);
        let chunks = plan_live_chunk_ranges(audio.len(), chunk_limit_bytes)?;

        if chunks.len() <= 1 {
            let Some((audio, dictation)) = filter_dictation_request(audio, dictation) else {
                return Ok(DictationTranscription::NoSpeech);
            };
            return match route {
                CloudTranscriptionRoute::DirectGroq => {
                    self.transcribe_with_direct_groq(
                        model_id,
                        audio,
                        settings,
                        allow_local_fallback_on_cloud_error,
                        dictation,
                    )
                    .await
                }
                CloudTranscriptionRoute::DirectOpenAi => {
                    self.transcribe_with_direct_openai(
                        model_id,
                        audio,
                        settings,
                        allow_local_fallback_on_cloud_error,
                        dictation,
                    )
                    .await
                }
                CloudTranscriptionRoute::BackendProxy => {
                    self.transcribe_with_proxy_groq(
                        model_id,
                        audio,
                        settings,
                        allow_local_fallback_on_cloud_error,
                        proxy_metadata,
                        dictation,
                    )
                    .await
                }
            };
        }

        debug!(
            "Chunking cloud transcription into {} request(s) for source {:?}",
            chunks.len(),
            proxy_metadata.source
        );

        let total_chunks = chunks.len() as u32;
        let mut assembled = String::new();
        let mut completed = false;

        for (index, chunk) in chunks.iter().enumerate() {
            if self.cancel_requested.load(Ordering::Relaxed) {
                return Err(anyhow::anyhow!("Transcription cancelled"));
            }

            let current_chunk = index as u32 + 1;
            let chunk_audio = audio[chunk.start..chunk.end].to_vec();
            let mut request = dictation
                .as_ref()
                .map(|request| request.slice(chunk.start..chunk.end, audio.len()));
            let unique_start = if index == 0 {
                0
            } else {
                LIVE_TRANSCRIPTION_OVERLAP_SAMPLES.min(chunk_audio.len())
            };
            if let Some(request) = request.as_mut() {
                request.unique_source_ranges = request
                    .slice(unique_start..chunk_audio.len(), chunk_audio.len())
                    .source_ranges;
            }
            let Some((chunk_audio, admitted_request)) =
                filter_dictation_request(chunk_audio, request)
            else {
                continue;
            };
            let unique_audio_seconds = admitted_request
                .as_ref()
                .and_then(|admitted| admitted.surviving_unique_samples(chunk_audio.len()))
                .map(|samples| samples.div_ceil(SAMPLE_RATE) as u32)
                .unwrap_or_else(|| live_chunk_unique_audio_seconds(*chunk, current_chunk));
            debug!(
                "Transcribing chunk {} of {} (samples={}, source={:?}, route={:?})",
                current_chunk,
                total_chunks,
                chunk_audio.len(),
                proxy_metadata.source,
                route
            );

            let chunk_result = match route {
                CloudTranscriptionRoute::DirectGroq => {
                    self.transcribe_with_direct_groq(
                        model_id,
                        chunk_audio,
                        settings,
                        allow_local_fallback_on_cloud_error,
                        admitted_request,
                    )
                    .await?
                }
                CloudTranscriptionRoute::DirectOpenAi => {
                    self.transcribe_with_direct_openai(
                        model_id,
                        chunk_audio,
                        settings,
                        allow_local_fallback_on_cloud_error,
                        admitted_request,
                    )
                    .await?
                }
                CloudTranscriptionRoute::BackendProxy => {
                    self.transcribe_with_proxy_groq(
                        model_id,
                        chunk_audio,
                        settings,
                        allow_local_fallback_on_cloud_error,
                        groq_client::ProxyTranscriptionMetadata {
                            source: proxy_metadata.source,
                            chunk_index: Some(current_chunk),
                            chunk_count: Some(total_chunks),
                            audio_seconds: Some(unique_audio_seconds),
                        },
                        admitted_request,
                    )
                    .await?
                }
            };

            if let DictationTranscription::Text(chunk_text) = chunk_result {
                completed = true;
                append_stitched_text(&mut assembled, &chunk_text);
            }
        }

        Ok(if completed {
            DictationTranscription::Text(assembled)
        } else {
            DictationTranscription::NoSpeech
        })
    }

    async fn transcribe_raw_with_settings(
        &self,
        audio: Vec<f32>,
        settings: &AppSettings,
        allow_local_fallback_on_cloud_error: bool,
        proxy_metadata: groq_client::ProxyTranscriptionMetadata<'_>,
        dictation: Option<DictationRequestAudio>,
    ) -> Result<DictationTranscription> {
        self.update_last_activity();

        if self.cancel_requested.load(Ordering::Relaxed) {
            return Err(anyhow::anyhow!("Transcription cancelled"));
        }

        if audio.is_empty() {
            return Ok(DictationTranscription::Text(String::new()));
        }

        let mut routed_settings = None;
        if let Some(request) = &dictation {
            if let Some(route) = request
                .context
                .groq
                .as_ref()
                .filter(|_| request.pass == DictationPass::Primary)
            {
                let resolved = route.settings(settings.clone());
                if route.local_model.is_some() {
                    // Only an admitted primary request can announce the switch.
                    // Fn preview and promotion to Ask Selection never reach here.
                    crate::overlay::show_local_speech_notice(&self.app_handle);
                    return self
                        .transcribe_raw_local_with_settings_async(audio, &resolved, dictation)
                        .await;
                }
                routed_settings = Some(resolved);
            }
        }
        let settings = routed_settings.as_ref().unwrap_or(settings);
        let audio = prepare_transcription_audio(audio);
        let selected_model_id = if settings.selected_model.is_empty() {
            None
        } else {
            Some(settings.selected_model.clone())
        };
        let selected_model_is_cloud = selected_model_id
            .as_deref()
            .map(is_cloud_model_id)
            .unwrap_or(false);

        // If settings explicitly select a cloud model, always start with cloud.
        // This allows cloud-first behavior even if a local fallback model is loaded.
        let active_model_id = if selected_model_is_cloud {
            selected_model_id.clone()
        } else {
            self.get_current_model()
                .filter(|id| !id.is_empty())
                .or_else(|| selected_model_id.clone())
        };

        let is_cloud_model = active_model_id
            .as_deref()
            .map(is_cloud_model_id)
            .unwrap_or(false);

        if !is_cloud_model {
            let Some((audio, dictation)) = filter_dictation_request(audio, dictation) else {
                return Ok(DictationTranscription::NoSpeech);
            };
            self.transcribe_raw_local_with_settings_async(audio, settings, dictation)
                .await
        } else {
            let model_id = active_model_id
                .as_deref()
                .ok_or_else(|| anyhow::anyhow!("No cloud model selected for transcription."))?;

            if openai_api_model_name(model_id).is_some() {
                debug!("Using direct OpenAI routing for cloud transcription");
                return self
                    .transcribe_cloud_with_settings(
                        model_id,
                        audio,
                        settings,
                        allow_local_fallback_on_cloud_error,
                        proxy_metadata,
                        CloudTranscriptionRoute::DirectOpenAi,
                        dictation,
                    )
                    .await;
            }

            if routed_settings.is_some() || self.resolve_byok_groq_api_key().is_some() {
                debug!(
                    "Using direct Groq routing for cloud transcription because a local Groq key is present"
                );
                return self
                    .transcribe_cloud_with_settings(
                        model_id,
                        audio,
                        settings,
                        allow_local_fallback_on_cloud_error,
                        proxy_metadata,
                        CloudTranscriptionRoute::DirectGroq,
                        dictation,
                    )
                    .await;
            }

            self.transcribe_cloud_with_settings(
                model_id,
                audio,
                settings,
                allow_local_fallback_on_cloud_error,
                proxy_metadata,
                CloudTranscriptionRoute::BackendProxy,
                dictation,
            )
            .await
        }
    }

    pub fn load_model(&self, model_id: &str) -> Result<()> {
        let load_start = std::time::Instant::now();
        debug!("Starting to load model: {}", model_id);

        // Emit loading started event
        let _ = self.app_handle.emit(
            "model-state-changed",
            ModelStateEvent {
                event_type: "loading_started".to_string(),
                model_id: Some(model_id.to_string()),
                model_name: None,
                error: None,
            },
        );

        let model_info = self
            .model_manager
            .get_model_info(model_id)
            .ok_or_else(|| anyhow::anyhow!("Model not found: {}", model_id))?;

        if is_cloud_model_id(model_id) {
            {
                let mut engine = self.engine.lock().unwrap();
                *engine = None;
                let mut current_model = self.current_model_id.lock().unwrap();
                *current_model = Some(model_id.to_string());
            }

            let _ = self.app_handle.emit(
                "model-state-changed",
                ModelStateEvent {
                    event_type: "loading_completed".to_string(),
                    model_id: Some(model_id.to_string()),
                    model_name: Some(model_info.name.clone()),
                    error: None,
                },
            );

            debug!("Cloud model selected: {}", model_id);
            return Ok(());
        }

        if !model_info.is_downloaded {
            let error_msg = "Model not downloaded";
            let _ = self.app_handle.emit(
                "model-state-changed",
                ModelStateEvent {
                    event_type: "loading_failed".to_string(),
                    model_id: Some(model_id.to_string()),
                    model_name: Some(model_info.name.clone()),
                    error: Some(error_msg.to_string()),
                },
            );
            return Err(anyhow::anyhow!(error_msg));
        }

        let model_path = self.model_manager.get_model_path(model_id)?;

        // Create appropriate engine based on model type
        let loaded_engine = match model_info.engine_type {
            EngineType::Whisper => {
                let mut engine = WhisperEngine::new();
                engine.load_model(&model_path).map_err(|e| {
                    let error_msg = format!("Failed to load whisper model {}: {}", model_id, e);
                    let _ = self.app_handle.emit(
                        "model-state-changed",
                        ModelStateEvent {
                            event_type: "loading_failed".to_string(),
                            model_id: Some(model_id.to_string()),
                            model_name: Some(model_info.name.clone()),
                            error: Some(error_msg.clone()),
                        },
                    );
                    anyhow::anyhow!(error_msg)
                })?;
                LoadedEngine::Whisper(engine)
            }
            EngineType::Parakeet => {
                let mut engine = ParakeetEngine::new();
                engine
                    .load_model_with_params(&model_path, ParakeetModelParams::int8())
                    .map_err(|e| {
                        let error_msg =
                            format!("Failed to load parakeet model {}: {}", model_id, e);
                        let _ = self.app_handle.emit(
                            "model-state-changed",
                            ModelStateEvent {
                                event_type: "loading_failed".to_string(),
                                model_id: Some(model_id.to_string()),
                                model_name: Some(model_info.name.clone()),
                                error: Some(error_msg.clone()),
                            },
                        );
                        anyhow::anyhow!(error_msg)
                    })?;
                LoadedEngine::Parakeet(engine)
            }
            EngineType::Moonshine => {
                let mut engine = MoonshineEngine::new();
                engine
                    .load_model_with_params(
                        &model_path,
                        MoonshineModelParams::variant(ModelVariant::Base),
                    )
                    .map_err(|e| {
                        let error_msg =
                            format!("Failed to load moonshine model {}: {}", model_id, e);
                        let _ = self.app_handle.emit(
                            "model-state-changed",
                            ModelStateEvent {
                                event_type: "loading_failed".to_string(),
                                model_id: Some(model_id.to_string()),
                                model_name: Some(model_info.name.clone()),
                                error: Some(error_msg.clone()),
                            },
                        );
                        anyhow::anyhow!(error_msg)
                    })?;
                LoadedEngine::Moonshine(engine)
            }
            EngineType::MoonshineStreaming => {
                let mut engine = MoonshineStreamingEngine::new();
                engine
                    .load_model_with_params(&model_path, StreamingModelParams::default())
                    .map_err(|e| {
                        let error_msg = format!(
                            "Failed to load moonshine streaming model {}: {}",
                            model_id, e
                        );
                        let _ = self.app_handle.emit(
                            "model-state-changed",
                            ModelStateEvent {
                                event_type: "loading_failed".to_string(),
                                model_id: Some(model_id.to_string()),
                                model_name: Some(model_info.name.clone()),
                                error: Some(error_msg.clone()),
                            },
                        );
                        anyhow::anyhow!(error_msg)
                    })?;
                LoadedEngine::MoonshineStreaming(engine)
            }
            EngineType::SenseVoice => {
                let mut engine = SenseVoiceEngine::new();
                engine
                    .load_model_with_params(&model_path, SenseVoiceModelParams::int8())
                    .map_err(|e| {
                        let error_msg =
                            format!("Failed to load SenseVoice model {}: {}", model_id, e);
                        let _ = self.app_handle.emit(
                            "model-state-changed",
                            ModelStateEvent {
                                event_type: "loading_failed".to_string(),
                                model_id: Some(model_id.to_string()),
                                model_name: Some(model_info.name.clone()),
                                error: Some(error_msg.clone()),
                            },
                        );
                        anyhow::anyhow!(error_msg)
                    })?;
                LoadedEngine::SenseVoice(engine)
            }
        };

        // Update the current engine and model ID
        {
            let mut engine = self.lock_engine();
            *engine = Some(loaded_engine);
            let mut current_model = self.current_model_id.lock().unwrap();
            *current_model = Some(model_id.to_string());
        }

        // Emit loading completed event
        let _ = self.app_handle.emit(
            "model-state-changed",
            ModelStateEvent {
                event_type: "loading_completed".to_string(),
                model_id: Some(model_id.to_string()),
                model_name: Some(model_info.name.clone()),
                error: None,
            },
        );

        let load_duration = load_start.elapsed();
        debug!(
            "Successfully loaded transcription model: {} (took {}ms)",
            model_id,
            load_duration.as_millis()
        );
        Ok(())
    }

    /// Best-effort preload from the recording coordinator.
    pub fn initiate_model_load(&self) {
        if try_reserve_model_preload(&self.is_loading, &self.engine, false) {
            self.spawn_model_load(None);
        }
    }

    /// Only blocking transcription workers may wait for a busy engine. Retry
    /// the load decision here in case the coordinator had to skip preloading.
    fn ensure_local_model_loaded(&self) {
        {
            let mut is_loading = self.is_loading.lock().unwrap();
            if !*is_loading
                && !self.is_model_loaded()
                && !self.cancel_requested.load(Ordering::Relaxed)
            {
                *is_loading = true;
                self.spawn_model_load(None);
            }
        }
        self.wait_for_loading_if_needed();
    }

    pub(crate) fn preload_local_override(&self, model_id: &str) {
        let replace_loaded = self.get_current_model().as_deref() != Some(model_id);
        if try_reserve_model_preload(&self.is_loading, &self.engine, replace_loaded) {
            self.spawn_model_load(Some(model_id.to_owned()));
        }
    }

    fn spawn_model_load(&self, model_override: Option<String>) {
        let is_loading_flag = Arc::clone(&self.is_loading);
        let loading_condvar = Arc::clone(&self.loading_condvar);
        let self_clone = self.clone();
        thread::spawn(move || {
            struct LoadingStateGuard {
                is_loading: Arc<Mutex<bool>>,
                loading_condvar: Arc<Condvar>,
            }

            impl Drop for LoadingStateGuard {
                fn drop(&mut self) {
                    let mut is_loading = self.is_loading.lock().unwrap();
                    *is_loading = false;
                    self.loading_condvar.notify_all();
                }
            }

            let _loading_guard = LoadingStateGuard {
                is_loading: is_loading_flag,
                loading_condvar,
            };

            let model_id = model_override
                .unwrap_or_else(|| get_settings(&self_clone.app_handle).selected_model);
            let load_result = catch_unwind(AssertUnwindSafe(|| self_clone.load_model(&model_id)));

            match load_result {
                Ok(Ok(())) => {}
                Ok(Err(e)) => error!("Failed to load model '{}': {}", model_id, e),
                Err(panic_payload) => {
                    let panic_msg = if let Some(s) = panic_payload.downcast_ref::<&str>() {
                        s.to_string()
                    } else if let Some(s) = panic_payload.downcast_ref::<String>() {
                        s.clone()
                    } else {
                        "unknown panic".to_string()
                    };
                    error!("Model loading panicked for '{}': {}", model_id, panic_msg);
                }
            }
        });
    }

    pub fn get_current_model(&self) -> Option<String> {
        let current_model = self.current_model_id.lock().unwrap();
        current_model.clone()
    }

    pub(crate) fn choose_dictation_route(
        &self,
        context: &mut DictationRequestContext,
        settings: &AppSettings,
        pressed_at: Instant,
        in_meeting: bool,
    ) {
        if !context.is_standalone_dictation(in_meeting) {
            return;
        }
        let credential = if groq_api_model_name(&settings.selected_model).is_some()
            && !settings.scribe_live_dictation
        {
            crate::byok_secrets::load_groq_api_key(&self.app_handle, settings)
                .ok()
                .flatten()
        } else {
            None
        };
        context.groq = self
            .groq_health
            .lock()
            .unwrap()
            .begin(settings, credential.as_deref(), pressed_at, || {
                let mut models = self.model_manager.downloaded_local_models();
                models.retain(|model| {
                    groq_health::supports_language(model, &settings.selected_language)
                });
                choose_local_fallback_model_id(models, self.get_current_model().as_deref())
            })
            .map(Arc::new);
    }

    pub(crate) fn commit_dictation_route(&self, context: &DictationRequestContext) {
        if let Some(route) = &context.groq {
            self.groq_health
                .lock()
                .unwrap()
                .commit(route, Instant::now());
        }
    }

    pub(crate) fn reset_groq_health(&self) {
        *self.groq_health.lock().unwrap() = GroqHealth::default();
    }

    pub(crate) fn begin_dictation_context(&self, context: DictationRequestContext) {
        if let Some(previous) = self.dictation_context.lock().unwrap().replace(context) {
            previous.invalidate();
        }
    }

    pub(crate) fn dictation_context(
        &self,
        binding_id: &str,
        operation_id: u64,
    ) -> DictationRequestContext {
        self.dictation_context
            .lock()
            .unwrap()
            .as_ref()
            .filter(|context| context.matches(binding_id, operation_id))
            .cloned()
            .unwrap_or_else(|| DictationRequestContext::new(binding_id, operation_id, None))
    }

    pub(crate) fn cancel_dictation_context(&self, binding_id: &str, operation_id: u64) {
        let mut current = self.dictation_context.lock().unwrap();
        if current
            .as_ref()
            .is_some_and(|context| context.matches(binding_id, operation_id))
        {
            if let Some(context) = current.take() {
                context.invalidate();
            }
        }
    }

    pub(crate) fn start_dictation_incremental_session(
        &self,
        binding_id: &str,
        audio_manager: Arc<AudioRecordingManager>,
        context: DictationRequestContext,
    ) -> Result<()> {
        self.start_incremental_session_inner(binding_id, audio_manager, Some(context))
    }

    pub fn start_incremental_session(
        &self,
        binding_id: &str,
        audio_manager: Arc<AudioRecordingManager>,
    ) -> Result<()> {
        self.start_incremental_session_inner(binding_id, audio_manager, None)
    }

    fn start_incremental_session_inner(
        &self,
        binding_id: &str,
        audio_manager: Arc<AudioRecordingManager>,
        dictation: Option<DictationRequestContext>,
    ) -> Result<()> {
        self.clear_cancel_request();

        let settings = get_settings(&self.app_handle);
        if !settings.incremental_transcription_enabled {
            return Ok(());
        }

        if settings.translate_to_english {
            debug!(
                "Skipping incremental session for binding '{}' because translate_to_english is enabled",
                binding_id
            );
            return Ok(());
        }

        let active_model_id = if settings.selected_model.is_empty() {
            self.get_current_model().unwrap_or_default()
        } else {
            settings.selected_model.clone()
        };
        if active_model_id.is_empty() || !is_cloud_model_id(&active_model_id) {
            debug!(
                "Skipping incremental session for binding '{}' because active model '{}' is not cloud",
                binding_id, active_model_id
            );
            return Ok(());
        }

        let runtime = Arc::new(IncrementalRuntime::with_dictation(dictation));
        let binding = binding_id.to_string();
        let manager_clone = self.clone();
        let runtime_clone = runtime.clone();
        let worker_binding = binding.clone();
        let worker_handle = tauri::async_runtime::spawn(async move {
            manager_clone
                .run_incremental_worker(worker_binding, audio_manager, runtime_clone)
                .await;
        });

        let mut guard = self.incremental_session.lock().unwrap();
        if let Some(previous) = guard.take() {
            previous.runtime.stop();
            previous.worker_handle.abort();
        }
        *guard = Some(IncrementalSession {
            binding_id: binding,
            runtime,
            worker_handle,
        });

        Ok(())
    }

    async fn run_incremental_worker(
        &self,
        binding_id: String,
        audio_manager: Arc<AudioRecordingManager>,
        runtime: Arc<IncrementalRuntime>,
    ) {
        let started_at = Instant::now();
        let mut speech_buffer = Vec::<f32>::new();
        let mut saw_pause = false;

        loop {
            if runtime.stop_requested.load(Ordering::Relaxed)
                || runtime.failure.lock().unwrap().is_some()
                || self.cancel_requested.load(Ordering::Relaxed)
            {
                break;
            }

            if started_at.elapsed() < CHUNK_WARMUP_DURATION {
                runtime.wait_for_poll(Duration::from_millis(200)).await;
                continue;
            }

            let drained = audio_manager.drain_recording_delta(&binding_id);
            let mut made_progress = false;

            if let Some(delta) = drained {
                if !delta.samples.is_empty() {
                    speech_buffer.extend_from_slice(&delta.samples);
                    made_progress = true;
                }
                if delta.saw_pause {
                    saw_pause = true;
                }
            }

            'chunking: loop {
                let next_start = runtime.next_chunk_start.load(Ordering::Relaxed);
                let available = speech_buffer.len().saturating_sub(next_start);
                if available < CHUNK_SAMPLES {
                    break;
                }

                let extra_after_min = available - CHUNK_SAMPLES;
                if !saw_pause && extra_after_min < CHUNK_FORCE_WAIT_SAMPLES {
                    break;
                }

                let chunk_end = next_start + CHUNK_SAMPLES;
                let chunk_start = next_start.saturating_sub(CHUNK_OVERLAP_SAMPLES);
                let chunk_samples = speech_buffer[chunk_start..chunk_end].to_vec();
                let (chunk_samples, dictation_request) = if let Some(context) = &runtime.dictation {
                    let Some((samples, request)) =
                        context.request_audio(chunk_samples, chunk_start..chunk_end)
                    else {
                        runtime.next_chunk_start.store(chunk_end, Ordering::Relaxed);
                        saw_pause = false;
                        made_progress = true;
                        continue 'chunking;
                    };
                    (samples, Some(request))
                } else {
                    (chunk_samples, None)
                };

                runtime.in_flight.store(true, Ordering::SeqCst);
                if runtime.stop_requested.load(Ordering::SeqCst) {
                    runtime.in_flight.store(false, Ordering::SeqCst);
                    break 'chunking;
                }
                let chunk_st = Instant::now();
                let settings = get_settings(&self.app_handle);
                let chunk_result = self
                    .transcribe_raw_with_settings(
                        chunk_samples,
                        &settings,
                        false,
                        groq_client::ProxyTranscriptionMetadata::default(),
                        dictation_request,
                    )
                    .await;

                match chunk_result {
                    Ok(DictationTranscription::NoSpeech) => {
                        runtime.next_chunk_start.store(chunk_end, Ordering::Relaxed);
                        saw_pause = false;
                        made_progress = true;
                    }
                    Ok(DictationTranscription::Text(chunk_text)) => {
                        if self.cancel_requested.load(Ordering::Relaxed) {
                            break 'chunking;
                        }
                        let mut assembled = runtime.assembled_raw.lock().unwrap();
                        append_stitched_text(&mut assembled, &chunk_text);
                        runtime.next_chunk_start.store(chunk_end, Ordering::Relaxed);
                        let count = runtime.chunk_count.fetch_add(1, Ordering::Relaxed) + 1;
                        debug!(
                            "Incremental chunk {} completed in {}ms (speech_len={} samples)",
                            count,
                            chunk_st.elapsed().as_millis(),
                            chunk_end
                        );
                        saw_pause = false;
                        made_progress = true;
                    }
                    Err(err) => {
                        warn!(
                            "Incremental chunk transcription failed for binding '{}': {}",
                            binding_id, err
                        );
                        *runtime.failure.lock().unwrap() = Some(err);
                    }
                }
                // Publish the completed result before clearing progress. Don't race
                // Stop into discarding an in-flight opening or starting another.
                runtime.in_flight.store(false, Ordering::SeqCst);
                if runtime.stop_requested.load(Ordering::SeqCst)
                    || runtime.failure.lock().unwrap().is_some()
                {
                    break 'chunking;
                }
            }

            if runtime.failure.lock().unwrap().is_some() {
                break;
            }

            if !made_progress {
                runtime.wait_for_poll(CHUNK_POLL_INTERVAL).await;
            }
        }
    }

    pub async fn finish_incremental_session(
        &self,
        binding_id: &str,
        full_samples: &[f32],
    ) -> Result<String> {
        self.finish_incremental_session_inner(binding_id, full_samples, None)
            .await
    }

    pub(crate) async fn finish_dictation_incremental_session(
        &self,
        binding_id: &str,
        operation_id: u64,
        full_samples: &[f32],
    ) -> Result<String> {
        self.finish_incremental_session_inner(binding_id, full_samples, Some(operation_id))
            .await
    }

    async fn finish_incremental_session_inner(
        &self,
        binding_id: &str,
        full_samples: &[f32],
        operation_id: Option<u64>,
    ) -> Result<String> {
        let session = {
            let mut guard = self.incremental_session.lock().unwrap();
            let Some(session) = guard.take() else {
                return Err(anyhow::anyhow!("No active incremental session"));
            };

            if session.binding_id != binding_id
                || operation_id.is_some_and(|operation_id| {
                    !session
                        .runtime
                        .dictation
                        .as_ref()
                        .is_some_and(|context| context.matches(binding_id, operation_id))
                })
            {
                *guard = Some(session);
                return Err(anyhow::anyhow!(
                    "Active incremental session belongs to a different operation"
                ));
            }
            session
        };

        session.runtime.stop();

        // Short utterances cannot produce a full 10s incremental chunk.
        // Skip worker join waiting and fall back to the regular full-pass path.
        if full_samples.len() < CHUNK_SAMPLES {
            session.worker_handle.abort();
            return Err(anyhow::anyhow!(
                "Not enough incremental progress for chunked finalization"
            ));
        }

        if self.cancel_requested.load(Ordering::Relaxed) {
            return Err(anyhow::anyhow!("Transcription cancelled"));
        }

        let mut worker_handle = session.worker_handle;
        match timeout(STOP_IN_FLIGHT_WAIT, async { (&mut worker_handle).await }).await {
            Ok(join_result) => {
                if let Err(join_err) = join_result {
                    warn!("Incremental worker join error: {}", join_err);
                }
            }
            Err(_) => {
                warn!("Timed out waiting for incremental in-flight chunk; aborting worker");
                worker_handle.abort();
            }
        }

        let direct = session
            .runtime
            .dictation
            .as_ref()
            .and_then(|context| context.groq.as_deref())
            .is_some_and(|route| route.eligible(DictationPass::Primary));
        if let Some(error) = session.runtime.failure.lock().unwrap().take() {
            if direct || error.is::<ProviderFailure>() {
                return Err(error);
            }
            let completed_chunk_count = session.runtime.chunk_count.load(Ordering::Relaxed);
            let next_chunk_start = session.runtime.next_chunk_start.load(Ordering::Relaxed);
            if has_enough_incremental_progress_for_finalization(
                completed_chunk_count,
                full_samples.len(),
            ) {
                return self.finalize_completed_incremental_chunks(
                    &session.runtime,
                    completed_chunk_count,
                    next_chunk_start,
                    0,
                    "chunking_failed",
                );
            }
            return Err(anyhow::anyhow!(
                "Incremental chunking failed; using full-pass fallback"
            ));
        }

        if self.cancel_requested.load(Ordering::Relaxed) {
            return Err(anyhow::anyhow!("Transcription cancelled"));
        }

        let completed_chunk_count = session.runtime.chunk_count.load(Ordering::Relaxed);
        let next_chunk_start = session.runtime.next_chunk_start.load(Ordering::Relaxed);
        let short = full_samples.len() < MIN_ONE_CHUNK_INCREMENTAL_FINALIZATION_SAMPLES;
        let tail_start = incremental_tail_start(
            completed_chunk_count,
            next_chunk_start,
            full_samples.len(),
            direct
                && !session
                    .runtime
                    .assembled_raw
                    .lock()
                    .unwrap()
                    .trim()
                    .is_empty(),
        )
        .ok_or_else(|| {
            anyhow::anyhow!("Not enough incremental progress for chunked finalization")
        })?;
        let tail_audio = full_samples[tail_start..].to_vec();
        let (tail_audio, tail_dictation) = if let Some(context) = &session.runtime.dictation {
            context
                .request_audio(
                    tail_audio,
                    tail_start.min(full_samples.len())..full_samples.len(),
                )
                .map(|(audio, request)| (audio, Some(request)))
                .unwrap_or_default()
        } else {
            (tail_audio, None)
        };
        let tail_sample_count = tail_audio.len();
        if short && tail_sample_count != full_samples.len() - tail_start {
            anyhow::bail!("Incremental tail incomplete; using full-pass fallback");
        }
        info!(
            "Incremental finalization state completed_chunks={} next_chunk_start={} full_samples={} tail_samples={}",
            completed_chunk_count,
            next_chunk_start,
            full_samples.len(),
            tail_sample_count
        );

        if !tail_audio.is_empty() {
            session.runtime.in_flight.store(true, Ordering::Relaxed);
            let tail_st = Instant::now();
            let settings = get_settings(&self.app_handle);
            let tail_timeout = incremental_tail_timeout(completed_chunk_count);
            let tail_result = timeout(
                tail_timeout,
                self.transcribe_raw_with_settings(
                    tail_audio,
                    &settings,
                    false,
                    groq_client::ProxyTranscriptionMetadata::default(),
                    tail_dictation,
                ),
            )
            .await;
            session.runtime.in_flight.store(false, Ordering::Relaxed);

            if tail_result.is_err() {
                if let Some(context) = &session.runtime.dictation {
                    context.record_direct_timeout();
                }
            }
            match tail_result {
                Ok(Ok(DictationTranscription::NoSpeech)) if short => {
                    anyhow::bail!("Incremental tail unavailable")
                }
                Ok(Ok(DictationTranscription::NoSpeech)) => {}
                Ok(Ok(DictationTranscription::Text(text))) if short && text.trim().is_empty() => {
                    anyhow::bail!("Incremental tail empty")
                }
                Ok(Ok(DictationTranscription::Text(tail_text))) => {
                    if self.cancel_requested.load(Ordering::Relaxed) {
                        return Err(anyhow::anyhow!("Transcription cancelled"));
                    }
                    let mut assembled = session.runtime.assembled_raw.lock().unwrap();
                    append_stitched_text(&mut assembled, &tail_text);
                    debug!(
                        "Incremental tail processed in {}ms",
                        tail_st.elapsed().as_millis()
                    );
                }
                Ok(Err(err)) if direct || err.is::<ProviderFailure>() => return Err(err),
                Ok(Err(err)) => {
                    warn!(
                        "Incremental tail failed after {} completed chunk(s); using completed chunks: {}",
                        completed_chunk_count, err
                    );
                    return self.finalize_completed_incremental_chunks(
                        &session.runtime,
                        completed_chunk_count,
                        next_chunk_start,
                        tail_sample_count,
                        "tail_failed",
                    );
                }
                Err(_) if direct => {
                    anyhow::bail!("Incremental tail timed out; using full-pass fallback")
                }
                Err(_)
                    if session.runtime.dictation.is_some()
                        && crate::managers::model::openai_api_model_name(
                            &settings.selected_model,
                        )
                        .is_some() =>
                {
                    return Err(ProviderFailure::OpenAi(
                        groq_client::DirectTranscriptionErrorKind::Timeout,
                    )
                    .into());
                }
                Err(_) => {
                    warn!(
                        "Incremental tail timed out after {}s with {} completed chunk(s); using completed chunks",
                        tail_timeout.as_secs(),
                        completed_chunk_count
                    );
                    return self.finalize_completed_incremental_chunks(
                        &session.runtime,
                        completed_chunk_count,
                        next_chunk_start,
                        tail_sample_count,
                        "tail_timed_out",
                    );
                }
            }
        }

        let raw = session.runtime.assembled_raw.lock().unwrap().clone();
        if raw.trim().is_empty() {
            return Err(anyhow::anyhow!(
                "Incremental assembly was empty; using full-pass fallback"
            ));
        }

        if self.cancel_requested.load(Ordering::Relaxed) {
            return Err(anyhow::anyhow!("Transcription cancelled"));
        }

        let settings = get_settings(&self.app_handle);
        let final_result = self.apply_transcription_filters(raw, &settings);
        info!(
            "Incremental transcription finalized with {} chunk(s)",
            completed_chunk_count
        );

        self.maybe_unload_immediately("incremental transcription");

        Ok(final_result)
    }

    fn finalize_completed_incremental_chunks(
        &self,
        runtime: &IncrementalRuntime,
        completed_chunk_count: u64,
        next_chunk_start: usize,
        tail_samples: usize,
        reason: &str,
    ) -> Result<String> {
        let raw = runtime.assembled_raw.lock().unwrap().clone();
        if raw.trim().is_empty() {
            return Err(anyhow::anyhow!(
                "Incremental assembly was empty; using full-pass fallback"
            ));
        }

        if self.cancel_requested.load(Ordering::Relaxed) {
            return Err(anyhow::anyhow!("Transcription cancelled"));
        }

        let settings = get_settings(&self.app_handle);
        let final_result = self.apply_transcription_filters(raw, &settings);
        info!(
            "Incremental transcription finalized from completed chunks reason={} completed_chunks={} next_chunk_start={} tail_samples={}",
            reason,
            completed_chunk_count,
            next_chunk_start,
            tail_samples
        );

        self.maybe_unload_immediately("incremental transcription");

        Ok(final_result)
    }

    pub(crate) fn signal_incremental_stop(
        &self,
        binding_id: &str,
        operation_id: Option<u64>,
    ) -> bool {
        let guard = self.incremental_session.lock().unwrap();
        let Some(session) = guard.as_ref().filter(|session| {
            session.binding_id == binding_id
                && operation_id.is_none_or(|operation| {
                    session
                        .runtime
                        .dictation
                        .as_ref()
                        .is_some_and(|context| context.matches(binding_id, operation))
                })
        }) else {
            return false;
        };
        session.runtime.stop();
        true
    }

    pub(crate) fn has_dictation_incremental_progress(
        &self,
        binding_id: &str,
        operation_id: u64,
        sample_count: usize,
    ) -> bool {
        let guard = self.incremental_session.lock().unwrap();
        guard.as_ref().is_some_and(|session| {
            session
                .runtime
                .dictation
                .as_ref()
                .is_some_and(|context| context.matches(binding_id, operation_id))
                && session.runtime.has_progress(sample_count)
        })
    }

    pub(crate) fn cancel_dictation_incremental_session(&self, binding_id: &str, operation_id: u64) {
        let mut guard = self.incremental_session.lock().unwrap();
        if guard.as_ref().is_some_and(|session| {
            session
                .runtime
                .dictation
                .as_ref()
                .is_some_and(|context| context.matches(binding_id, operation_id))
        }) {
            if let Some(session) = guard.take() {
                session.runtime.stop();
                session.worker_handle.abort();
            }
        }
    }

    pub fn has_incremental_progress(&self, binding_id: &str, sample_count: usize) -> bool {
        let guard = self.incremental_session.lock().unwrap();
        let Some(session) = guard.as_ref() else {
            return false;
        };

        if session.binding_id != binding_id {
            return false;
        }

        session.runtime.has_progress(sample_count)
    }

    pub fn cancel_incremental_session(&self) {
        let mut guard = self.incremental_session.lock().unwrap();
        if let Some(session) = guard.take() {
            session.runtime.stop();
            session.worker_handle.abort();
            debug!("Cancelled incremental transcription session");
        }
    }

    pub fn request_cancel(&self) {
        self.cancel_generation.fetch_add(1, Ordering::Relaxed);
        self.cancel_requested.store(true, Ordering::Relaxed);
        if let Some(context) = self.dictation_context.lock().unwrap().take() {
            context.invalidate();
        }
        self.cancel_incremental_session();
    }

    pub fn clear_cancel_request(&self) {
        self.cancel_requested.store(false, Ordering::Relaxed);
    }

    pub fn is_cancel_requested(&self) -> bool {
        self.cancel_requested.load(Ordering::Relaxed)
    }

    pub fn cancel_generation(&self) -> u64 {
        self.cancel_generation.load(Ordering::Relaxed)
    }

    pub(crate) async fn transcribe_meeting_phrase(
        &self,
        audio: Vec<f32>,
        source: Option<&str>,
    ) -> Result<Vec<MeetingTranscription>> {
        // Quick dictation cancellation must not cancel the meeting's requests.
        let mut manager = self.clone();
        manager.cancel_requested = Arc::new(AtomicBool::new(false));
        let settings = get_settings(&self.app_handle);
        let selected = if settings.selected_model.is_empty() {
            self.get_current_model().unwrap_or_default()
        } else {
            settings.selected_model.clone()
        };
        if is_cloud_model_id(&selected) {
            let text = manager.transcribe_with_source(audio, source).await?;
            return Ok(vec![text.into()]);
        }

        tauri::async_runtime::spawn_blocking(move || {
            manager.update_last_activity();
            manager.ensure_local_model_loaded();
            let levels = audio_levels(&audio);
            let duration_ms = audio.len() as u64 / 16;
            let result = manager.transcribe_with_local_engine(
                prepare_transcription_audio(audio),
                &settings,
                None,
            )?;
            let text = manager.filter_with_audio_levels(result.text, &settings, levels, false);
            manager.maybe_unload_immediately("meeting phrase");
            let segments = result.segments.unwrap_or_default();
            let mut phrases = Vec::new();
            for segment in segments {
                let start = (segment.start * 1000.0).round() as u64;
                let end = ((segment.end * 1000.0).round() as u64).min(duration_ms);
                if !segment.start.is_finite() || !segment.end.is_finite() || start >= end {
                    return Ok(vec![text.into()]);
                }
                phrases.push(MeetingTranscription {
                    text: manager.apply_transcription_filters(segment.text, &settings),
                    offsets: Some((start, end)),
                });
            }
            // Filtering can span model segment boundaries. Preserve the full
            // filtered result and its enclosing interval in that case.
            if phrases
                .iter()
                .map(|s| s.text.trim())
                .collect::<Vec<_>>()
                .join(" ")
                != text.trim()
            {
                let offsets = phrases
                    .first()
                    .zip(phrases.last())
                    .map(|(first, last)| (first.offsets.unwrap().0, last.offsets.unwrap().1));
                return Ok(vec![MeetingTranscription { text, offsets }]);
            }
            Ok(phrases)
        })
        .await?
    }

    pub async fn transcribe_with_source(
        &self,
        audio: Vec<f32>,
        source: Option<&str>,
    ) -> Result<String> {
        self.transcribe_with_source_policy(
            audio,
            source,
            false,
            None,
            &get_settings(&self.app_handle),
            true,
        )
        .await
        .map(|result| match result {
            DictationTranscription::Text(text) => text,
            DictationTranscription::NoSpeech => String::new(),
        })
    }

    pub(crate) async fn transcribe_dictation_with_source(
        &self,
        audio: Vec<f32>,
        source: Option<&str>,
        context: &DictationRequestContext,
        settings: &AppSettings,
        pass: DictationPass,
    ) -> Result<DictationTranscription> {
        if context.reject_whole_recording(audio.len(), "whole") {
            return Ok(DictationTranscription::NoSpeech);
        }
        let sample_count = audio.len();
        let Some((audio, mut request)) = context.request_audio(audio, 0..sample_count) else {
            return Ok(DictationTranscription::NoSpeech);
        };
        request.pass = pass;
        self.transcribe_with_source_policy(
            audio,
            source,
            DICTATION_NO_SPEECH_CUTOFF.is_some(),
            Some(request),
            settings,
            pass == DictationPass::Primary,
        )
        .await
    }

    async fn transcribe_with_source_policy(
        &self,
        audio: Vec<f32>,
        source: Option<&str>,
        retire_phrase_filter: bool,
        dictation: Option<DictationRequestAudio>,
        settings: &AppSettings,
        allow_local_fallback: bool,
    ) -> Result<DictationTranscription> {
        self.update_last_activity();

        let st = std::time::Instant::now();

        debug!("Audio vector length: {}", audio.len());

        if audio.is_empty() {
            debug!("Empty audio vector");
            self.maybe_unload_immediately("empty audio");
            return Ok(DictationTranscription::Text(String::new()));
        }

        let levels = audio_levels(&audio);

        if self.cancel_requested.load(Ordering::Relaxed) {
            return Err(anyhow::anyhow!("Transcription cancelled"));
        }

        let raw_transcription = self
            .transcribe_raw_with_settings(
                audio,
                settings,
                allow_local_fallback,
                groq_client::ProxyTranscriptionMetadata {
                    source,
                    ..Default::default()
                },
                dictation,
            )
            .await?;
        let DictationTranscription::Text(raw_transcription) = raw_transcription else {
            self.maybe_unload_immediately("speech-free transcription");
            return Ok(DictationTranscription::NoSpeech);
        };
        let filtered_result = self.filter_with_audio_levels(
            raw_transcription,
            settings,
            levels,
            retire_phrase_filter,
        );

        let et = std::time::Instant::now();
        let translation_note = if settings.translate_to_english {
            " (translated)"
        } else {
            ""
        };
        info!(
            "Transcription completed in {}ms{}",
            (et - st).as_millis(),
            translation_note
        );

        let final_result = filtered_result;

        log_transcription_result(&final_result);

        self.maybe_unload_immediately("transcription");

        Ok(DictationTranscription::Text(final_result))
    }
}

fn log_transcription_result(result: &str) {
    if result.is_empty() {
        info!("Transcription result is empty");
    } else {
        info!(
            "Transcription result contains {} characters",
            result.chars().count()
        );
    }
}

impl Drop for TranscriptionManager {
    fn drop(&mut self) {
        // This manager is cheaply cloned for worker threads. Only the last live
        // instance should perform global shutdown of shared background state.
        if Arc::strong_count(&self.shutdown_signal) > 1 {
            debug!("Skipping TranscriptionManager shutdown for non-final clone drop");
            return;
        }

        debug!("Shutting down TranscriptionManager");

        self.cancel_incremental_session();

        // Signal the watcher thread to shutdown
        self.shutdown_signal.store(true, Ordering::Relaxed);

        // Wait for the thread to finish gracefully
        if let Some(handle) = self.watcher_handle.lock().unwrap().take() {
            if let Err(e) = handle.join() {
                warn!("Failed to join idle watcher thread: {:?}", e);
            } else {
                debug!("Idle watcher thread joined successfully");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn model_preload_skips_busy_locks_and_only_replaces_an_engine_on_request() {
        let loading = Mutex::new(false);
        let engine = Mutex::new(None);
        for hold_engine in [false, true] {
            thread::scope(|scope| {
                let _loading_guard = (!hold_engine).then(|| loading.lock().unwrap());
                let _engine_guard = hold_engine.then(|| engine.lock().unwrap());
                let (tx, rx) = std::sync::mpsc::channel();
                let (loading, engine) = (&loading, &engine);
                scope.spawn(move || {
                    tx.send(try_reserve_model_preload(loading, engine, false))
                        .unwrap();
                });
                // The competing lock remains held until the preload has returned.
                assert_eq!(rx.recv_timeout(Duration::from_secs(1)), Ok(false));
            });
            assert!(!*loading.lock().unwrap());
        }
        *engine.lock().unwrap() = Some(());
        assert!(!try_reserve_model_preload(&loading, &engine, false));
        assert!(try_reserve_model_preload(&loading, &engine, true));
        assert!(!try_reserve_model_preload(&loading, &engine, true));
        *loading.lock().unwrap() = false;
        *engine.lock().unwrap() = None;
        assert!(try_reserve_model_preload(&loading, &engine, false));
        assert!(*loading.lock().unwrap());
        assert!(!try_reserve_model_preload(&loading, &engine, false));
    }

    #[test]
    fn successful_transcripts_are_not_written_to_logs() {
        thread_local! {
            static MESSAGES: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
        }
        struct CaptureLogger;
        impl log::Log for CaptureLogger {
            fn enabled(&self, _: &log::Metadata) -> bool {
                true
            }
            fn log(&self, record: &log::Record) {
                MESSAGES.with(|messages| messages.borrow_mut().push(record.args().to_string()));
            }
            fn flush(&self) {}
        }
        static LOGGER: CaptureLogger = CaptureLogger;
        static INIT: std::sync::Once = std::sync::Once::new();
        INIT.call_once(|| {
            log::set_logger(&LOGGER).unwrap();
            log::set_max_level(log::LevelFilter::Info);
        });

        let transcript = "PRIVATE_SENTINEL_42 café";
        log_transcription_result(transcript);
        MESSAGES.with(|messages| {
            let messages = messages.borrow();
            assert_eq!(messages.len(), 1);
            assert!(messages[0].contains(&transcript.chars().count().to_string()));
            assert!(!messages[0].contains("PRIVATE_SENTINEL_42"));
            assert!(!messages[0].contains("café"));
        });
    }

    fn model(id: &str, is_downloaded: bool, is_recommended: bool) -> ModelInfo {
        ModelInfo {
            id: id.to_string(),
            name: id.to_string(),
            description: String::new(),
            filename: String::new(),
            url: None,
            size_mb: 0,
            is_downloaded,
            is_downloading: false,
            partial_size: 0,
            is_directory: false,
            engine_type: EngineType::Whisper,
            accuracy_score: 0.0,
            speed_score: 0.0,
            supports_translation: true,
            is_recommended,
            supported_languages: vec![],
            is_custom: false,
        }
    }

    #[test]
    fn sanitize_transcription_audio_replaces_non_finite_and_clamps() {
        let sanitized = sanitize_transcription_audio(vec![
            f32::NAN,
            f32::INFINITY,
            f32::NEG_INFINITY,
            -1.5,
            -0.25,
            0.5,
            2.0,
        ]);

        assert_eq!(sanitized, vec![0.0, 0.0, 0.0, -1.0, -0.25, 0.5, 1.0]);
    }

    #[test]
    fn prepare_transcription_audio_boosts_only_quiet_non_silent_audio() {
        let mut audio = vec![0.0; 512];
        audio[20] = 0.016;
        audio[80] = -0.02;
        audio[140] = 0.012;
        audio[220] = -0.018;
        audio[300] = 0.236;
        let raw_levels = audio_levels(&audio).unwrap();

        let prepared = prepare_transcription_audio(audio);
        let prepared_levels = audio_levels(&prepared).unwrap();

        assert!(prepared_levels.0 > raw_levels.0);
        assert!(prepared_levels.1 <= QUIET_AUDIO_MAX_PEAK + f32::EPSILON);
        assert!(prepared.iter().all(|sample| (-1.0..=1.0).contains(sample)));

        let audio = vec![0.0, 0.0005, -0.0004, 0.0003, 0.0];
        assert_eq!(prepare_transcription_audio(audio.clone()), audio);

        let audio = vec![0.0, 0.2, -0.18, 0.16, -0.12];
        assert_eq!(prepare_transcription_audio(audio.clone()), audio);
    }

    #[test]
    fn only_standalone_microphone_dictation_participates_in_groq_health() {
        for (binding, meeting, expected) in [
            ("transcribe", false, true),
            ("transcribe", true, false),
            ("transcribe_full_system_audio", false, false),
            ("edit_mode", false, false),
            ("file", false, false),
        ] {
            let context = DictationRequestContext::new(binding, 1, None);
            assert_eq!(context.is_standalone_dictation(meeting), expected);
        }
    }

    #[test]
    fn temporary_speech_requires_known_language_or_auto_support() {
        let mut local = model(DEFAULT_LOCAL_MODEL_ID, true, true);
        local.engine_type = EngineType::Parakeet;
        assert!(!groq_health::supports_language(&local, "auto"));
        local.supported_languages.push("en".into());
        assert!(groq_health::supports_language(&local, "en"));
        assert!(!groq_health::supports_language(&local, "auto"));
        assert!(!groq_health::supports_language(&local, "fr"));
        local.supported_languages.push("fr".into());
        assert!(groq_health::supports_language(&local, "auto"));
        local.is_custom = true;
        assert!(!groq_health::supports_language(&local, "auto"));
    }

    #[test]
    fn local_fallback_model_selection_covers_supported_priority_order() {
        let cases = [
            (
                "requested local model",
                vec![model("small", true, false), model("turbo", true, false)],
                Some("turbo"),
                Some("turbo"),
            ),
            (
                "product default",
                vec![
                    model("small", true, false),
                    model(DEFAULT_LOCAL_MODEL_ID, true, false),
                    model("sense-voice-int8", true, true),
                ],
                None,
                Some(DEFAULT_LOCAL_MODEL_ID),
            ),
            (
                "recommended model",
                vec![
                    model("small", true, false),
                    model("medium", true, false),
                    model("sensevoice", true, true),
                ],
                None,
                Some("sensevoice"),
            ),
            (
                "priority model",
                vec![model("foo", true, false), model("small", true, false)],
                None,
                Some("small"),
            ),
            (
                "sorted fallback",
                vec![model("zeta", true, false), model("alpha", true, false)],
                None,
                Some("alpha"),
            ),
            (
                "cloud and unavailable models",
                vec![
                    model("groq-whisper-large-v3", true, false),
                    model("small", false, false),
                ],
                None,
                None,
            ),
        ];

        for (name, models, requested, expected) in cases {
            assert_eq!(
                choose_local_fallback_model_id(models, requested).as_deref(),
                expected,
                "case: {name}"
            );
        }
    }

    #[test]
    fn stitcher_handles_supported_chunk_boundaries() {
        let cases = [
            (
                "repeated boundary words",
                "hello world from the meeting",
                "from the meeting today",
                "hello world from the meeting today",
            ),
            (
                "case and punctuation",
                "Thanks for joining,",
                "joining today everyone",
                "Thanks for joining, today everyone",
            ),
            (
                "no overlap",
                "alpha beta",
                "gamma delta",
                "alpha beta gamma delta",
            ),
        ];

        for (name, initial, next, expected) in cases {
            let mut assembled = initial.to_string();
            append_stitched_text(&mut assembled, next);
            assert_eq!(assembled, expected, "case: {name}");
        }
    }

    #[tokio::test]
    async fn stop_wakes_a_sleeping_worker_and_preserves_in_flight_progress() {
        for stop_before_wait in [true, false] {
            let runtime = IncrementalRuntime::with_dictation(None);
            assert!(!runtime.has_progress(15 * SAMPLE_RATE));
            runtime.in_flight.store(true, Ordering::SeqCst);
            assert!(!runtime.has_progress(14 * SAMPLE_RATE));
            if stop_before_wait {
                runtime.stop();
            }
            let wait = runtime.wait_for_poll(Duration::from_secs(60));
            tokio::pin!(wait);
            if !stop_before_wait {
                assert!(timeout(Duration::from_millis(1), &mut wait).await.is_err());
                runtime.stop();
            }
            timeout(Duration::from_secs(1), wait).await.unwrap();
            assert!(runtime.stop_requested.load(Ordering::SeqCst));
            assert!(runtime.has_progress(15 * SAMPLE_RATE));
            runtime.chunk_count.store(1, Ordering::Relaxed);
            runtime.in_flight.store(false, Ordering::SeqCst);
            assert!(runtime.has_progress(15 * SAMPLE_RATE));
        }
    }

    #[test]
    fn incremental_finalization_policy_covers_progress_and_timeout_boundaries() {
        for (chunks, expected) in [(0, false), (1, false), (2, true)] {
            assert_eq!(
                has_enough_incremental_chunks_for_finalization(chunks),
                expected
            );
        }

        let progress_cases = [
            (1, SAMPLE_RATE * 14, false),
            (1, SAMPLE_RATE * 15, true),
            (2, SAMPLE_RATE * 10, true),
        ];
        for (chunks, samples, expected) in progress_cases {
            assert_eq!(
                has_enough_incremental_progress_for_finalization(chunks, samples),
                expected,
                "chunks={chunks}, samples={samples}"
            );
        }

        for seconds in [9, 10, 12, 14, 15, 16, 20, 24] {
            let samples = seconds * SAMPLE_RATE;
            let start = incremental_tail_start(1, CHUNK_SAMPLES, samples, true);
            assert_eq!(
                start,
                match seconds {
                    9 => None,
                    10 => Some(CHUNK_SAMPLES),
                    _ => Some(CHUNK_SAMPLES - CHUNK_OVERLAP_SAMPLES),
                }
            );
            assert_eq!(
                incremental_tail_start(1, CHUNK_SAMPLES, samples, false).is_some(),
                seconds >= 15
            );
            assert!(incremental_tail_start(0, 0, samples, true).is_none());
            if let Some(start) = start {
                let mut text = String::from("keep this opening");
                if samples > CHUNK_SAMPLES {
                    assert_eq!(start + CHUNK_OVERLAP_SAMPLES, CHUNK_SAMPLES);
                    append_stitched_text(&mut text, "this opening and the last word");
                    assert_eq!(text, "keep this opening and the last word");
                }
            }
        }
        assert!(incremental_tail_start(1, CHUNK_SAMPLES - 1, 14 * SAMPLE_RATE, true).is_none());

        for (chunks, expected_secs) in [(0, 6), (2, 14), (10, 30)] {
            assert_eq!(
                incremental_tail_timeout(chunks),
                Duration::from_secs(expected_secs),
                "chunks={chunks}"
            );
        }
    }

    #[test]
    fn live_chunk_plans_respect_provider_limits_and_proxy_capacity() {
        for route in [
            CloudTranscriptionRoute::DirectGroq,
            CloudTranscriptionRoute::DirectOpenAi,
        ] {
            let limit = safe_live_chunk_limit_bytes(route);
            let ranges = plan_live_chunk_ranges(SAMPLE_RATE * 60 * 31, limit).unwrap();
            assert!(ranges.len() > 1, "route: {route:?}");
            for range in ranges {
                let bytes = groq_client::estimate_wav_size_bytes(range.end - range.start).unwrap();
                assert!(bytes <= limit, "route: {route:?}");
            }
        }

        let sample_count = SAMPLE_RATE * 60 * 80;
        let direct_ranges = plan_live_chunk_ranges(
            sample_count,
            safe_live_chunk_limit_bytes(CloudTranscriptionRoute::DirectGroq),
        )
        .unwrap();
        let proxy_ranges = plan_live_chunk_ranges(
            sample_count,
            safe_live_chunk_limit_bytes(CloudTranscriptionRoute::BackendProxy),
        )
        .unwrap();
        assert!(proxy_ranges.len() < direct_ranges.len());
    }

    #[test]
    fn live_chunk_overlap_only_counts_once_for_usage_seconds() {
        let first = ChunkRange {
            start: 0,
            end: SAMPLE_RATE * 20,
        };
        let second = ChunkRange {
            start: SAMPLE_RATE * 10,
            end: SAMPLE_RATE * 30,
        };

        assert_eq!(live_chunk_unique_audio_seconds(first, 1), 20);
        assert_eq!(live_chunk_unique_audio_seconds(second, 2), 10);
    }

    #[test]
    fn fn_tap_policy_uses_raw_hold_and_preserves_the_exact_minimum() {
        for ms in [0, 86, 111, 143, 199] {
            assert!(is_accidental_fn_tap(Some(Duration::from_millis(ms))));
        }
        assert!(is_accidental_fn_tap(Some(Duration::from_nanos(
            199_999_999
        ))));
        for ms in [200, 201, 945, 1_207] {
            assert!(!is_accidental_fn_tap(Some(Duration::from_millis(ms))));
        }
        assert!(!is_accidental_fn_tap(None));
    }

    #[test]
    fn a_tap_cannot_be_admitted_by_speech_scores_padding_or_recognized_words() {
        let context = DictationRequestContext::new("transcribe", 32, None);
        // A short capture can include loud pre-roll and a padded upload.
        let mut samples = vec![0.1; SAMPLE_RATE / 2];
        samples.resize(SAMPLE_RATE * 2, 0.0);
        for ms in [86, 111, 143] {
            for evidence in [
                SpeechEvidence::Unknown,
                SpeechEvidence::Complete { max_score: 1.0 },
            ] {
                for text in ["Thank you.", "Bye.", "Yes."] {
                    assert!(context.reject_output(
                        evidence,
                        &samples,
                        Some(Duration::from_millis(ms)),
                        text
                    ));
                }
            }
        }
    }

    #[test]
    fn admitted_fn_holds_check_phrase_and_audio_before_suppressing_a_click() {
        let context = DictationRequestContext::new("transcribe", 78, None);
        // A click that the existing speech detector admitted, as both reported taps were.
        let admitted = SpeechEvidence::Complete { max_score: 0.57 };
        let samples = |burst: Range<usize>| -> Vec<f32> {
            (0..SAMPLE_RATE)
                .map(|i| {
                    let phase = std::f32::consts::TAU * 800.0 * i as f32 / SAMPLE_RATE as f32;
                    let amplitude = if burst.contains(&i) { 0.002 } else { 0.0002 };
                    amplitude * phase.sin()
                })
                .collect()
        };
        let click = samples(8_000..8_320);
        for ms in [80, 500, 1_000] {
            assert!(context.reject_output(
                admitted,
                &click,
                Some(Duration::from_millis(ms)),
                "Thank you!",
            ));
        }
        let accepted_hold = Some(Duration::from_millis(200));
        assert!(!context.reject_output(admitted, &click, None, "Thank you."));
        assert!(!context.reject_output(
            admitted,
            &click,
            Some(Duration::from_millis(1_001)),
            "Thank you."
        ));
        assert!(!context.reject_output(admitted, &click, accepted_hold, "Thank you for that."));
        assert!(!context.reject_output(admitted, &click, accepted_hold, "Yes."));
        // A hold that meets the minimum retains speech from the pre-roll.
        let sustained = samples(800..4_000);
        assert!(!context.reject_output(admitted, &sustained, accepted_hold, "Thank you."));
    }

    #[test]
    fn standalone_thank_you_from_steady_room_tone_is_rejected_after_short_or_long_holds() {
        let context = DictationRequestContext::new("transcribe", 3, None);
        let mut seed = 1_u32;
        let mut room = Vec::with_capacity(SAMPLE_RATE * 5);
        for _ in 0..SAMPLE_RATE * 5 {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            room.push((seed as f32 / u32::MAX as f32 - 0.5) * 0.0028);
        }
        // The incident passed the general speech gate with a score of 0.292.
        let evidence = SpeechEvidence::Complete { max_score: 0.292 };
        for (hold_ms, samples) in [(820, &room[..18560]), (3700, &room[..])] {
            let hold = Some(Duration::from_millis(hold_ms));
            assert!(context.reject_output(evidence, samples, hold, "Thank you."));
            assert!(!context.reject_output(evidence, samples, hold, "Thank you for that."));
        }
        // Preserve a soft, voiced sound buried in broadband noise.
        for (i, sample) in room[9000..13000].iter_mut().enumerate() {
            let phase = std::f32::consts::TAU * 170.0 * i as f32 / SAMPLE_RATE as f32;
            *sample += 0.0009 * phase.sin();
        }
        assert!(!context.reject_output(evidence, &room, None, "Thank you."));
    }

    #[test]
    fn silence_hallucination_detection_covers_known_artifacts_and_real_speech() {
        let quiet_levels = audio_levels(&[0.0, 0.0005, -0.0004, 0.0003, 0.0]);
        assert!(should_suppress_silence_hallucination(
            quiet_levels,
            "Thank you!"
        ));
        assert!(should_suppress_silence_hallucination(
            quiet_levels,
            "Subtitles by the Amara.org community"
        ));

        let music_like_levels = audio_levels(&[0.0, 0.08, -0.07, 0.06, -0.05, 0.04]);
        assert!(should_suppress_silence_hallucination(
            music_like_levels,
            "Subtitles by the Amara.org community"
        ));

        let near_silent_levels = Some((0.003402, 0.030187));
        for punctuation in ["?", "..."] {
            assert!(should_suppress_silence_hallucination(
                near_silent_levels,
                punctuation
            ));
        }

        let speech_levels = audio_levels(&[0.0, 0.08, -0.07, 0.06, -0.05, 0.04]);
        assert!(!should_suppress_silence_hallucination(
            speech_levels,
            "thank you"
        ));
        assert!(!should_suppress_silence_hallucination(speech_levels, "?"));

        let mut silent_tap_audio: Vec<f32> = (0..SAMPLE_RATE * 5 / 4)
            .map(|index| if index % 2 == 0 { 0.00074 } else { -0.00074 })
            .collect();
        silent_tap_audio[SAMPLE_RATE / 2] = 0.029622;
        let silent_tap_levels = audio_levels(&silent_tap_audio);
        for (levels, transcription, expected) in [
            (silent_tap_levels, "Thank you.", true),
            (silent_tap_levels, "Thanks for watching!", true),
            (silent_tap_levels, "Thank you for watching.", true),
            (silent_tap_levels, "Please continue.", false),
            (silent_tap_levels, "yes", false),
            (silent_tap_levels, "no", false),
            (Some((0.002, 0.029622)), "Thank you.", false),
            (Some((0.000768, 0.08)), "Thank you.", false),
        ] {
            assert_eq!(
                should_suppress_silence_hallucination(levels, transcription),
                expected,
                "levels={levels:?}, transcription={transcription:?}"
            );
        }
    }

    #[test]
    fn empty_transcription_fallback_only_triggers_for_non_silent_audio() {
        assert_eq!(
            non_silent_empty_transcription_levels(&[0.0, 0.0005, -0.0004, 0.0003], ""),
            None
        );
        assert_eq!(
            non_silent_empty_transcription_levels(&[0.0, 0.08, -0.07, 0.06], "already heard"),
            None
        );
        assert!(non_silent_empty_transcription_levels(&[0.0, 0.08, -0.07, 0.06], "").is_some());
    }
}
