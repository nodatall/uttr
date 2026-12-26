use std::{
    collections::VecDeque,
    io::Error,
    ops::Range,
    panic::{catch_unwind, AssertUnwindSafe},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc, Mutex,
    },
    time::{Duration, Instant},
};

use anyhow::{anyhow, Result as AnyResult};
use cpal::{
    traits::{DeviceTrait, HostTrait, StreamTrait},
    Device, Sample, SizedSample,
};
use rubato::Resampler;
use tokio::sync::oneshot;

use crate::audio_toolkit::{
    audio::{AudioVisualiser, DictationAnalysis, FrameResampler},
    constants,
    vad::{self, VadFrame},
    VoiceActivityDetector,
};

pub struct MonoPacket {
    pub capture_ns: u64,
    pub sample_rate: u32,
    pub samples: Vec<f32>,
}

pub type MeetingMicrophone = Arc<Mutex<Vec<MonoPacket>>>;

enum Cmd {
    Start(Option<MeetingMicrophone>),
    StartObserved(DictationAnalysis),
    ObservationBoundary(
        bool,
        Option<DictationAnalysis>,
        mpsc::SyncSender<DrainResult>,
    ),
    Drain(mpsc::Sender<DrainResult>),
    ReadDictation {
        operation_id: u64,
        binding_id: String,
        offset: usize,
        limit: usize,
        reply: mpsc::Sender<Result<Vec<f32>, ()>>,
    },
    ReadLocalChunk {
        binding_id: String,
        operation_id: u64,
        request: LocalChunkRequest,
    },
    Stop(mpsc::Sender<(Vec<f32>, usize)>),
    Shutdown,
}

enum WorkerReady {
    Ready,
    Failed(String),
}

#[derive(Debug, Clone, PartialEq)]
pub struct DrainResult {
    pub samples: Vec<f32>,
    pub total_speech_samples: usize,
    pub saw_pause: bool,
}

const TRANSCRIPTION_SAMPLE_RATE: u32 = crate::audio_toolkit::constants::WHISPER_SAMPLE_RATE;
const QUIET_SPEECH_RMS_THRESHOLD: f32 = 0.0012;
const QUIET_SPEECH_PEAK_THRESHOLD: f32 = 0.0075;

pub fn normalize_transcription_pcm(
    samples: &[f32],
    sample_rate: u32,
    channel_count: usize,
) -> AnyResult<Vec<f32>> {
    if samples.is_empty() {
        return Ok(Vec::new());
    }

    if sample_rate == 0 {
        return Err(anyhow!("Audio sample rate must be greater than zero."));
    }

    if channel_count == 0 {
        return Err(anyhow!("Audio channel count must be greater than zero."));
    }

    let mono = downmix_to_mono(samples, channel_count);
    if mono.is_empty() || sample_rate == TRANSCRIPTION_SAMPLE_RATE {
        return Ok(mono);
    }

    resample_samples(&mono, sample_rate, TRANSCRIPTION_SAMPLE_RATE)
}

pub fn mix_transcription_pcm_sources(sources: &[&[f32]]) -> Vec<f32> {
    let max_len = sources.iter().map(|source| source.len()).max().unwrap_or(0);
    let mut mixed = Vec::with_capacity(max_len);

    for index in 0..max_len {
        let mut sum = 0.0f32;
        let mut active_sources = 0usize;

        for source in sources {
            if let Some(sample) = source.get(index) {
                sum += *sample;
                active_sources += 1;
            }
        }

        if active_sources == 0 {
            continue;
        }

        mixed.push((sum / active_sources as f32).clamp(-1.0, 1.0));
    }

    mixed
}

pub(crate) fn downmix_to_mono(samples: &[f32], channel_count: usize) -> Vec<f32> {
    if channel_count <= 1 {
        return samples.to_vec();
    }

    let mut mono = Vec::with_capacity(samples.len().div_ceil(channel_count));
    for frame in samples.chunks(channel_count) {
        let sum: f32 = frame.iter().copied().sum();
        mono.push(sum / frame.len() as f32);
    }

    mono
}

fn resample_samples(
    samples: &[f32],
    input_sample_rate: u32,
    output_sample_rate: u32,
) -> AnyResult<Vec<f32>> {
    if samples.is_empty() {
        return Ok(Vec::new());
    }

    let mut resampler = rubato::FftFixedIn::<f32>::new(
        input_sample_rate as usize,
        output_sample_rate as usize,
        1024,
        1,
        1,
    )?;
    let mut resampled = Vec::new();
    let mut offset = 0usize;

    while offset < samples.len() {
        let end = (offset + 1024).min(samples.len());
        let mut chunk = samples[offset..end].to_vec();
        if chunk.len() < 1024 {
            chunk.resize(1024, 0.0);
        }

        let processed = resampler
            .process(&[&chunk], None)
            .map_err(|err| anyhow!("Failed to resample audio: {}", err))?;
        resampled.extend_from_slice(&processed[0]);
        offset = end;
    }

    let expected_length = ((samples.len() as f64) * output_sample_rate as f64
        / input_sample_rate as f64)
        .round() as usize;
    resampled.truncate(expected_length);
    Ok(resampled)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Waveform {
    Dictation,
    Meeting,
}

struct LevelCallback {
    active: fn(Waveform) -> bool,
    emit: Box<dyn Fn(Waveform, Vec<f32>) + Send + Sync>,
}

impl LevelCallback {
    fn new(
        active: fn(Waveform) -> bool,
        emit: impl Fn(Waveform, Vec<f32>) + Send + Sync + 'static,
    ) -> Arc<Self> {
        Arc::new(Self {
            active,
            emit: Box::new(emit),
        })
    }
}

pub struct AudioRecorder {
    device: Option<Device>,
    input_device_name: Option<String>,
    cmd_tx: Option<mpsc::Sender<Cmd>>,
    worker_handle: Option<std::thread::JoinHandle<()>>,
    stream_failed: Arc<AtomicBool>,
    vad: Option<Arc<Mutex<Box<dyn vad::VoiceActivityDetector>>>>,
    level_cb: Option<Arc<LevelCallback>>,
}

impl AudioRecorder {
    pub fn new() -> Result<Self, Box<dyn std::error::Error>> {
        Ok(AudioRecorder {
            device: None,
            input_device_name: None,
            cmd_tx: None,
            worker_handle: None,
            stream_failed: Arc::new(AtomicBool::new(false)),
            vad: None,
            level_cb: None,
        })
    }

    pub fn with_vad(mut self, vad: Box<dyn VoiceActivityDetector>) -> Self {
        self.vad = Some(Arc::new(Mutex::new(vad)));
        self
    }

    pub(crate) fn with_level_callback<F>(mut self, active: fn(Waveform) -> bool, cb: F) -> Self
    where
        F: Fn(Waveform, Vec<f32>) + Send + Sync + 'static,
    {
        self.level_cb = Some(LevelCallback::new(active, cb));
        self
    }

    pub fn open(&mut self, device: Option<Device>) -> Result<(), Box<dyn std::error::Error>> {
        if crate::audio_toolkit::utils::is_running_under_rosetta() {
            return Err(crate::audio_toolkit::utils::ROSETTA_COREAUDIO_UNAVAILABLE_MESSAGE.into());
        }

        if self.worker_handle.is_some() {
            return Ok(()); // already open
        }

        let (sample_tx, sample_rx) = mpsc::channel::<MonoPacket>();
        let (cmd_tx, cmd_rx) = mpsc::channel::<Cmd>();
        let (ready_tx, ready_rx) = mpsc::channel::<WorkerReady>();
        let first_frame_seen = Arc::new(AtomicBool::new(false));
        self.stream_failed.store(false, Ordering::Release);

        let host = crate::audio_toolkit::get_cpal_host();
        let device = match device {
            Some(dev) => dev,
            None => host
                .default_input_device()
                .ok_or_else(|| Error::new(std::io::ErrorKind::NotFound, "No input device found"))?,
        };

        let input_device_name = device.name().ok();
        let thread_device = device.clone();
        let vad = self.vad.clone();
        // Move the optional level callback into the worker thread
        let level_cb = self.level_cb.clone();
        let worker_first_frame_seen = Arc::clone(&first_frame_seen);
        let worker_stream_failed = Arc::clone(&self.stream_failed);

        let worker = std::thread::spawn(move || {
            let mut ready_tx = Some(ready_tx);
            let result = catch_unwind(AssertUnwindSafe(|| {
                let startup_result = (|| -> Result<(cpal::Stream, u32), String> {
                    let config = AudioRecorder::get_preferred_config(&thread_device)
                        .map_err(|err| format!("failed to fetch preferred config: {err}"))?;

                    let sample_rate = config.sample_rate().0;
                    let channels = config.channels() as usize;

                    log::info!(
                        "Using device: {:?}\nSample rate: {}\nChannels: {}\nFormat: {:?}",
                        thread_device.name(),
                        sample_rate,
                        channels,
                        config.sample_format()
                    );

                    let stream = match config.sample_format() {
                        cpal::SampleFormat::U8 => AudioRecorder::build_stream::<u8>(
                            &thread_device,
                            &config,
                            sample_tx,
                            channels,
                            Arc::clone(&worker_first_frame_seen),
                            Arc::clone(&worker_stream_failed),
                        ),
                        cpal::SampleFormat::I8 => AudioRecorder::build_stream::<i8>(
                            &thread_device,
                            &config,
                            sample_tx,
                            channels,
                            Arc::clone(&worker_first_frame_seen),
                            Arc::clone(&worker_stream_failed),
                        ),
                        cpal::SampleFormat::I16 => AudioRecorder::build_stream::<i16>(
                            &thread_device,
                            &config,
                            sample_tx,
                            channels,
                            Arc::clone(&worker_first_frame_seen),
                            Arc::clone(&worker_stream_failed),
                        ),
                        cpal::SampleFormat::I32 => AudioRecorder::build_stream::<i32>(
                            &thread_device,
                            &config,
                            sample_tx,
                            channels,
                            Arc::clone(&worker_first_frame_seen),
                            Arc::clone(&worker_stream_failed),
                        ),
                        cpal::SampleFormat::F32 => AudioRecorder::build_stream::<f32>(
                            &thread_device,
                            &config,
                            sample_tx,
                            channels,
                            Arc::clone(&worker_first_frame_seen),
                            Arc::clone(&worker_stream_failed),
                        ),
                        _ => return Err("unsupported sample format".to_string()),
                    }
                    .map_err(|err| format!("failed to build input stream: {err}"))?;

                    stream
                        .play()
                        .map_err(|err| format!("failed to start stream: {err}"))?;

                    Ok((stream, sample_rate))
                })();

                match startup_result {
                    Ok((stream, sample_rate)) => {
                        if let Some(tx) = ready_tx.take() {
                            let _ = tx.send(WorkerReady::Ready);
                        }
                        // keep the stream alive while we process samples
                        run_consumer(sample_rate, vad, sample_rx, cmd_rx, level_cb);
                        // stream is dropped here, after run_consumer returns
                        drop(stream);
                    }
                    Err(err) => {
                        if let Some(tx) = ready_tx.take() {
                            let _ = tx.send(WorkerReady::Failed(err));
                        }
                    }
                }
            }));

            if let Err(panic_payload) = result {
                let panic_msg = if let Some(msg) = panic_payload.downcast_ref::<&str>() {
                    msg.to_string()
                } else if let Some(msg) = panic_payload.downcast_ref::<String>() {
                    msg.clone()
                } else {
                    "unknown panic".to_string()
                };
                log::error!("Recorder worker panicked: {panic_msg}");
                if let Some(tx) = ready_tx.take() {
                    let _ = tx.send(WorkerReady::Failed(format!(
                        "Recorder worker panicked: {panic_msg}"
                    )));
                }
            }
        });

        match ready_rx.recv_timeout(Duration::from_secs(5)) {
            Ok(WorkerReady::Ready) => {}
            Ok(WorkerReady::Failed(err)) => {
                let _ = worker.join();
                return Err(Box::new(Error::new(std::io::ErrorKind::Other, err)));
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                // Startup may finish after this timeout. Ensure that worker
                // exits instead of leaving an unowned microphone stream alive.
                let _ = cmd_tx.send(Cmd::Shutdown);
                return Err(Box::new(Error::new(
                    std::io::ErrorKind::TimedOut,
                    "Timed out waiting for recorder worker to become ready",
                )));
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                let _ = worker.join();
                return Err(Box::new(Error::new(
                    std::io::ErrorKind::BrokenPipe,
                    "Recorder worker exited before reporting readiness",
                )));
            }
        }

        let first_frame_deadline = Instant::now() + Duration::from_millis(1500);
        while !first_frame_seen.load(Ordering::Relaxed) {
            if self.stream_failed.load(Ordering::Acquire) {
                let _ = cmd_tx.send(Cmd::Shutdown);
                let _ = worker.join();
                return Err(Box::new(Error::new(
                    std::io::ErrorKind::BrokenPipe,
                    "Microphone input stream reported a device error during startup",
                )));
            }

            if Instant::now() >= first_frame_deadline {
                let _ = cmd_tx.send(Cmd::Shutdown);
                let _ = worker.join();
                return Err(Box::new(Error::new(
                    std::io::ErrorKind::TimedOut,
                    "Timed out waiting for live microphone audio",
                )));
            }

            std::thread::sleep(Duration::from_millis(10));
        }

        self.device = Some(device);
        self.input_device_name = input_device_name;
        self.cmd_tx = Some(cmd_tx);
        self.worker_handle = Some(worker);

        Ok(())
    }

    /// The device actually opened, which can differ from the saved selection
    /// when that microphone was temporarily unavailable.
    pub fn input_device_name(&self) -> Option<&str> {
        self.input_device_name.as_deref()
    }

    pub fn has_stream_failed(&self) -> bool {
        self.stream_failed.load(Ordering::Acquire)
            || self
                .worker_handle
                .as_ref()
                .is_some_and(|worker| worker.is_finished())
    }

    pub fn start(&self) -> Result<(), Box<dyn std::error::Error>> {
        self.start_with_analysis(None, None)
    }

    pub fn start_with_analysis(
        &self,
        analysis: Option<DictationAnalysis>,
        meeting: Option<MeetingMicrophone>,
    ) -> Result<(), Box<dyn std::error::Error>> {
        if self.has_stream_failed() {
            return Err(Box::new(Error::new(
                std::io::ErrorKind::BrokenPipe,
                "Microphone input stream reported a device error",
            )));
        }

        let tx = self
            .cmd_tx
            .as_ref()
            .ok_or_else(|| Error::new(std::io::ErrorKind::BrokenPipe, "Recorder is not open"))?;
        tx.send(analysis.map_or(Cmd::Start(meeting), Cmd::StartObserved))?;
        Ok(())
    }

    /// Drain and change observation ownership at one recorder sample boundary.
    pub fn observation_boundary(
        &self,
        borrowed: bool,
        analysis: Option<DictationAnalysis>,
    ) -> Result<DrainResult, mpsc::RecvTimeoutError> {
        // A zero-capacity send succeeds only when recv_timeout accepts the
        // borrow, even if the receiver is still alive after timing out.
        let (reply_tx, reply_rx) = mpsc::sync_channel(0);
        let tx = self
            .cmd_tx
            .as_ref()
            .ok_or(mpsc::RecvTimeoutError::Disconnected)?;
        tx.send(Cmd::ObservationBoundary(borrowed, analysis, reply_tx))
            .map_err(|_| mpsc::RecvTimeoutError::Disconnected)?;
        reply_rx.recv_timeout(Duration::from_millis(75))
    }

    pub fn stop(&self) -> Result<Vec<f32>, Box<dyn std::error::Error>> {
        self.stop_with_sample_boundary().map(|(samples, _)| samples)
    }

    /// The returned boundary excludes only VAD-frame completion zeros. All
    /// available filtered Rubato output remains part of the recording.
    pub(crate) fn stop_with_sample_boundary(
        &self,
    ) -> Result<(Vec<f32>, usize), Box<dyn std::error::Error>> {
        let (resp_tx, resp_rx) = mpsc::channel();
        let tx = self
            .cmd_tx
            .as_ref()
            .ok_or_else(|| Error::new(std::io::ErrorKind::BrokenPipe, "Recorder is not open"))?;
        tx.send(Cmd::Stop(resp_tx))?;
        resp_rx
            .recv_timeout(Duration::from_millis(750))
            .map_err(|e| {
                let io_err = match e {
                    mpsc::RecvTimeoutError::Timeout => Error::new(
                        std::io::ErrorKind::TimedOut,
                        "Timed out waiting for stop response",
                    ),
                    mpsc::RecvTimeoutError::Disconnected => Error::new(
                        std::io::ErrorKind::BrokenPipe,
                        "Recorder worker disconnected before stop response",
                    ),
                };
                Box::new(io_err) as Box<dyn std::error::Error>
            })
    }

    // An absolute read never advances the shared recorder cursor, even if its reply times out.
    pub(crate) fn request_dictation_samples(
        &self,
        binding_id: &str,
        operation_id: u64,
        offset: usize,
        limit: usize,
    ) -> Option<mpsc::Receiver<Result<Vec<f32>, ()>>> {
        let (reply, rx) = mpsc::channel();
        self.cmd_tx
            .as_ref()?
            .send(Cmd::ReadDictation {
                binding_id: binding_id.to_owned(),
                operation_id,
                offset,
                limit,
                reply,
            })
            .ok()?;
        Some(rx)
    }

    /// One operation-bound read. The consumer replies as soon as all samples
    /// are retained, including when the requested range is already buffered.
    pub(crate) fn request_local_chunk(
        &self,
        binding_id: &str,
        operation_id: u64,
        range: Range<usize>,
    ) -> Option<oneshot::Receiver<Vec<f32>>> {
        let (reply, receiver) = oneshot::channel();
        self.cmd_tx
            .as_ref()?
            .send(Cmd::ReadLocalChunk {
                binding_id: binding_id.to_owned(),
                operation_id,
                request: LocalChunkRequest { range, reply },
            })
            .ok()?;
        Some(receiver)
    }

    pub fn drain(&self) -> Result<DrainResult, Box<dyn std::error::Error>> {
        let (resp_tx, resp_rx) = mpsc::channel();
        let tx = self.cmd_tx.as_ref().ok_or_else(|| {
            Error::new(
                std::io::ErrorKind::BrokenPipe,
                "Recorder command channel unavailable",
            )
        })?;
        tx.send(Cmd::Drain(resp_tx))?;
        resp_rx
            .recv_timeout(Duration::from_millis(75))
            .map_err(|e| {
                let io_err = match e {
                    mpsc::RecvTimeoutError::Timeout => Error::new(
                        std::io::ErrorKind::TimedOut,
                        "Timed out waiting for drain response",
                    ),
                    mpsc::RecvTimeoutError::Disconnected => Error::new(
                        std::io::ErrorKind::BrokenPipe,
                        "Recorder worker disconnected before drain response",
                    ),
                };
                Box::new(io_err) as Box<dyn std::error::Error>
            })
    }

    pub fn close(&mut self) -> Result<(), Box<dyn std::error::Error>> {
        if let Some(tx) = self.cmd_tx.take() {
            let _ = tx.send(Cmd::Shutdown);
        }
        if let Some(h) = self.worker_handle.take() {
            let _ = h.join();
        }
        self.device = None;
        self.input_device_name = None;
        Ok(())
    }

    fn build_stream<T>(
        device: &cpal::Device,
        config: &cpal::SupportedStreamConfig,
        sample_tx: mpsc::Sender<MonoPacket>,
        channels: usize,
        first_frame_seen: Arc<AtomicBool>,
        stream_failed: Arc<AtomicBool>,
    ) -> Result<cpal::Stream, cpal::BuildStreamError>
    where
        T: Sample + SizedSample + Send + 'static,
        f32: cpal::FromSample<T>,
    {
        let mut output_buffer = Vec::new();

        let sample_rate = config.sample_rate().0;
        let stream_cb = move |data: &[T], info: &cpal::InputCallbackInfo| {
            output_buffer.clear();

            if channels == 1 {
                // Direct conversion without intermediate Vec
                output_buffer.extend(data.iter().map(|&sample| sample.to_sample::<f32>()));
            } else {
                // Convert to mono directly
                let frame_count = data.len() / channels;
                output_buffer.reserve(frame_count);

                for frame in data.chunks_exact(channels) {
                    let mono_sample = frame
                        .iter()
                        .map(|&sample| sample.to_sample::<f32>())
                        .sum::<f32>()
                        / channels as f32;
                    output_buffer.push(mono_sample);
                }
            }

            if !output_buffer.is_empty() {
                first_frame_seen.store(true, Ordering::Relaxed);
            }

            // CoreAudio supplies host time. CPAL already accounts for input delay.
            #[cfg(target_os = "macos")]
            let capture_ns = info
                .timestamp()
                .capture
                .duration_since(&cpal::StreamInstant::new(0, 0))
                .map_or(0, |time| time.as_nanos() as u64);
            #[cfg(not(target_os = "macos"))]
            let capture_ns = {
                let _ = info;
                crate::meeting_feed::host_time_ns()
                    .saturating_sub(output_buffer.len() as u64 * 1_000_000_000 / sample_rate as u64)
            };
            if sample_tx
                .send(MonoPacket {
                    capture_ns,
                    sample_rate,
                    samples: output_buffer.clone(),
                })
                .is_err()
            {
                log::error!("Failed to send samples");
            }
        };

        device.build_input_stream(
            &config.clone().into(),
            stream_cb,
            move |err| {
                stream_failed.store(true, Ordering::Release);
                log::error!("Stream error: {}", err);
            },
            None,
        )
    }

    fn get_preferred_config(
        device: &cpal::Device,
    ) -> Result<cpal::SupportedStreamConfig, Box<dyn std::error::Error>> {
        let supported_configs = device.supported_input_configs()?;
        let mut best_config: Option<cpal::SupportedStreamConfigRange> = None;

        // Try to find a config that supports 16kHz, prioritizing better formats
        for config_range in supported_configs {
            if config_range.min_sample_rate().0 <= constants::WHISPER_SAMPLE_RATE
                && config_range.max_sample_rate().0 >= constants::WHISPER_SAMPLE_RATE
            {
                match best_config {
                    None => best_config = Some(config_range),
                    Some(ref current) => {
                        // Prioritize F32 > I16 > I32 > others
                        let score = |fmt: cpal::SampleFormat| match fmt {
                            cpal::SampleFormat::F32 => 4,
                            cpal::SampleFormat::I16 => 3,
                            cpal::SampleFormat::I32 => 2,
                            _ => 1,
                        };

                        if score(config_range.sample_format()) > score(current.sample_format()) {
                            best_config = Some(config_range);
                        }
                    }
                }
            }
        }

        if let Some(config) = best_config {
            return Ok(config.with_sample_rate(cpal::SampleRate(constants::WHISPER_SAMPLE_RATE)));
        }

        // If no config supports 16kHz, fall back to default
        Ok(device.default_input_config()?)
    }
}

struct PreRollBuffer {
    samples: VecDeque<f32>,
    valid: VecDeque<bool>,
    max_samples: usize,
}

impl PreRollBuffer {
    fn new(max_samples: usize) -> Self {
        Self {
            samples: VecDeque::with_capacity(max_samples),
            valid: VecDeque::with_capacity(max_samples),
            max_samples,
        }
    }

    fn push_frame(&mut self, frame: &[f32]) {
        self.push_frame_with_validity(frame, Some(frame.len()));
    }

    fn push_frame_with_validity(&mut self, frame: &[f32], valid: Option<usize>) {
        let valid = valid.filter(|&valid| valid <= frame.len());
        // Output-frame padding belongs only to the completed recording. Keep
        // every available filtered sample, but no appended zeros, in pre-roll.
        let frame = valid.map_or(frame, |valid| &frame[..valid]);
        let frame = &frame[frame.len().saturating_sub(self.max_samples)..];
        if frame.is_empty() {
            return;
        }

        let overflow = self
            .samples
            .len()
            .saturating_add(frame.len())
            .saturating_sub(self.max_samples);
        self.samples.drain(..overflow);
        self.valid.drain(..overflow);
        self.samples.extend(frame);
        self.valid
            .extend(std::iter::repeat_n(valid.is_some(), frame.len()));
    }

    fn extend_into(&self, out: &mut Vec<f32>) {
        out.extend(self.samples.iter().copied());
    }
}

struct LocalChunkRequest {
    range: Range<usize>,
    reply: oneshot::Sender<Vec<f32>>,
}

struct RecordingObservation {
    analysis: DictationAnalysis,
    raw_samples: usize,
    // Dropped with the operation on Stop, replacement, or shutdown.
    local_chunk: Option<LocalChunkRequest>,
}

impl RecordingObservation {
    fn send_ready_chunk(&mut self, retained: &[f32]) {
        let Some(request) = self
            .local_chunk
            .take_if(|chunk| retained.len() >= chunk.range.end)
        else {
            return;
        };
        if !request.reply.is_closed() {
            let _ = request.reply.send(retained[request.range].to_vec());
        }
    }

    fn frame(&mut self, samples: &[f32], valid: Option<usize>) {
        self.analysis.observe(samples, valid);
        self.raw_samples = self.raw_samples.saturating_add(valid.unwrap_or(0));
    }

    fn retained(&self, appended: usize, frame_len: usize, valid: Option<usize>) {
        let Some(valid) = valid else {
            self.analysis.invalidate();
            return;
        };
        let real = appended.saturating_sub(frame_len.saturating_sub(valid));
        if real > self.raw_samples {
            self.analysis.invalidate();
            return;
        }
        self.analysis
            .retain(appended, self.raw_samples - real..self.raw_samples);
    }
}

fn handle_start(
    processed_samples: &mut Vec<f32>,
    pre_roll_samples: &PreRollBuffer,
    recording: &mut bool,
    drain_cursor: &mut usize,
    silence_run_samples: &mut usize,
    saw_pause_since_last_drain: &mut bool,
    startup_passthrough_remaining: &mut usize,
    startup_passthrough_samples: usize,
) {
    processed_samples.clear();
    pre_roll_samples.extend_into(processed_samples);
    *recording = true;
    *drain_cursor = 0;
    *silence_run_samples = 0;
    *saw_pause_since_last_drain = false;
    *startup_passthrough_remaining = startup_passthrough_samples;
}

fn drain_recording(
    recording: bool,
    processed_samples: &[f32],
    drain_cursor: &mut usize,
    saw_pause_since_last_drain: &mut bool,
) -> DrainResult {
    if !recording {
        return DrainResult {
            samples: Vec::new(),
            total_speech_samples: 0,
            saw_pause: false,
        };
    }

    if *drain_cursor > processed_samples.len() {
        *drain_cursor = processed_samples.len();
    }

    let delta = processed_samples[*drain_cursor..].to_vec();
    *drain_cursor = processed_samples.len();
    let saw_pause = *saw_pause_since_last_drain;
    *saw_pause_since_last_drain = false;

    DrainResult {
        samples: delta,
        total_speech_samples: processed_samples.len(),
        saw_pause,
    }
}

pub(super) fn frame_has_quiet_speech_energy(samples: &[f32]) -> bool {
    if samples.is_empty() {
        return false;
    }

    let mut sum_squares = 0.0f32;
    let mut peak = 0.0f32;

    for sample in samples {
        let abs = sample.abs();
        sum_squares += sample * sample;
        peak = peak.max(abs);
    }

    let rms = (sum_squares / samples.len() as f32).sqrt();
    rms >= QUIET_SPEECH_RMS_THRESHOLD || peak >= QUIET_SPEECH_PEAK_THRESHOLD
}

#[derive(Default)]
struct MicrophoneRoute {
    meeting: Option<MeetingMicrophone>,
    borrowed: bool,
    accept_from_ns: u64,
}

fn run_consumer(
    in_sample_rate: u32,
    vad: Option<Arc<Mutex<Box<dyn vad::VoiceActivityDetector>>>>,
    sample_rx: mpsc::Receiver<MonoPacket>,
    cmd_rx: mpsc::Receiver<Cmd>,
    level_cb: Option<Arc<LevelCallback>>,
) {
    const SPEECH_SAMPLE_RATE: usize = crate::audio_toolkit::constants::WHISPER_SAMPLE_RATE as usize;
    // Recorder-local pre-roll only helps while upstream microphone streaming is already warm.
    // Long-idle stream-closed misses stay explicitly deferred to the audio manager lifecycle.
    const PRE_ROLL_SAMPLES: usize = SPEECH_SAMPLE_RATE * 500 / 1000; // 500ms
    const PAUSE_THRESHOLD_SAMPLES: usize = SPEECH_SAMPLE_RATE * 300 / 1000; // 300ms
    const STARTUP_PASSTHROUGH_SAMPLES: usize = SPEECH_SAMPLE_RATE * 650 / 1000; // 650ms

    let mut frame_resampler = FrameResampler::new(
        in_sample_rate as usize,
        SPEECH_SAMPLE_RATE,
        Duration::from_millis(30),
    );

    let mut processed_samples = Vec::<f32>::new();
    let mut pre_roll_samples = PreRollBuffer::new(PRE_ROLL_SAMPLES);
    let mut recording = false;
    let mut drain_cursor = 0usize;
    let mut silence_run_samples = 0usize;
    let mut saw_pause_since_last_drain = false;
    let mut startup_passthrough_remaining = 0usize;
    let mut observation: Option<RecordingObservation> = None;
    let mut route = MicrophoneRoute::default();

    // ---------- spectrum visualisation setup ---------------------------- //
    const BUCKETS: usize = 16;
    const WINDOW_SIZE: usize = 512;
    let mut last_waveform = None;
    let mut visualizer = AudioVisualiser::new(
        in_sample_rate,
        WINDOW_SIZE,
        BUCKETS,
        400.0,  // vocal_min_hz
        4000.0, // vocal_max_hz
    );

    fn handle_frame(
        samples: &[f32],
        recording: bool,
        vad: &Option<Arc<Mutex<Box<dyn vad::VoiceActivityDetector>>>>,
        out_buf: &mut Vec<f32>,
        startup_passthrough_remaining: &mut usize,
        silence_run_samples: &mut usize,
    ) {
        if !recording {
            return;
        }

        // Keep the first slice intact while the detector stabilizes.
        if *startup_passthrough_remaining > 0 {
            out_buf.extend_from_slice(samples);
            *startup_passthrough_remaining =
                startup_passthrough_remaining.saturating_sub(samples.len());
        } else if let Some(vad_arc) = vad {
            let mut det = vad_arc.lock().unwrap();
            match det.push_frame(samples).unwrap_or(VadFrame::Speech(samples)) {
                VadFrame::Speech(buf) => {
                    // SmoothedVad can return up to 24 prior frames on onset.
                    // Only the gap since our last write is still unpublished.
                    // This also covers hangover and quiet frames retained below.
                    let unseen = silence_run_samples.saturating_add(samples.len());
                    out_buf.extend_from_slice(&buf[buf.len().saturating_sub(unseen)..]);
                }
                VadFrame::Noise if frame_has_quiet_speech_energy(samples) => {
                    out_buf.extend_from_slice(samples);
                }
                VadFrame::Noise => {
                    *silence_run_samples = silence_run_samples.saturating_add(samples.len());
                    return;
                }
            }
        } else {
            out_buf.extend_from_slice(samples);
        }
        *silence_run_samples = 0;
    }

    fn handle_cmd(
        cmd: Cmd,
        recording: &mut bool,
        frame_resampler: &mut FrameResampler,
        processed_samples: &mut Vec<f32>,
        pre_roll_samples: &mut PreRollBuffer,
        vad: &Option<Arc<Mutex<Box<dyn vad::VoiceActivityDetector>>>>,
        visualizer: &mut AudioVisualiser,
        drain_cursor: &mut usize,
        silence_run_samples: &mut usize,
        saw_pause_since_last_drain: &mut bool,
        startup_passthrough_remaining: &mut usize,
        observation: &mut Option<RecordingObservation>,
        route: &mut MicrophoneRoute,
    ) -> bool {
        match cmd {
            Cmd::Start(_) | Cmd::StartObserved(_) => {
                route.meeting = match &cmd {
                    Cmd::Start(tap) => tap.clone(),
                    _ => None,
                };
                route.borrowed = false;
                if route.meeting.is_some() {
                    route.accept_from_ns = crate::meeting_feed::host_time_ns();
                    frame_resampler.reset();
                    pre_roll_samples.samples.clear();
                    pre_roll_samples.valid.clear();
                }
                if let Some(previous) = observation.take() {
                    previous.analysis.invalidate();
                }
                if let Cmd::StartObserved(analysis) = cmd {
                    if !pre_roll_samples.valid.iter().all(|valid| *valid) {
                        analysis.invalidate();
                    }
                    let pre_roll: Vec<_> = pre_roll_samples.samples.iter().copied().collect();
                    analysis.observe(&pre_roll, Some(pre_roll.len()));
                    analysis.retain(pre_roll.len(), 0..pre_roll.len());
                    *observation = Some(RecordingObservation {
                        analysis,
                        raw_samples: pre_roll.len(),
                        local_chunk: None,
                    });
                }
                handle_start(
                    processed_samples,
                    pre_roll_samples,
                    recording,
                    drain_cursor,
                    silence_run_samples,
                    saw_pause_since_last_drain,
                    startup_passthrough_remaining,
                    STARTUP_PASSTHROUGH_SAMPLES,
                );
                visualizer.reset(); // Reset visualization buffer
                if let Some(v) = vad {
                    v.lock().unwrap().reset();
                }
                false
            }
            Cmd::ObservationBoundary(is_borrowed, next, reply_tx) => {
                if route.meeting.is_none() || route.borrowed == is_borrowed {
                    return false;
                }
                let boundary_ns = crate::meeting_feed::host_time_ns();
                if is_borrowed {
                    let delta = drain_recording(
                        *recording,
                        processed_samples,
                        drain_cursor,
                        saw_pause_since_last_drain,
                    );
                    // Only a caller that accepted the handoff can pause the meeting.
                    if reply_tx.send(delta).is_err() {
                        return false;
                    }
                    frame_resampler.begin_isolated_run();
                    handle_start(
                        processed_samples,
                        pre_roll_samples,
                        recording,
                        drain_cursor,
                        silence_run_samples,
                        saw_pause_since_last_drain,
                        startup_passthrough_remaining,
                        STARTUP_PASSTHROUGH_SAMPLES,
                    );
                    *observation = next.map(|analysis| RecordingObservation {
                        analysis,
                        raw_samples: 0,
                        local_chunk: None,
                    });
                } else {
                    // Finish this utterance before returning the microphone.
                    // VAD needs full frames, but the observer and caller must
                    // share offsets that exclude frame completion zeros.
                    frame_resampler.finish_with_validity(|frame, valid| {
                        if let Some(observer) = observation.as_mut() {
                            observer.frame(frame, valid);
                        }
                        if frame.is_empty() {
                            return;
                        }
                        let before = processed_samples.len();
                        handle_frame(
                            frame,
                            true,
                            vad,
                            processed_samples,
                            startup_passthrough_remaining,
                            silence_run_samples,
                        );
                        let real = valid.unwrap_or(frame.len());
                        let padding = (frame.len() - real).min(processed_samples.len() - before);
                        processed_samples.truncate(processed_samples.len() - padding);
                        if let Some(observer) = observation.as_ref() {
                            observer.retained(processed_samples.len() - before, real, valid);
                        }
                    });
                    if let Some(previous) = observation.take() {
                        previous.analysis.finish();
                    }
                    // Incremental drains have their own cursor. Return the full
                    // operation, then start the next read at offset zero.
                    let _ = reply_tx.send(DrainResult {
                        total_speech_samples: processed_samples.len(),
                        samples: std::mem::take(processed_samples),
                        saw_pause: *saw_pause_since_last_drain,
                    });
                    *drain_cursor = 0;
                    *saw_pause_since_last_drain = false;
                    frame_resampler.reset();
                }
                route.borrowed = is_borrowed;
                route.accept_from_ns = boundary_ns;
                if let Some(v) = vad {
                    v.lock().unwrap().reset();
                }
                false
            }
            Cmd::ReadLocalChunk {
                binding_id,
                operation_id,
                request,
            } => {
                if let Some(observer) = observation.as_mut() {
                    if *recording
                        && observer.analysis.matches(&binding_id, operation_id)
                        && !request.range.is_empty()
                        && request.range.start <= processed_samples.len()
                        && observer
                            .local_chunk
                            .as_ref()
                            .is_none_or(|pending| pending.reply.is_closed())
                    {
                        observer.local_chunk = Some(request);
                        observer.send_ready_chunk(processed_samples);
                    }
                }
                false
            }
            Cmd::ReadDictation {
                binding_id,
                operation_id,
                offset,
                limit,
                reply,
            } => {
                let result = if *recording
                    && observation
                        .as_ref()
                        .is_some_and(|o| o.analysis.matches(&binding_id, operation_id))
                {
                    processed_samples
                        .get(offset..)
                        .filter(|tail| tail.len() <= limit)
                        .map(|tail| tail.to_vec())
                        .ok_or(())
                } else {
                    Err(())
                };
                let _ = reply.send(result);
                false
            }
            Cmd::Drain(reply_tx) => {
                let _ = reply_tx.send(drain_recording(
                    *recording,
                    processed_samples,
                    drain_cursor,
                    saw_pause_since_last_drain,
                ));
                false
            }
            Cmd::Stop(reply_tx) => {
                if route.meeting.take().is_some() {
                    // A direct meeting Stop may bypass Restore. Discard any
                    // private tail and reject late packets even in warm idle.
                    route.borrowed = false;
                    route.accept_from_ns = crate::meeting_feed::host_time_ns();
                    frame_resampler.reset();
                    processed_samples.clear();
                    if let Some(previous) = observation.take() {
                        previous.analysis.invalidate();
                    }
                }
                *recording = false;

                let mut flush_passthrough = 0usize;
                let mut trailing_padding = 0;
                frame_resampler.finish_with_validity(&mut |frame: &[f32], valid| {
                    pre_roll_samples.push_frame_with_validity(frame, valid);
                    if let Some(observer) = observation.as_mut() {
                        observer.frame(frame, valid);
                    }
                    if frame.is_empty() {
                        return;
                    }
                    let before = processed_samples.len();
                    // we still want to process the last few frames
                    handle_frame(
                        frame,
                        true,
                        vad,
                        processed_samples,
                        &mut flush_passthrough,
                        silence_run_samples,
                    );
                    let appended = processed_samples.len() - before;
                    if appended != 0 {
                        trailing_padding = valid
                            .map_or(0, |count| frame.len().saturating_sub(count).min(appended));
                    }
                    if let Some(observer) = observation.as_ref() {
                        observer.retained(appended, frame.len(), valid);
                    }
                });

                if let Some(observer) = observation.take() {
                    observer.analysis.finish();
                }

                *drain_cursor = 0;
                *silence_run_samples = 0;
                *saw_pause_since_last_drain = false;
                *startup_passthrough_remaining = 0;
                let boundary = processed_samples.len() - trailing_padding;
                let _ = reply_tx.send((std::mem::take(processed_samples), boundary));
                false
            }
            Cmd::Shutdown => {
                if let Some(observer) = observation.take() {
                    observer.analysis.invalidate();
                }
                true
            }
        }
    }

    loop {
        while let Ok(cmd) = cmd_rx.try_recv() {
            if handle_cmd(
                cmd,
                &mut recording,
                &mut frame_resampler,
                &mut processed_samples,
                &mut pre_roll_samples,
                &vad,
                &mut visualizer,
                &mut drain_cursor,
                &mut silence_run_samples,
                &mut saw_pause_since_last_drain,
                &mut startup_passthrough_remaining,
                &mut observation,
                &mut route,
            ) {
                return;
            }
        }

        let packet = match sample_rx.recv_timeout(Duration::from_millis(20)) {
            Ok(s) => s,
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => break, // stream closed
        };

        // The meeting owns raw input (including silence), never the dictation
        // pre-roll, VAD output or borrowed samples. Transfer the existing packet.
        // CPAL and commands travel on separate queues. Reject packets captured
        // before the last handoff, including after a meeting stops.
        if packet.capture_ns < route.accept_from_ns {
            continue;
        }
        // Resolve sample ownership before visualization, including delayed
        // packets from a private borrow. Never gate pre-roll or VAD on UI state.
        if let Some(cb) = &level_cb {
            let source = if route.meeting.is_some() && !route.borrowed {
                Waveform::Meeting
            } else {
                Waveform::Dictation
            };
            if (cb.active)(source) {
                if last_waveform != Some(source) {
                    visualizer.reset();
                    last_waveform = Some(source);
                }
                if let Some(levels) = visualizer.feed(&packet.samples) {
                    (cb.emit)(source, levels);
                }
            } else {
                last_waveform = None;
            }
        }

        if let Some(tap) = &route.meeting {
            if !route.borrowed {
                tap.lock().unwrap().push(packet);
                continue;
            }
        }
        if route.meeting.is_none() {
            if let Some(observer) = &observation {
                observer.analysis.observe_fn_tail(&packet);
            }
        }
        frame_resampler.push_with_validity(&packet.samples, &mut |frame: &[f32], valid| {
            if route.meeting.is_none() {
                pre_roll_samples.push_frame_with_validity(frame, valid);
            }
            if let Some(observer) = observation.as_mut() {
                observer.frame(frame, valid);
            }
            if frame.is_empty() {
                return;
            }
            let before = processed_samples.len();
            handle_frame(
                frame,
                recording,
                &vad,
                &mut processed_samples,
                &mut startup_passthrough_remaining,
                &mut silence_run_samples,
            );
            if let Some(observer) = observation.as_mut() {
                observer.retained(processed_samples.len() - before, frame.len(), valid);
                observer.send_ready_chunk(&processed_samples);
            }
            if recording && silence_run_samples >= PAUSE_THRESHOLD_SAMPLES {
                saw_pause_since_last_drain = true;
            }
        });

        // non-blocking check for a command
        while let Ok(cmd) = cmd_rx.try_recv() {
            if handle_cmd(
                cmd,
                &mut recording,
                &mut frame_resampler,
                &mut processed_samples,
                &mut pre_roll_samples,
                &vad,
                &mut visualizer,
                &mut drain_cursor,
                &mut silence_run_samples,
                &mut saw_pause_since_last_drain,
                &mut startup_passthrough_remaining,
                &mut observation,
                &mut route,
            ) {
                return;
            }
        }
    }
}
#[cfg(test)]
mod tests {
    use super::{
        drain_recording, frame_has_quiet_speech_energy, handle_start, normalize_transcription_pcm,
        AudioRecorder, DrainResult, LevelCallback, PreRollBuffer, Waveform,
    };
    use std::sync::atomic::Ordering;

    #[test]
    fn speech_resuming_after_quiet_frames_never_replays_retained_audio() {
        use super::{run_consumer, MonoPacket};
        use crate::audio_toolkit::vad::{SmoothedVad, VadFrame, VoiceActivityDetector};
        use std::sync::{mpsc, Arc, Mutex};

        struct Detector;
        impl VoiceActivityDetector for Detector {
            fn push_frame<'a>(&'a mut self, frame: &'a [f32]) -> anyhow::Result<VadFrame<'a>> {
                Ok(if frame[0] > 0.02 {
                    VadFrame::Speech(frame)
                } else {
                    VadFrame::Noise
                })
            }
        }

        let vad = SmoothedVad::new(Box::new(Detector), 24, 12, 1);
        let (input, samples) = mpsc::sync_channel(0);
        let (commands, control) = mpsc::channel();
        let mut recorder = AudioRecorder::new().unwrap();
        recorder.cmd_tx = Some(commands);
        recorder.worker_handle = Some(std::thread::spawn(move || {
            run_consumer(
                16_000,
                Some(Arc::new(Mutex::new(Box::new(vad)))),
                samples,
                control,
                None,
            );
        }));
        recorder
            .start_with_analysis(
                Some(crate::audio_toolkit::DictationAnalysis::test_local_fn()),
                None,
            )
            .unwrap();
        recorder.drain().unwrap();
        let send = |values: &[f32]| {
            let frames: Vec<f32> = values.iter().flat_map(|&v| vec![v; 480]).collect();
            input
                .send(MonoPacket {
                    capture_ns: 1,
                    sample_rate: 16_000,
                    samples: frames.clone(),
                })
                .unwrap();
            frames
        };
        let mut opening = vec![0.03; 22]; // Startup passthrough
        opening.push(0.04);
        opening.extend([0.0; 12]); // Hangover
        opening.extend([0.003, 0.004]); // Below VAD, retained by the energy check
        let mut expected = send(&opening);
        assert_eq!(recorder.drain().unwrap().samples.len(), expected.len());
        let resumed = send(&[0.0, 0.0, 0.05, 0.05]);
        let delta = recorder.drain().unwrap();
        assert_eq!(delta.samples.len(), resumed.len());
        assert_eq!(delta.samples, resumed);
        let read = |operation| {
            recorder
                .request_dictation_samples("transcribe", operation, expected.len(), resumed.len())
                .unwrap()
                .recv_timeout(std::time::Duration::from_secs(1))
                .unwrap()
        };
        assert!(read(41).is_err());
        assert_eq!(read(42).unwrap(), resumed);
        assert_eq!(read(42).unwrap(), resumed); // Retry after a lost reply.
        expected.extend(resumed);
        let (actual, boundary) = recorder.stop_with_sample_boundary().unwrap();
        assert_eq!(boundary, expected.len());
        assert!(actual[..boundary] == expected);
        recorder.close().unwrap();
    }

    #[test]
    fn inactive_waveform_preserves_the_first_words_without_level_callbacks() {
        use super::{run_consumer, MonoPacket};
        use std::sync::mpsc;

        // A rendezvous ensures both warm packets have reached the consumer
        // before Start, without relying on a level callback to synchronize.
        let (input, samples) = mpsc::sync_channel(0);
        let (commands, control) = mpsc::channel();
        let mut recorder = AudioRecorder::new().unwrap();
        recorder.cmd_tx = Some(commands);
        recorder.worker_handle = Some(std::thread::spawn(move || {
            run_consumer(
                16_000,
                None,
                samples,
                control,
                Some(LevelCallback::new(
                    |_| false,
                    |_, _| panic!("idle waveform emitted levels"),
                )),
            );
        }));
        for amplitude in [0.1, 0.2] {
            input
                .send(MonoPacket {
                    capture_ns: crate::meeting_feed::host_time_ns(),
                    sample_rate: 16_000,
                    samples: vec![amplitude; 960],
                })
                .unwrap();
        }
        recorder.start().unwrap();
        assert_eq!(
            recorder.stop().unwrap(),
            [vec![0.1; 960], vec![0.2; 960]].concat()
        );
        recorder.close().unwrap();
    }

    #[test]
    fn meeting_microphone_keeps_recording_after_a_timed_out_borrow() {
        use super::{run_consumer, MeetingMicrophone, MonoPacket};
        use std::sync::mpsc;

        let (input, samples) = mpsc::channel();
        let (commands, control) = mpsc::channel();
        let tap = MeetingMicrophone::default();
        let mut recorder = AudioRecorder::new().unwrap();
        recorder.cmd_tx = Some(commands);
        recorder
            .start_with_analysis(None, Some(tap.clone()))
            .unwrap();

        // Keep the worker stopped until the caller gives up on the queued borrow.
        assert_eq!(
            recorder.observation_boundary(true, None),
            Err(mpsc::RecvTimeoutError::Timeout)
        );
        let worker = std::thread::spawn(move || run_consumer(16_000, None, samples, control, None));
        recorder.drain().unwrap(); // Both queued commands have now run.
        let capture_ns = crate::meeting_feed::host_time_ns();
        input
            .send(MonoPacket {
                capture_ns,
                sample_rate: 16_000,
                samples: vec![0.2; 960],
            })
            .unwrap();
        drop(input);
        worker.join().unwrap();
        let packets = tap.lock().unwrap();
        assert_eq!(packets.len(), 1);
        assert_eq!(packets[0].capture_ns, capture_ns);
        assert_eq!(packets[0].samples, vec![0.2; 960]);
    }

    #[test]
    fn meeting_microphone_keeps_raw_silence_and_excludes_preroll_and_borrowed_audio() {
        use super::{run_consumer, Cmd, MeetingMicrophone, MonoPacket};
        use std::{sync::mpsc, time::Duration};
        let (input, samples) = mpsc::channel();
        let (commands, control) = mpsc::channel();
        let (seen, processed) = mpsc::channel();
        let tap = MeetingMicrophone::default();
        let worker = std::thread::spawn(move || {
            run_consumer(
                16_000,
                None,
                samples,
                control,
                Some(LevelCallback::new(
                    |_| true,
                    move |waveform, _| seen.send(waveform).unwrap(),
                )),
            );
        });
        let send = |capture_ns, value, expected| {
            input
                .send(MonoPacket {
                    capture_ns,
                    sample_rate: 16_000,
                    samples: vec![value; 960],
                })
                .unwrap();
            if let Some(expected) = expected {
                assert_eq!(
                    processed.recv_timeout(Duration::from_secs(1)).unwrap(),
                    expected
                );
            }
        };
        let boundary = |borrowed| {
            let (tx, rx) = mpsc::sync_channel(0);
            commands
                .send(Cmd::ObservationBoundary(borrowed, None, tx))
                .unwrap();
            rx.recv_timeout(Duration::from_secs(1)).unwrap()
        };
        send(0, 0.1, Some(Waveform::Dictation)); // warm, before Start
        commands.send(Cmd::Start(Some(tap.clone()))).unwrap();
        let (tx, rx) = mpsc::channel();
        commands.send(Cmd::Drain(tx)).unwrap();
        rx.recv_timeout(Duration::from_secs(1)).unwrap();
        send(
            crate::meeting_feed::host_time_ns(),
            0.0,
            Some(Waveform::Meeting),
        );
        boundary(true);
        send(
            crate::meeting_feed::host_time_ns(),
            0.9,
            Some(Waveform::Dictation),
        );
        assert_eq!(boundary(false).samples, vec![0.9; 960]);
        send(0, 0.8, None); // queued before Restore, delivered after it
        let resumed = crate::meeting_feed::host_time_ns();
        send(resumed, 0.2, Some(Waveform::Meeting));

        // Even if the caller has stopped waiting for dictation samples,
        // a queued restore must still return the microphone to the meeting.
        boundary(true);
        send(
            crate::meeting_feed::host_time_ns(),
            0.7,
            Some(Waveform::Dictation),
        );
        let (tx, rx) = mpsc::sync_channel(0);
        drop(rx);
        commands
            .send(Cmd::ObservationBoundary(false, None, tx))
            .unwrap();
        let (tx, rx) = mpsc::channel();
        commands.send(Cmd::Drain(tx)).unwrap();
        rx.recv_timeout(Duration::from_secs(1)).unwrap();
        send(
            crate::meeting_feed::host_time_ns(),
            0.3,
            Some(Waveform::Meeting),
        );
        commands.send(Cmd::Shutdown).unwrap();
        worker.join().unwrap();
        let packets = tap.lock().unwrap();
        assert_eq!(packets.len(), 3);
        assert_eq!(packets[0].samples, vec![0.0; 960]);
        assert_eq!(packets[1].capture_ns, resumed);
        assert_eq!(packets[1].samples, vec![0.2; 960]);
        assert_eq!(packets[2].samples, vec![0.3; 960]);
    }

    fn test_recorder(sample_rate: u32) -> (AudioRecorder, impl Fn(u64, f32, usize)) {
        use super::{run_consumer, MonoPacket};
        use std::{sync::mpsc, time::Duration};

        let (input, samples) = mpsc::channel();
        let (commands, control) = mpsc::channel();
        let (seen, processed) = mpsc::channel();
        let worker = std::thread::spawn(move || {
            run_consumer(
                sample_rate,
                None,
                samples,
                control,
                Some(LevelCallback::new(
                    |_| true,
                    move |waveform, _| seen.send(waveform).unwrap(),
                )),
            );
        });
        let send = move |capture_ns, value, len| {
            input
                .send(MonoPacket {
                    capture_ns,
                    sample_rate,
                    samples: vec![value; len],
                })
                .unwrap();
            // Stale packets are dropped before both visualization and audio.
            if capture_ns != 0 {
                processed.recv_timeout(Duration::from_secs(1)).unwrap();
            }
        };
        let mut recorder = AudioRecorder::new().unwrap();
        recorder.cmd_tx = Some(commands);
        recorder.worker_handle = Some(worker);
        (recorder, send)
    }

    #[tokio::test]
    async fn local_chunk_is_delivered_at_the_retained_boundary_without_polling() {
        use crate::audio_toolkit::DictationAnalysis;
        use tokio::sync::oneshot::error::TryRecvError;

        let (mut recorder, send) = test_recorder(16_000);
        recorder
            .start_with_analysis(Some(DictationAnalysis::test_local_fn()), None)
            .unwrap();
        let mut window = recorder
            .request_local_chunk("transcribe", 42, 0..160_000)
            .unwrap();
        recorder.drain().unwrap(); // Wait until the read is registered.
        send(1, 0.2, 333 * 480);
        assert_eq!(recorder.drain().unwrap().total_speech_samples, 159_840);
        assert_eq!(window.try_recv(), Err(TryRecvError::Empty));

        // No timer, drain or other command after crossing 10 s.
        send(2, 0.3, 960);
        let pcm = tokio::time::timeout(std::time::Duration::from_secs(1), window)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(pcm.len(), 160_000);
        assert!(pcm[..159_840].iter().all(|&x| x == 0.2));
        assert!(pcm[159_840..].iter().all(|&x| x == 0.3));

        // A late request must complete immediately, even without more packets.
        let ready = recorder
            .request_local_chunk("transcribe", 42, 136_000..160_800)
            .unwrap();
        let pcm = tokio::time::timeout(std::time::Duration::from_secs(1), ready)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(pcm.len(), 24_800);
        let mut pending = recorder
            .request_local_chunk("transcribe", 42, 136_000..320_000)
            .unwrap();
        let mut stale = recorder
            .request_local_chunk("transcribe", 43, 0..100)
            .unwrap();
        recorder.drain().unwrap();
        assert_eq!(stale.try_recv(), Err(TryRecvError::Closed));
        assert_eq!(pending.try_recv(), Err(TryRecvError::Empty));
        let (_, boundary) = recorder.stop_with_sample_boundary().unwrap();
        assert_eq!(boundary, 160_800);
        assert_eq!(pending.try_recv(), Err(TryRecvError::Closed));
        recorder.close().unwrap();
    }

    #[test]
    fn adaptive_fn_sees_raw_native_packets_and_never_writes_padding_to_recording() {
        let observer =
            crate::audio_toolkit::SpeechObserver::new("resources/models/silero_vad_v4.onnx".into());
        let analysis = observer.begin("transcribe", 7);
        let (mut recorder, send) = test_recorder(48_000);
        recorder
            .start_with_analysis(Some(analysis.clone()), None)
            .unwrap();
        recorder.drain().unwrap();
        let up = 1_000_000_000;
        assert!(!analysis.arm_fn_tail(up));
        analysis.enable_local_fn();
        assert!(analysis.arm_fn_tail(up));
        assert!(!analysis.arm_fn_tail(up));
        send(up, 0.0, 1920);
        recorder.drain().unwrap();
        assert!(analysis.try_early_fn_release(up + 40_000_000));
        let (_, boundary) = recorder.stop_with_sample_boundary().unwrap();
        assert!(boundary <= 640);
        assert!(!analysis.try_early_fn_release(up + 40_000_000));
        recorder.close().unwrap();
    }

    #[test]
    fn meeting_microphone_isolates_partial_frames_and_read_offsets_between_borrows() {
        use super::MeetingMicrophone;
        use crate::audio_toolkit::SpeechObserver;
        use std::time::Duration;

        let now = crate::meeting_feed::host_time_ns;
        let observer = SpeechObserver::without_worker();
        let (mut recorder, send) = test_recorder(16_000);
        send(now(), 0.8, 800); // Warm pre-roll and a partial frame before the meeting.
        recorder
            .start_with_analysis(None, Some(MeetingMicrophone::default()))
            .unwrap();
        recorder
            .observation_boundary(true, Some(observer.begin("transcribe", 1)))
            .unwrap();
        send(now(), 0.9, 800); // 480 samples plus a 320-sample tail.
        let first = recorder.observation_boundary(false, None).unwrap();
        send(now(), 0.2, 960); // Meeting audio bypasses the dictation resampler.
        recorder
            .observation_boundary(true, Some(observer.begin("transcribe", 2)))
            .unwrap();
        send(now(), 0.4, 640); // 480 plus 160 must never complete the previous tail.
        let read = recorder
            .request_dictation_samples("transcribe", 2, 0, 2000)
            .unwrap()
            .recv_timeout(Duration::from_secs(1))
            .unwrap()
            .unwrap();
        assert!(
            read.iter().all(|&value| value == 0.4),
            "a previous borrow leaked into this read"
        );
        assert_eq!(read.len(), 480);
        assert_eq!(first.samples, vec![0.9; 800]);
        send(0, 0.7, 960); // Late meeting packet.
        recorder.drain().unwrap();
        assert_eq!(
            recorder.observation_boundary(false, None).unwrap().samples,
            vec![0.4; 640]
        );
        assert!(recorder.stop().unwrap().is_empty());
        send(0, 0.6, 960); // Late meeting packet after Stop.
        send(now(), 0.3, 960);
        recorder.start().unwrap();
        assert_eq!(recorder.stop().unwrap(), vec![0.3; 960]);
        recorder.close().unwrap();
    }

    #[test]
    fn meeting_microphone_flushes_only_the_current_borrows_fft_tail() {
        let (mut recorder, send) = test_recorder(48_000);
        recorder
            .start_with_analysis(None, Some(super::MeetingMicrophone::default()))
            .unwrap();
        recorder.observation_boundary(true, None).unwrap();
        send(crate::meeting_feed::host_time_ns(), 0.6, 2_400);
        let first = recorder.observation_boundary(false, None).unwrap();
        assert_eq!(first.samples.len(), 800);
        assert!(first.samples[795] > 0.5);
        recorder.observation_boundary(true, None).unwrap();
        send(crate::meeting_feed::host_time_ns(), 0.0, 1_920);
        let second = recorder.observation_boundary(false, None).unwrap();
        assert_eq!(second.samples, vec![0.0; 640]);
        recorder.close().unwrap();
    }

    #[test]
    fn recorder_start_rejects_an_unopened_stream() {
        let recorder = AudioRecorder::new().expect("create recorder");

        let error = recorder.start().expect_err("closed stream must not start");

        assert!(error.to_string().contains("not open"));
    }

    #[test]
    fn recorder_start_rejects_a_stream_after_device_error() {
        let recorder = AudioRecorder::new().expect("create recorder");
        assert!(!recorder.has_stream_failed());
        recorder.stream_failed.store(true, Ordering::Release);
        assert!(recorder.has_stream_failed());

        let error = recorder.start().expect_err("failed stream must not start");

        assert!(error.to_string().contains("device error"));
    }

    #[test]
    fn recorder_detects_a_worker_that_exited_without_a_device_error() {
        let mut recorder = AudioRecorder::new().expect("create recorder");
        let (tx, rx) = std::sync::mpsc::channel();
        recorder.worker_handle = Some(std::thread::spawn(move || {
            rx.recv().unwrap();
        }));
        assert!(!recorder.has_stream_failed());
        tx.send(()).unwrap();
        while !recorder.worker_handle.as_ref().unwrap().is_finished() {
            std::thread::yield_now();
        }
        assert!(recorder.has_stream_failed());
        assert!(recorder.start().is_err());
        recorder.close().unwrap();
    }

    #[test]
    fn pre_roll_keeps_validity_aligned_across_wrap_and_replacement() {
        let mut pre_roll = PreRollBuffer::new(4);
        pre_roll.push_frame_with_validity(&[0.1, 0.2, 0.3], None);
        pre_roll.push_frame_with_validity(&[0.4, 0.5, 0.0], Some(2));
        pre_roll.push_frame_with_validity(&[0.6], Some(2));
        assert_eq!(pre_roll.samples, [0.3, 0.4, 0.5, 0.6]);
        assert_eq!(pre_roll.valid, [false, true, true, false]);

        pre_roll.push_frame_with_validity(&[0.1, 0.2, 0.3, 0.4, 0.5, 0.0], Some(5));
        assert_eq!(pre_roll.samples, [0.2, 0.3, 0.4, 0.5]);
        assert_eq!(pre_roll.valid, [true; 4]);
    }

    #[test]
    fn recorder_drain_only_emits_new_samples_after_seeded_pre_roll() {
        let mut pre_roll = PreRollBuffer::new(4);
        pre_roll.push_frame(&[0.1, 0.2]);

        let mut processed_samples = vec![9.0];
        let mut recording = false;
        let mut drain_cursor = 0;
        let mut silence_run_samples = 12;
        let mut saw_pause_since_last_drain = true;
        let mut startup_passthrough_remaining = 0;

        handle_start(
            &mut processed_samples,
            &pre_roll,
            &mut recording,
            &mut drain_cursor,
            &mut silence_run_samples,
            &mut saw_pause_since_last_drain,
            &mut startup_passthrough_remaining,
            10,
        );

        processed_samples.extend_from_slice(&[0.3, 0.4]);
        let first = drain_recording(
            recording,
            &processed_samples,
            &mut drain_cursor,
            &mut saw_pause_since_last_drain,
        );
        let second = drain_recording(
            recording,
            &processed_samples,
            &mut drain_cursor,
            &mut saw_pause_since_last_drain,
        );

        assert_eq!(
            first,
            DrainResult {
                samples: vec![0.1, 0.2, 0.3, 0.4],
                total_speech_samples: 4,
                saw_pause: false,
            }
        );
        assert_eq!(
            second,
            DrainResult {
                samples: Vec::new(),
                total_speech_samples: 4,
                saw_pause: false,
            }
        );
    }

    #[test]
    fn quiet_speech_energy_fallback_accepts_low_voice_frames() {
        let quiet_voice = vec![0.0014; 480];
        let silence = vec![0.0002; 480];

        assert!(frame_has_quiet_speech_energy(&quiet_voice));
        assert!(!frame_has_quiet_speech_energy(&silence));
    }

    #[test]
    fn normalize_transcription_pcm_resamples_to_target_rate() {
        let source = vec![0.0; 44_100];
        let normalized = normalize_transcription_pcm(&source, 44_100, 1).expect("resample audio");

        assert_eq!(normalized.len(), 16_000);
    }
}
