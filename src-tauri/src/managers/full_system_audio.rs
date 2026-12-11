use crate::audio_toolkit::{
    audio::{downmix_to_mono, FrameResampler, MeetingMicrophone, MonoPacket},
    constants::WHISPER_SAMPLE_RATE,
    mix_transcription_pcm_sources,
};
use crate::full_system_audio_bridge::{
    self, FullSystemAudioCaptureConfig, FullSystemAudioCapturedPcm, FullSystemAudioPermissionState,
    FullSystemAudioStartResult, FullSystemAudioStopResult,
};
use crate::managers::audio::AudioRecordingManager;
use crate::managers::transcription::sanitize_transcription_audio;
use anyhow::anyhow;
use log::{debug, warn};
use std::sync::{
    atomic::{AtomicU64, Ordering},
    Arc, Mutex,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FullSystemSessionSourceState {
    Inactive,
    Active,
}

impl Default for FullSystemSessionSourceState {
    fn default() -> Self {
        Self::Inactive
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FullSystemSourceOutcome {
    pub state: FullSystemSessionSourceState,
    pub error: Option<String>,
}

impl FullSystemSourceOutcome {
    fn active() -> Self {
        Self {
            state: FullSystemSessionSourceState::Active,
            error: None,
        }
    }

    fn inactive(error: Option<String>) -> Self {
        Self {
            state: FullSystemSessionSourceState::Inactive,
            error,
        }
    }

    pub fn is_active(&self) -> bool {
        matches!(self.state, FullSystemSessionSourceState::Active)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FullSystemSessionSnapshot {
    pub session_id: u64,
    pub binding_id: String,
    pub system_audio: FullSystemSourceOutcome,
    pub microphone: FullSystemSourceOutcome,
    pub degraded: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FullSystemSessionStartResult {
    pub session: Option<FullSystemSessionSnapshot>,
    pub started: bool,
    pub new_session_started: bool,
    pub bridge_result: Option<FullSystemAudioStartResult>,
    pub system_audio_error: Option<String>,
    pub microphone_error: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FullSystemTranscriptionSource {
    Microphone,
    SystemAudio,
}

#[derive(Debug, Clone, PartialEq)]
pub struct FullSystemTranscriptionSourceSamples {
    pub capture_ns: u64,
    pub source: FullSystemTranscriptionSource,
    pub samples: Vec<f32>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct FullSystemSessionTranscriptionSamples {
    pub mixed: Option<Vec<f32>>,
    pub sources: Vec<FullSystemTranscriptionSourceSamples>,
}

#[derive(Debug, PartialEq)]
pub struct FullSystemSessionStopResult {
    pub session: Option<FullSystemSessionSnapshot>,
    pub stopped: bool,
    pub had_active_session: bool,
    pub bridge_result: Option<FullSystemAudioStopResult>,
    pub transcription_samples: Option<Vec<f32>>,
    pub transcription_source_samples: Vec<FullSystemTranscriptionSourceSamples>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FullSystemSessionState {
    Idle,
    Starting { session_id: u64 },
    Active(FullSystemSessionSnapshot),
    Stopping { session_id: u64 },
}

impl Default for FullSystemSessionState {
    fn default() -> Self {
        Self::Idle
    }
}

impl FullSystemSessionState {
    pub fn is_active(&self) -> bool {
        matches!(self, Self::Active(_))
    }

    pub fn is_idle(&self) -> bool {
        matches!(self, Self::Idle)
    }

    pub fn snapshot(&self) -> Option<FullSystemSessionSnapshot> {
        match self {
            Self::Active(snapshot) => Some(snapshot.clone()),
            _ => None,
        }
    }
}

pub trait MicrophoneCapture: Send + Sync {
    fn start_microphone_capture(
        &self,
        binding_id: &str,
        tap: MeetingMicrophone,
    ) -> Result<(), anyhow::Error>;
    fn stop_microphone_capture(&self, binding_id: &str);
    fn cancel_microphone_capture(&self);
}

impl MicrophoneCapture for AudioRecordingManager {
    fn start_microphone_capture(
        &self,
        binding_id: &str,
        tap: MeetingMicrophone,
    ) -> Result<(), anyhow::Error> {
        if self.try_start_with_meeting_tap(binding_id, Some(tap)) {
            Ok(())
        } else {
            Err(anyhow!("Microphone capture could not start."))
        }
    }

    fn stop_microphone_capture(&self, binding_id: &str) {
        // The recorder returns filtered dictation PCM. Only the raw tap belongs
        // to the meeting, including the final packets before Stop.
        self.stop_recording_unpadded(binding_id);
    }

    fn cancel_microphone_capture(&self) {
        self.cancel_recording();
    }
}

pub trait FullSystemAudioBackend: Send + Sync {
    fn is_supported(&self) -> bool;
    fn start_capture(&self, config: &FullSystemAudioCaptureConfig) -> FullSystemAudioStartResult;
    fn drain_capture(&self) -> FullSystemAudioStopResult;
    fn stop_capture(&self) -> FullSystemAudioStopResult;
    fn cancel_capture(&self);
    fn cleanup_last_session(&self);
}

#[derive(Debug, Default)]
pub struct BridgeBackend;

impl FullSystemAudioBackend for BridgeBackend {
    fn is_supported(&self) -> bool {
        full_system_audio_bridge::is_supported()
    }

    fn start_capture(&self, config: &FullSystemAudioCaptureConfig) -> FullSystemAudioStartResult {
        full_system_audio_bridge::start_capture(config)
    }

    fn drain_capture(&self) -> FullSystemAudioStopResult {
        full_system_audio_bridge::drain_capture()
    }

    fn stop_capture(&self) -> FullSystemAudioStopResult {
        full_system_audio_bridge::stop_capture()
    }

    fn cancel_capture(&self) {
        full_system_audio_bridge::cancel_capture();
    }

    fn cleanup_last_session(&self) {
        full_system_audio_bridge::cleanup_last_session();
    }
}

#[derive(Clone)]
pub struct FullSystemAudioSessionManager<M = AudioRecordingManager, B = BridgeBackend>
where
    M: MicrophoneCapture,
    B: FullSystemAudioBackend,
{
    microphone: Arc<M>,
    bridge: Arc<B>,
    state: Arc<Mutex<FullSystemSessionState>>,
    next_session_id: Arc<AtomicU64>,
    tap: MeetingMicrophone,
    capture: Arc<Mutex<CaptureBuffers>>,
}

impl FullSystemAudioSessionManager<AudioRecordingManager, BridgeBackend> {
    pub fn new(microphone: Arc<AudioRecordingManager>) -> Self {
        Self::with_backend(microphone, Arc::new(BridgeBackend))
    }
}

impl<M, B> FullSystemAudioSessionManager<M, B>
where
    M: MicrophoneCapture,
    B: FullSystemAudioBackend,
{
    pub fn with_backend(microphone: Arc<M>, bridge: Arc<B>) -> Self {
        Self {
            microphone,
            bridge,
            state: Arc::new(Mutex::new(FullSystemSessionState::Idle)),
            next_session_id: Arc::new(AtomicU64::new(0)),
            tap: Default::default(),
            capture: Default::default(),
        }
    }

    pub fn state(&self) -> FullSystemSessionState {
        self.state.lock().unwrap().clone()
    }

    pub fn is_active(&self) -> bool {
        self.state.lock().unwrap().is_active()
    }

    pub fn is_idle(&self) -> bool {
        self.state.lock().unwrap().is_idle()
    }

    pub fn active_snapshot(&self) -> Option<FullSystemSessionSnapshot> {
        self.state.lock().unwrap().snapshot()
    }

    pub fn start_session(
        &self,
        binding_id: &str,
        config: FullSystemAudioCaptureConfig,
    ) -> FullSystemSessionStartResult {
        {
            let mut state = self.state.lock().unwrap();
            match &*state {
                FullSystemSessionState::Idle => {
                    self.tap.lock().unwrap().clear();
                    *self.capture.lock().unwrap() = CaptureBuffers::default();
                    let session_id = self.next_session_id.fetch_add(1, Ordering::Relaxed) + 1;
                    *state = FullSystemSessionState::Starting { session_id };
                }
                FullSystemSessionState::Active(snapshot) => {
                    return FullSystemSessionStartResult {
                        session: Some(snapshot.clone()),
                        started: true,
                        new_session_started: false,
                        bridge_result: None,
                        system_audio_error: None,
                        microphone_error: None,
                    };
                }
                FullSystemSessionState::Starting { .. }
                | FullSystemSessionState::Stopping { .. } => {
                    return FullSystemSessionStartResult {
                        session: state.snapshot(),
                        started: state.is_active(),
                        new_session_started: false,
                        bridge_result: None,
                        system_audio_error: Some(
                            "A full-system session is already in progress.".to_string(),
                        ),
                        microphone_error: Some(
                            "A full-system session is already in progress.".to_string(),
                        ),
                    };
                }
            }
        }

        let session_id = match self.state() {
            FullSystemSessionState::Starting { session_id } => session_id,
            _ => {
                return FullSystemSessionStartResult {
                    session: None,
                    started: false,
                    new_session_started: false,
                    bridge_result: None,
                    system_audio_error: Some(
                        "Failed to enter the full-system session starting state.".to_string(),
                    ),
                    microphone_error: Some(
                        "Failed to enter the full-system session starting state.".to_string(),
                    ),
                }
            }
        };

        let bridge_result = if self.bridge.is_supported() {
            Some(self.bridge.start_capture(&config))
        } else {
            None
        };

        let system_audio = match bridge_result.as_ref() {
            Some(result) if result.started == 1 => FullSystemSourceOutcome::active(),
            Some(result) => FullSystemSourceOutcome::inactive(Some(
                system_audio_start_error(result.permission_state).to_string(),
            )),
            None => FullSystemSourceOutcome::inactive(Some(
                "Full-system audio capture is unavailable on this platform.".to_string(),
            )),
        };

        let (microphone, microphone_error) = match self
            .microphone
            .start_microphone_capture(binding_id, self.tap.clone())
        {
            Ok(()) => (FullSystemSourceOutcome::active(), None),
            Err(err) => {
                let message = err.to_string();
                warn!("Microphone capture failed to start for full-system session: {message}");
                (
                    FullSystemSourceOutcome::inactive(Some(message.clone())),
                    Some(message),
                )
            }
        };

        let session = if system_audio.is_active() || microphone.is_active() {
            let snapshot = FullSystemSessionSnapshot {
                session_id,
                binding_id: binding_id.to_string(),
                system_audio: system_audio.clone(),
                microphone: microphone.clone(),
                degraded: !(system_audio.is_active() && microphone.is_active()),
            };

            let mut state = self.state.lock().unwrap();
            *state = FullSystemSessionState::Active(snapshot.clone());
            Some(snapshot)
        } else {
            debug!("Full-system session start failed before any source became active");
            self.cleanup_last_session();
            let mut state = self.state.lock().unwrap();
            *state = FullSystemSessionState::Idle;
            None
        };

        let started = session.is_some();
        if !started {
            return FullSystemSessionStartResult {
                session,
                started,
                new_session_started: true,
                bridge_result,
                system_audio_error: system_audio.error.clone(),
                microphone_error,
            };
        }

        FullSystemSessionStartResult {
            session,
            started,
            new_session_started: true,
            bridge_result,
            system_audio_error: system_audio.error.clone(),
            microphone_error,
        }
    }

    pub fn stop_session(&self) -> FullSystemSessionStopResult {
        let snapshot = {
            let mut state = self.state.lock().unwrap();
            match state.clone() {
                FullSystemSessionState::Active(snapshot) => {
                    *state = FullSystemSessionState::Stopping {
                        session_id: snapshot.session_id,
                    };
                    Some(snapshot)
                }
                FullSystemSessionState::Starting { session_id }
                | FullSystemSessionState::Stopping { session_id } => {
                    warn!(
                        "Full-system session {session_id} was busy during stop; treating as idle"
                    );
                    None
                }
                FullSystemSessionState::Idle => None,
            }
        };

        let Some(snapshot) = snapshot else {
            return FullSystemSessionStopResult {
                session: None,
                stopped: false,
                had_active_session: false,
                bridge_result: None,
                transcription_samples: None,
                transcription_source_samples: Vec::new(),
            };
        };

        let mut bridge_result = if snapshot.system_audio.is_active() {
            Some(self.bridge.stop_capture())
        } else {
            None
        };

        if snapshot.microphone.is_active() {
            self.microphone
                .stop_microphone_capture(&snapshot.binding_id);
        }
        let transcription_payload = self.capture.lock().unwrap().drain(
            std::mem::take(&mut *self.tap.lock().unwrap()),
            bridge_result
                .as_mut()
                .and_then(|result| result.pcm.take_samples()),
            true,
        );
        let transcription_samples = transcription_payload.mixed.clone();
        self.cleanup_last_session();

        let mut state = self.state.lock().unwrap();
        *state = FullSystemSessionState::Idle;

        FullSystemSessionStopResult {
            session: Some(snapshot),
            stopped: true,
            had_active_session: true,
            bridge_result,
            transcription_samples,
            transcription_source_samples: transcription_payload.sources,
        }
    }

    pub fn drain_session_delta_sources(
        &self,
        binding_id: &str,
    ) -> Option<FullSystemSessionTranscriptionSamples> {
        // Serialize the destructive drains with Stop, including the native
        // snapshot and the streaming resamplers' remaining samples.
        let state = self.state.lock().unwrap();
        let FullSystemSessionState::Active(snapshot) = &*state else {
            return None;
        };
        if snapshot.binding_id != binding_id {
            return None;
        }
        let system = if snapshot.system_audio.is_active() {
            self.bridge.drain_capture().pcm.take_samples()
        } else {
            None
        };
        let payload = self.capture.lock().unwrap().drain(
            std::mem::take(&mut *self.tap.lock().unwrap()),
            system,
            false,
        );
        (payload.mixed.is_some() || !payload.sources.is_empty()).then_some(payload)
    }

    pub fn cancel_session(&self) -> FullSystemSessionStopResult {
        let snapshot = {
            let mut state = self.state.lock().unwrap();
            match state.clone() {
                FullSystemSessionState::Active(snapshot) => {
                    *state = FullSystemSessionState::Stopping {
                        session_id: snapshot.session_id,
                    };
                    Some(snapshot)
                }
                FullSystemSessionState::Starting { session_id }
                | FullSystemSessionState::Stopping { session_id } => {
                    warn!(
                        "Full-system session {session_id} was busy during cancel; treating as idle"
                    );
                    None
                }
                FullSystemSessionState::Idle => None,
            }
        };

        let Some(snapshot) = snapshot else {
            return FullSystemSessionStopResult {
                session: None,
                stopped: false,
                had_active_session: false,
                bridge_result: None,
                transcription_samples: None,
                transcription_source_samples: Vec::new(),
            };
        };

        self.bridge.cancel_capture();
        self.microphone.cancel_microphone_capture();
        self.tap.lock().unwrap().clear();
        *self.capture.lock().unwrap() = CaptureBuffers::default();
        self.cleanup_last_session();

        let mut state = self.state.lock().unwrap();
        *state = FullSystemSessionState::Idle;

        FullSystemSessionStopResult {
            session: Some(snapshot),
            stopped: true,
            had_active_session: true,
            bridge_result: None,
            transcription_samples: None,
            transcription_source_samples: Vec::new(),
        }
    }

    pub fn cleanup_last_session(&self) {
        self.bridge.cleanup_last_session();
    }
}

const SAMPLE_NS: u64 = 1_000_000_000 / WHISPER_SAMPLE_RATE as u64;

#[derive(Default)]
struct CaptureBuffers {
    microphone: Option<TimedResampler>,
    system: Option<TimedResampler>,
}

impl CaptureBuffers {
    fn drain(
        &mut self,
        microphone: Vec<MonoPacket>,
        system: Option<FullSystemAudioCapturedPcm>,
        stop: bool,
    ) -> FullSystemSessionTranscriptionSamples {
        use FullSystemTranscriptionSource::{Microphone, SystemAudio};
        let mut sources = Vec::new();
        for packet in microphone {
            TimedResampler::push(&mut self.microphone, Microphone, packet, &mut sources);
        }
        if let Some(system) = system.filter(|pcm| pcm.channel_count > 0) {
            let samples = if system.channel_count == 1 {
                system.samples
            } else {
                downmix_to_mono(&system.samples, system.channel_count)
            };
            TimedResampler::push(
                &mut self.system,
                SystemAudio,
                MonoPacket {
                    capture_ns: system.capture_ns,
                    sample_rate: system.sample_rate,
                    samples,
                },
                &mut sources,
            );
        }
        if stop {
            for track in [&mut self.microphone, &mut self.system] {
                if let Some(track) = track.take() {
                    track.finish(&mut sources);
                }
            }
        }
        // A fallback for callers without the live timeline.
        let mixed = if stop && !sources.is_empty() {
            let refs: Vec<_> = sources.iter().map(|s| s.samples.as_slice()).collect();
            Some(mix_transcription_pcm_sources(&refs))
        } else {
            None
        };
        FullSystemSessionTranscriptionSamples { mixed, sources }
    }
}

// Keep one converter per continuous run. Re-anchor on a device-clock jump,
// including the time the meeting microphone is borrowed for quick dictation.
struct TimedResampler {
    source: FullSystemTranscriptionSource,
    start_ns: u64,
    rate: u32,
    input: u64,
    output: u64,
    delay: usize,
    converter: FrameResampler,
}

impl TimedResampler {
    fn push(
        track: &mut Option<Self>,
        source: FullSystemTranscriptionSource,
        packet: MonoPacket,
        out: &mut Vec<FullSystemTranscriptionSourceSamples>,
    ) {
        if packet.sample_rate == 0 || packet.samples.is_empty() {
            return;
        }
        if track.as_ref().is_some_and(|t| {
            let expected = t.start_ns + t.input * 1_000_000_000 / t.rate as u64;
            t.rate != packet.sample_rate || expected.abs_diff(packet.capture_ns) > 5_000_000
        }) {
            track.take().unwrap().finish(out);
        }
        let t = track.get_or_insert_with(|| {
            let converter = FrameResampler::new(
                packet.sample_rate as usize,
                WHISPER_SAMPLE_RATE as usize,
                std::time::Duration::from_millis(10),
            );
            Self {
                source,
                start_ns: packet.capture_ns,
                rate: packet.sample_rate,
                input: 0,
                output: 0,
                delay: converter.output_delay(),
                converter,
            }
        });
        t.input += packet.samples.len() as u64;
        if t.rate == WHISPER_SAMPLE_RATE {
            t.emit(packet.samples, out);
        } else {
            let mut samples = Vec::new();
            t.converter
                .push(&packet.samples, |frame| samples.extend_from_slice(frame));
            t.emit(samples, out);
        }
    }

    fn finish(mut self, out: &mut Vec<FullSystemTranscriptionSourceSamples>) {
        if self.rate == WHISPER_SAMPLE_RATE {
            return;
        }
        let mut samples = Vec::new();
        // Flush the FFT delay too, then trim all converter padding in emit.
        self.converter
            .push(&[0.0; 2048], |frame| samples.extend_from_slice(frame));
        self.converter
            .finish(|frame| samples.extend_from_slice(frame));
        self.emit(samples, out);
    }

    fn emit(&mut self, mut samples: Vec<f32>, out: &mut Vec<FullSystemTranscriptionSourceSamples>) {
        let skip = self.delay.min(samples.len());
        self.delay -= skip;
        samples.drain(..skip);
        let expected = self.input * WHISPER_SAMPLE_RATE as u64 / self.rate as u64;
        samples.truncate(expected.saturating_sub(self.output) as usize);
        if samples.is_empty() {
            return;
        }
        let capture_ns = self.start_ns + self.output * SAMPLE_NS;
        self.output += samples.len() as u64;
        let samples = sanitize_transcription_audio(samples);
        if let Some(last) = out.last_mut().filter(|last| {
            last.source == self.source
                && last.capture_ns + last.samples.len() as u64 * SAMPLE_NS == capture_ns
        }) {
            last.samples.extend(samples);
        } else {
            out.push(FullSystemTranscriptionSourceSamples {
                capture_ns,
                source: self.source,
                samples,
            });
        }
    }
}

fn system_audio_start_error(permission_state: i32) -> &'static str {
    match FullSystemAudioPermissionState::from(permission_state) {
        FullSystemAudioPermissionState::Granted => "Full-system audio capture did not start.",
        FullSystemAudioPermissionState::Denied => {
            "Screen Recording access is required before full-system audio recording can start."
        }
        FullSystemAudioPermissionState::NotDetermined => {
            "Screen Recording access is required before full-system audio recording can start."
        }
        FullSystemAudioPermissionState::Error => "Uttr could not check Screen Recording access.",
        FullSystemAudioPermissionState::Unsupported => {
            "Full-system audio recording is unavailable in this build of Uttr."
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[derive(Default)]
    struct FakeMicrophone {
        start_result: Mutex<Option<Result<(), anyhow::Error>>>,
        tap: Mutex<Option<MeetingMicrophone>>,
        stop_result: Mutex<Option<Vec<f32>>>,
        start_calls: AtomicUsize,
        stop_calls: AtomicUsize,
        cancel_calls: AtomicUsize,
    }

    impl FakeMicrophone {
        fn with_start_result(result: Result<(), anyhow::Error>) -> Self {
            Self {
                start_result: Mutex::new(Some(result)),
                ..Self::default()
            }
        }

        fn start_calls(&self) -> usize {
            self.start_calls.load(Ordering::SeqCst)
        }

        fn stop_calls(&self) -> usize {
            self.stop_calls.load(Ordering::SeqCst)
        }

        fn cancel_calls(&self) -> usize {
            self.cancel_calls.load(Ordering::SeqCst)
        }
    }

    impl MicrophoneCapture for FakeMicrophone {
        fn start_microphone_capture(
            &self,
            _binding_id: &str,
            tap: MeetingMicrophone,
        ) -> Result<(), anyhow::Error> {
            *self.tap.lock().unwrap() = Some(tap);
            self.start_calls.fetch_add(1, Ordering::SeqCst);
            self.start_result
                .lock()
                .unwrap()
                .take()
                .unwrap_or_else(|| Ok(()))
        }

        fn stop_microphone_capture(&self, _binding_id: &str) {
            self.stop_calls.fetch_add(1, Ordering::SeqCst);
            if let Some(samples) = self.stop_result.lock().unwrap().take() {
                self.tap
                    .lock()
                    .unwrap()
                    .as_ref()
                    .unwrap()
                    .lock()
                    .unwrap()
                    .push(packet(0, samples));
            }
        }

        fn cancel_microphone_capture(&self) {
            self.cancel_calls.fetch_add(1, Ordering::SeqCst);
        }
    }

    #[derive(Default)]
    struct FakeBridge {
        supported: bool,
        start_result: Mutex<Option<FullSystemAudioStartResult>>,
        drain_result: Mutex<Option<FullSystemAudioStopResult>>,
        stop_result: Mutex<Option<FullSystemAudioStopResult>>,
        start_calls: AtomicUsize,
        drain_calls: AtomicUsize,
        stop_calls: AtomicUsize,
        cancel_calls: AtomicUsize,
        cleanup_calls: AtomicUsize,
    }

    impl FakeBridge {
        fn supported(start_result: FullSystemAudioStartResult) -> Self {
            Self {
                supported: true,
                start_result: Mutex::new(Some(start_result)),
                stop_result: Mutex::new(Some(FullSystemAudioStopResult::default())),
                ..Self::default()
            }
        }

        fn with_stop_result(
            start_result: FullSystemAudioStartResult,
            stop_result: FullSystemAudioStopResult,
        ) -> Self {
            Self {
                supported: true,
                start_result: Mutex::new(Some(start_result)),
                stop_result: Mutex::new(Some(stop_result)),
                ..Self::default()
            }
        }

        fn start_calls(&self) -> usize {
            self.start_calls.load(Ordering::SeqCst)
        }

        fn stop_calls(&self) -> usize {
            self.stop_calls.load(Ordering::SeqCst)
        }

        fn cancel_calls(&self) -> usize {
            self.cancel_calls.load(Ordering::SeqCst)
        }

        fn cleanup_calls(&self) -> usize {
            self.cleanup_calls.load(Ordering::SeqCst)
        }
    }

    impl FullSystemAudioBackend for FakeBridge {
        fn is_supported(&self) -> bool {
            self.supported
        }

        fn start_capture(
            &self,
            _config: &FullSystemAudioCaptureConfig,
        ) -> FullSystemAudioStartResult {
            self.start_calls.fetch_add(1, Ordering::SeqCst);
            self.start_result.lock().unwrap().take().unwrap_or_default()
        }

        fn stop_capture(&self) -> FullSystemAudioStopResult {
            self.stop_calls.fetch_add(1, Ordering::SeqCst);
            self.stop_result.lock().unwrap().take().unwrap_or_default()
        }

        fn drain_capture(&self) -> FullSystemAudioStopResult {
            self.drain_calls.fetch_add(1, Ordering::SeqCst);
            self.drain_result.lock().unwrap().take().unwrap_or_default()
        }

        fn cancel_capture(&self) {
            self.cancel_calls.fetch_add(1, Ordering::SeqCst);
        }

        fn cleanup_last_session(&self) {
            self.cleanup_calls.fetch_add(1, Ordering::SeqCst);
        }
    }

    fn supported_start_result() -> FullSystemAudioStartResult {
        FullSystemAudioStartResult {
            started: 1,
            permission_state: FullSystemAudioPermissionState::Granted.into(),
        }
    }

    fn failed_start_result() -> FullSystemAudioStartResult {
        FullSystemAudioStartResult {
            started: 0,
            permission_state: FullSystemAudioPermissionState::Denied.into(),
        }
    }

    fn stop_result_with_pcm(
        samples: &[f32],
        sample_rate: i32,
        channel_count: i32,
    ) -> FullSystemAudioStopResult {
        let sample_count = samples.len() as usize;
        let frame_count = if channel_count > 0 {
            (sample_count / channel_count as usize) as i64
        } else {
            0
        };

        FullSystemAudioStopResult {
            stopped: 1,
            sample_rate,
            channel_count,
            frame_count,
            pcm: full_system_audio_bridge::owned_pcm_buffer_from_samples(
                samples,
                sample_rate,
                channel_count,
            ),
        }
    }

    fn packet(capture_ns: u64, samples: Vec<f32>) -> MonoPacket {
        MonoPacket {
            capture_ns,
            samples,
            sample_rate: WHISPER_SAMPLE_RATE,
        }
    }

    #[test]
    fn meeting_resampling_keeps_packet_timing_gain_and_real_gaps() {
        let mut buffers = CaptureBuffers::default();
        let mut output = Vec::new();
        for i in 0..100 {
            let packet = MonoPacket {
                capture_ns: 1_000_000_000 + 10_000_000 * i,
                sample_rate: 48_000,
                samples: vec![0.25; 480],
            };
            let delta = buffers.drain(vec![packet], None, false);
            for source in delta.sources {
                assert_eq!(
                    source.capture_ns,
                    1_000_000_000 + output.len() as u64 * SAMPLE_NS
                );
                output.extend(source.samples);
            }
        }
        let delta = buffers.drain(vec![packet(5_000_000_000, vec![0.5; 160])], None, true);
        for source in delta.sources {
            if source.capture_ns == 5_000_000_000 {
                assert_eq!(source.samples, vec![0.5; 160]);
            } else {
                output.extend(source.samples);
            }
        }
        assert_eq!(output.len(), 16_000);
        assert!(output[160..15_840].iter().all(|s| (s - 0.25).abs() < 0.001));
    }

    #[test]
    fn stop_session_returns_only_audio_after_the_last_drain() {
        let microphone = Arc::new(FakeMicrophone {
            stop_result: Mutex::new(Some(vec![0.75])),
            ..FakeMicrophone::default()
        });
        let bridge = Arc::new(FakeBridge {
            supported: true,
            start_result: Mutex::new(Some(supported_start_result())),
            drain_result: Mutex::new(Some(stop_result_with_pcm(&[0.4, 0.4], 16000, 1))),
            stop_result: Mutex::new(Some(stop_result_with_pcm(&[0.9], 16000, 1))),
            ..FakeBridge::default()
        });
        let manager =
            FullSystemAudioSessionManager::with_backend(microphone.clone(), bridge.clone());

        assert!(
            manager
                .start_session(
                    "transcribe_full_system_audio",
                    FullSystemAudioCaptureConfig::default(),
                )
                .started
        );
        manager.tap.lock().unwrap().push(packet(0, vec![0.2, -0.2]));
        let drained = manager
            .drain_session_delta_sources("transcribe_full_system_audio")
            .unwrap();
        assert_eq!(drained.sources[0].samples, vec![0.2, -0.2]);

        let stop_result = manager.stop_session();

        assert_eq!(
            stop_result.transcription_source_samples,
            vec![
                FullSystemTranscriptionSourceSamples {
                    capture_ns: 2 * SAMPLE_NS,
                    source: FullSystemTranscriptionSource::Microphone,
                    samples: vec![0.75],
                },
                FullSystemTranscriptionSourceSamples {
                    capture_ns: 2 * SAMPLE_NS,
                    source: FullSystemTranscriptionSource::SystemAudio,
                    samples: vec![0.9],
                },
            ]
        );
    }

    #[test]
    fn repeated_start_preserves_microphone_drain_watermark() {
        let microphone = Arc::new(FakeMicrophone {
            stop_result: Mutex::new(Some(vec![0.75])),
            ..FakeMicrophone::default()
        });
        let bridge = Arc::new(FakeBridge {
            supported: true,
            start_result: Mutex::new(Some(supported_start_result())),
            drain_result: Mutex::new(Some(stop_result_with_pcm(&[0.4, 0.4], 16000, 1))),
            stop_result: Mutex::new(Some(stop_result_with_pcm(&[0.9], 16000, 1))),
            ..FakeBridge::default()
        });
        let manager =
            FullSystemAudioSessionManager::with_backend(microphone.clone(), bridge.clone());

        assert!(
            manager
                .start_session(
                    "transcribe_full_system_audio",
                    FullSystemAudioCaptureConfig::default(),
                )
                .started
        );
        manager.tap.lock().unwrap().push(packet(0, vec![0.2, -0.2]));
        let drained = manager
            .drain_session_delta_sources("transcribe_full_system_audio")
            .unwrap();
        assert_eq!(drained.sources[0].samples, vec![0.2, -0.2]);
        assert!(
            !manager
                .start_session(
                    "transcribe_full_system_audio",
                    FullSystemAudioCaptureConfig::default(),
                )
                .new_session_started
        );

        let stop_result = manager.stop_session();

        assert_eq!(
            stop_result.transcription_source_samples,
            vec![
                FullSystemTranscriptionSourceSamples {
                    capture_ns: 2 * SAMPLE_NS,
                    source: FullSystemTranscriptionSource::Microphone,
                    samples: vec![0.75],
                },
                FullSystemTranscriptionSourceSamples {
                    capture_ns: 2 * SAMPLE_NS,
                    source: FullSystemTranscriptionSource::SystemAudio,
                    samples: vec![0.9],
                },
            ]
        );
    }

    #[test]
    fn keeps_session_alive_when_microphone_start_fails() {
        let microphone = Arc::new(FakeMicrophone::with_start_result(Err(anyhow!(
            "mic failed"
        ))));
        let bridge = Arc::new(FakeBridge::with_stop_result(
            supported_start_result(),
            stop_result_with_pcm(&[0.25, -0.25], 16000, 1),
        ));
        let manager =
            FullSystemAudioSessionManager::with_backend(microphone.clone(), bridge.clone());

        let result = manager.start_session(
            "transcribe_full_system_audio",
            FullSystemAudioCaptureConfig::default(),
        );

        assert!(result.started);
        assert!(result.session.is_some());
        assert!(result.session.as_ref().expect("missing session").degraded);
        assert!(result.microphone_error.is_some());
        assert_eq!(microphone.start_calls(), 1);
        assert_eq!(bridge.start_calls(), 1);

        let stop_result = manager.stop_session();

        assert!(stop_result.stopped);
        assert_eq!(microphone.stop_calls(), 0);
        assert_eq!(bridge.stop_calls(), 1);
        assert_eq!(stop_result.transcription_samples, Some(vec![0.25, -0.25]));
    }

    #[test]
    fn cancel_session_resets_degraded_system_only_session() {
        let microphone = Arc::new(FakeMicrophone::with_start_result(Err(anyhow!(
            "mic failed"
        ))));
        let bridge = Arc::new(FakeBridge::supported(supported_start_result()));
        let manager =
            FullSystemAudioSessionManager::with_backend(microphone.clone(), bridge.clone());

        let result = manager.start_session(
            "transcribe_full_system_audio",
            FullSystemAudioCaptureConfig::default(),
        );

        assert!(result.started);
        assert!(result.session.as_ref().expect("missing session").degraded);
        assert!(manager.is_active());

        let cancel_result = manager.cancel_session();

        assert!(cancel_result.stopped);
        assert!(cancel_result.had_active_session);
        assert!(manager.is_idle());
        assert_eq!(microphone.cancel_calls(), 1);
        assert_eq!(bridge.cancel_calls(), 1);
        assert_eq!(bridge.stop_calls(), 0);
        assert_eq!(bridge.cleanup_calls(), 1);
    }

    #[test]
    fn keeps_session_alive_when_system_start_fails() {
        let microphone = Arc::new(FakeMicrophone {
            stop_result: Mutex::new(Some(vec![0.25, -0.25])),
            ..FakeMicrophone::default()
        });
        let bridge = Arc::new(FakeBridge::supported(failed_start_result()));
        let manager =
            FullSystemAudioSessionManager::with_backend(microphone.clone(), bridge.clone());

        let result = manager.start_session(
            "transcribe_full_system_audio",
            FullSystemAudioCaptureConfig::default(),
        );

        assert!(result.started);
        assert!(result.session.is_some());
        assert!(result.system_audio_error.is_some());
        assert!(result.session.as_ref().expect("missing session").degraded);
        assert_eq!(microphone.start_calls(), 1);
        assert_eq!(bridge.start_calls(), 1);

        let stop_result = manager.stop_session();

        assert!(stop_result.stopped);
        assert_eq!(microphone.stop_calls(), 1);
        assert_eq!(bridge.stop_calls(), 0);
        assert_eq!(bridge.cleanup_calls(), 1);
        assert_eq!(stop_result.transcription_samples, Some(vec![0.25, -0.25]));
    }

    #[test]
    fn start_fails_cleanly_when_no_source_becomes_active() {
        let microphone = Arc::new(FakeMicrophone::with_start_result(Err(anyhow!(
            "mic failed"
        ))));
        let bridge = Arc::new(FakeBridge::supported(failed_start_result()));
        let manager =
            FullSystemAudioSessionManager::with_backend(microphone.clone(), bridge.clone());

        let result = manager.start_session(
            "transcribe_full_system_audio",
            FullSystemAudioCaptureConfig::default(),
        );

        assert!(!result.started);
        assert!(result.session.is_none());
        assert!(manager.is_idle());
        assert_eq!(microphone.start_calls(), 1);
        assert_eq!(bridge.start_calls(), 1);
        assert_eq!(bridge.cleanup_calls(), 1);
    }
}
