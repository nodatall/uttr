use super::release_tail::ReleaseTail;
use ndarray::{Array1, Array2, Array3};
use ort::{session::builder::GraphOptimizationLevel, value::Value};
use std::{
    collections::VecDeque,
    ops::{Range, RangeInclusive},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicU8, Ordering},
        mpsc::{self, SyncSender},
        Arc, Mutex, OnceLock,
    },
    time::{Duration, Instant},
};
use tokio::sync::watch;

const CAPTURE_FRAME_SAMPLES: usize = 480;
const MODEL_FRAME_SAMPLES: usize = 512;
const PHASES: [usize; 8] = [0, 64, 128, 192, 256, 320, 384, 448];
const TERMINAL_FRAMES: usize = 8;
const OUTPUT_WAIT: Duration = Duration::from_millis(100);
const QUEUED_FRAMES: usize = 256;
const MAX_SAMPLES: usize = 16_000 * 60 * 60 * 2;
const MAX_RETAINED_BLOCKS: usize = MAX_SAMPLES / CAPTURE_FRAME_SAMPLES + 32;
// At most one capture frame or one terminal batch can be ahead of other phases.
const MAX_PENDING_SCORES: usize = TERMINAL_FRAMES + 2;

#[derive(Clone, Copy, Debug, Default)]
pub enum SpeechEvidence {
    #[default]
    Unknown,
    Complete {
        max_score: f32,
    },
    /// A synchronized interval settled both gates. The exact maximum is unknown.
    PositivePrefix,
}

impl SpeechEvidence {
    // None collects full scores for calibration and keeps the phrase filter enabled.
    pub(crate) const NO_SPEECH_CUTOFF: Option<f32> = Some(0.16);
    const POSITIVE_SCORES: RangeInclusive<f32> = 0.5..=1.0;

    pub(crate) fn is_positive(self) -> bool {
        match self {
            Self::Unknown => false,
            Self::Complete { max_score } => Self::POSITIVE_SCORES.contains(&max_score),
            Self::PositivePrefix => true,
        }
    }
}

#[derive(Default)]
struct EvidenceState {
    retained_blocks: usize,
    retained_samples: usize,
    retained_source_end: usize,
    evidence: SpeechEvidence,
    raw_samples: usize,
}

#[derive(Clone, Copy, PartialEq)]
enum Completion {
    Pending,
    Finished,
    Invalid,
}

#[derive(Clone, Copy)]
struct FinishReadiness {
    deadline: Instant,
    eligible: bool,
}

struct Session {
    binding_id: String,
    operation_id: u64,
    invalid: AtomicBool,
    invalid_reason: AtomicU8,
    loaded: AtomicBool,
    local_fn: AtomicBool,
    fn_tail: OnceLock<Mutex<ReleaseTail>>,
    released_early: AtomicBool,
    finish_requested: AtomicBool,
    finish_readiness: Mutex<Option<FinishReadiness>>,
    completion: watch::Sender<Completion>,
    state: Mutex<EvidenceState>,
}

impl Session {
    fn invalidate(&self, reason: u8) {
        let _ =
            self.invalid_reason
                .compare_exchange(0, reason, Ordering::AcqRel, Ordering::Acquire);
        self.invalid.store(true, Ordering::Release);
        self.completion.send_replace(Completion::Invalid);
    }
}

/// One recording's identity and finalized evidence. Capture never waits for inference.
#[derive(Clone)]
pub struct DictationAnalysis {
    session: Arc<Session>,
    tx: SyncSender<Message>,
}

impl DictationAnalysis {
    #[cfg(test)]
    pub(crate) fn test_unarmed() -> Self {
        // Keep the observer queue open for Begin, without a background model.
        let (tx, _rx) = mpsc::sync_channel(1);
        SpeechObserver { tx }.begin("transcribe", 42)
    }

    #[cfg(test)]
    pub(crate) fn test_local_fn() -> Self {
        let analysis = Self::test_unarmed();
        analysis.enable_local_fn();
        analysis
    }

    pub(crate) fn binding_matches(&self, binding_id: &str) -> bool {
        self.session.binding_id == binding_id
    }

    pub fn matches(&self, binding_id: &str, operation_id: u64) -> bool {
        self.session.binding_id == binding_id && self.session.operation_id == operation_id
    }

    pub(crate) fn enable_local_fn(&self) {
        self.session.local_fn.store(true, Ordering::Release);
    }

    fn valid_local_fn(&self) -> bool {
        self.session.local_fn.load(Ordering::Acquire)
            && !self.session.invalid.load(Ordering::Acquire)
            && !self.session.finish_requested.load(Ordering::Acquire)
    }

    // Arm at most once per operation. A re-press or a replaced session cannot
    // reuse evidence from the preceding key-up.
    pub(crate) fn arm_fn_tail(&self, released_ns: u64) -> bool {
        self.valid_local_fn()
            && self
                .session
                .fn_tail
                .set(Mutex::new(ReleaseTail::new(released_ns)))
                .is_ok()
    }

    pub(crate) fn observe_fn_tail(&self, packet: &super::MonoPacket) {
        if let Some(tail) = self.session.fn_tail.get() {
            if let Ok(mut tail) = tail.try_lock() {
                tail.push(packet);
            }
        }
    }

    pub(crate) fn try_early_fn_release(&self, now_ns: u64) -> bool {
        let quiet = self
            .session
            .fn_tail
            .get()
            .and_then(|tail| tail.try_lock().ok())
            .is_some_and(|mut tail| tail.quiet(now_ns));
        if !quiet || !self.valid_local_fn() {
            return false;
        }
        self.session.released_early.store(true, Ordering::Release);
        true
    }

    pub(crate) fn released_early(&self) -> bool {
        self.session.released_early.load(Ordering::Acquire)
    }

    pub fn invalidate(&self) {
        self.session.invalidate(2);
    }

    pub fn whole_recording_evidence(&self) -> SpeechEvidence {
        if self.session.invalid.load(Ordering::Acquire) {
            return SpeechEvidence::Unknown;
        }
        let Ok(state) = self.session.state.try_lock() else {
            return SpeechEvidence::Unknown;
        };
        if self.session.invalid.load(Ordering::Acquire) {
            return SpeechEvidence::Unknown;
        }
        state.evidence
    }

    /// The deadline belongs to release, not to the later ASR/output completion.
    /// Return a snapshot so a timeout cannot turn into a rejection after this await.
    pub(crate) async fn output_evidence(&self) -> SpeechEvidence {
        let started = Instant::now();
        let mut completion = self.session.completion.subscribe();
        let readiness = *self.session.finish_readiness.lock().unwrap();
        let status = if self.session.invalid.load(Ordering::Acquire) {
            "invalid"
        } else if *completion.borrow() != Completion::Pending {
            "ready"
        } else if let Some(readiness) = readiness.filter(|readiness| readiness.eligible) {
            let deadline = tokio::time::Instant::from_std(readiness.deadline);
            let completed = tokio::time::timeout_at(deadline, async {
                loop {
                    if *completion.borrow_and_update() != Completion::Pending {
                        break;
                    }
                    if completion.changed().await.is_err() {
                        break;
                    }
                }
            })
            .await;
            if completed.is_err() {
                "timeout"
            } else {
                "signaled"
            }
        } else {
            "unarmed-or-loading"
        };
        log::info!(
            "[speech-observer-output] operation={} status={} wait_us={}",
            self.session.operation_id,
            status,
            started.elapsed().as_micros()
        );
        if matches!(status, "timeout" | "unarmed-or-loading") {
            SpeechEvidence::Unknown
        } else {
            self.whole_recording_evidence()
        }
    }

    fn send(&self, message: Message) {
        if self.tx.try_send(message).is_err() {
            self.session.invalidate(1);
        }
    }

    pub(super) fn observe(&self, samples: &[f32], valid_samples: Option<usize>) {
        let Some(valid_samples) = valid_samples.filter(|&valid| valid <= samples.len()) else {
            self.session.invalidate(3);
            return;
        };
        if self.session.finish_requested.load(Ordering::Acquire) {
            self.session.invalidate(3);
            return;
        }
        if self.session.invalid.load(Ordering::Acquire) {
            return;
        }
        for chunk in samples[..valid_samples].chunks(CAPTURE_FRAME_SAMPLES) {
            if chunk.iter().any(|sample| !sample.is_finite()) {
                self.session.invalidate(4);
                return;
            }
            self.send(Message::Samples(self.session.clone(), chunk.to_vec()));
        }
    }

    pub(super) fn retain(&self, retained_len: usize, source: Range<usize>) {
        if retained_len == 0 || self.session.invalid.load(Ordering::Acquire) {
            return;
        }
        if self.session.finish_requested.load(Ordering::Acquire)
            || source.end > MAX_SAMPLES
            || source.start > source.end
            || source.len() > retained_len
        {
            self.session.invalidate(3);
            return;
        }
        self.send(Message::Retained(
            self.session.clone(),
            retained_len,
            source,
        ));
    }

    pub(super) fn finish(&self) {
        let released = Instant::now();
        if self.session.finish_requested.swap(true, Ordering::AcqRel) {
            return;
        }
        let eligible = self.session.loaded.load(Ordering::Acquire)
            && !self.session.invalid.load(Ordering::Acquire);
        *self.session.finish_readiness.lock().unwrap() = Some(FinishReadiness {
            deadline: released + OUTPUT_WAIT,
            eligible,
        });
        log::info!(
            "[speech-observer-finish] operation={} loaded_eligible={} deadline_ms=100",
            self.session.operation_id,
            eligible
        );
        self.send(Message::Finish(self.session.clone()));
    }
}

enum Message {
    Begin(Arc<Session>),
    Samples(Arc<Session>, Vec<f32>),
    Retained(Arc<Session>, usize, Range<usize>),
    Finish(Arc<Session>),
}

#[derive(Clone)]
pub struct SpeechObserver {
    tx: SyncSender<Message>,
}

impl SpeechObserver {
    #[cfg(test)]
    pub(super) fn without_worker() -> Self {
        let (tx, _) = mpsc::sync_channel(0);
        Self { tx }
    }

    pub fn new(model_path: PathBuf) -> Self {
        let (tx, rx) = mpsc::sync_channel(QUEUED_FRAMES);
        std::thread::spawn(move || run_worker(model_path, rx));
        Self { tx }
    }

    pub fn begin(&self, binding_id: &str, operation_id: u64) -> DictationAnalysis {
        let (completion, _) = watch::channel(Completion::Pending);
        let handle = DictationAnalysis {
            session: Arc::new(Session {
                binding_id: binding_id.to_string(),
                operation_id,
                invalid: AtomicBool::new(false),
                invalid_reason: AtomicU8::new(0),
                loaded: AtomicBool::new(false),
                local_fn: AtomicBool::new(false),
                fn_tail: OnceLock::new(),
                released_early: AtomicBool::new(false),
                finish_requested: AtomicBool::new(false),
                finish_readiness: Mutex::new(None),
                completion,
                state: Mutex::new(EvidenceState::default()),
            }),
            tx: self.tx.clone(),
        };
        handle.send(Message::Begin(handle.session.clone()));
        handle
    }
}

/// The pinned vad-rs v4 tensor contract, with weights shared by all phase states.
struct Model {
    session: ort::session::Session,
    sample_rate: Array1<i64>,
}

impl Model {
    fn new(path: &Path) -> anyhow::Result<Self> {
        Ok(Self {
            session: ort::session::Session::builder()?
                .with_optimization_level(GraphOptimizationLevel::Level3)?
                .with_intra_threads(1)?
                .with_inter_threads(1)?
                .commit_from_file(path)?,
            sample_rate: Array1::from_vec(vec![16_000]),
        })
    }

    fn compute(&mut self, phase: &mut Phase, frame: &[f32]) -> anyhow::Result<f32> {
        let input = Value::from_array(Array2::from_shape_vec(
            (1, MODEL_FRAME_SAMPLES),
            frame.to_vec(),
        )?)?;
        let result = self.session.run(ort::inputs![
            "input" => input,
            "sr" => Value::from_array(self.sample_rate.clone())?,
            "h" => Value::from_array(phase.h.clone())?,
            "c" => Value::from_array(phase.c.clone())?,
        ])?;
        let (_, h) = result["hn"].try_extract_tensor::<f32>()?;
        let (_, c) = result["cn"].try_extract_tensor::<f32>()?;
        let (_, output) = result["output"].try_extract_tensor::<f32>()?;
        let value = *output
            .first()
            .ok_or_else(|| anyhow::anyhow!("empty VAD output"))?;
        anyhow::ensure!(
            value.is_finite() && (0.0..=1.0).contains(&value),
            "invalid VAD probability"
        );
        anyhow::ensure!(
            h.iter().chain(c).all(|value| value.is_finite()),
            "invalid VAD state"
        );
        let next_h = Array3::from_shape_vec((2, 1, 64), h.to_vec())?;
        let next_c = Array3::from_shape_vec((2, 1, 64), c.to_vec())?;
        phase.h = next_h;
        phase.c = next_c;
        Ok(value)
    }
}

struct Score {
    start: i64,
    end: i64,
    value: f32,
}

struct Phase {
    origin: usize,
    h: Array3<f32>,
    c: Array3<f32>,
    pending: Vec<f32>,
    frames: usize,
    covered_samples: usize,
    scores: VecDeque<Score>,
}

impl Phase {
    fn new(origin: usize) -> Self {
        Self {
            origin,
            h: Array3::zeros((2, 1, 64)),
            c: Array3::zeros((2, 1, 64)),
            pending: vec![0.0; origin],
            frames: 0,
            covered_samples: 0,
            scores: VecDeque::with_capacity(MAX_PENDING_SCORES),
        }
    }
}

struct WorkerSession {
    session: Arc<Session>,
    phases: [Phase; 8],
    raw_samples: usize,
    positive_prefix: Option<usize>,
    cursor: i64,
    max_score: f64,
    intervals: usize,
    process_micros: u128,
}

impl WorkerSession {
    fn new(session: Arc<Session>) -> Self {
        Self {
            session,
            phases: PHASES.map(Phase::new),
            raw_samples: 0,
            positive_prefix: None,
            cursor: 0,
            max_score: 0.0,
            intervals: 0,
            process_micros: 0,
        }
    }

    fn score(&mut self, model: &mut Model, index: usize, frame: &[f32], terminal: bool) -> bool {
        let started = Instant::now();
        let phase = &mut self.phases[index];
        let result = model.compute(phase, frame);
        self.process_micros += started.elapsed().as_micros();
        let Ok(value) = result else {
            self.session.invalidate(5);
            return false;
        };
        if phase.scores.len() >= MAX_PENDING_SCORES {
            self.session.invalidate(1);
            return false;
        }
        let start = (phase.frames * MODEL_FRAME_SAMPLES) as i64 - phase.origin as i64;
        let end = start + MODEL_FRAME_SAMPLES as i64;
        phase.frames += 1;
        if !terminal {
            phase.covered_samples = (end.max(0) as usize).min(self.raw_samples);
        }
        phase.scores.push_back(Score { start, end, value });
        self.aggregate();
        true
    }

    fn aggregate(&mut self) {
        loop {
            let mut end = i64::MAX;
            let mut sum = 0.0f64;
            for phase in &mut self.phases {
                while phase
                    .scores
                    .front()
                    .is_some_and(|score| score.end <= self.cursor)
                {
                    phase.scores.pop_front();
                }
                let Some(score) = phase.scores.front() else {
                    return;
                };
                if score.start > self.cursor {
                    return;
                }
                end = end.min(score.end);
                sum += f64::from(score.value);
            }
            self.max_score = self.max_score.max(sum / PHASES.len() as f64);
            self.intervals += 1;
            self.cursor = end;
        }
    }

    fn observe(&mut self, model: &mut Model, samples: &[f32]) {
        if self.raw_samples.saturating_add(samples.len()) > MAX_SAMPLES {
            self.session.invalidate(1);
            return;
        }
        self.raw_samples += samples.len();
        if self.positive_prefix.is_some() {
            return;
        }
        for index in 0..PHASES.len() {
            self.phases[index].pending.extend_from_slice(samples);
            while self.phases[index].pending.len() >= MODEL_FRAME_SAMPLES {
                let frame: Vec<_> = self.phases[index]
                    .pending
                    .drain(..MODEL_FRAME_SAMPLES)
                    .collect();
                if !self.score(model, index, &frame, false) {
                    return;
                }
            }
        }
        // The maximum across synchronized intervals can only increase. Keep
        // validating and counting every subsequent block until Finish.
        let max_score = self.max_score as f32;
        if SpeechEvidence::NO_SPEECH_CUTOFF.is_some_and(|cutoff| max_score >= cutoff)
            && SpeechEvidence::POSITIVE_SCORES.contains(&max_score)
        {
            self.positive_prefix = Some(self.raw_samples);
        }
    }

    fn finish(&mut self, model: &mut Model) {
        if self.raw_samples < MODEL_FRAME_SAMPLES || self.positive_prefix.is_some() {
            return;
        }
        for index in 0..PHASES.len() {
            if self.session.invalid.load(Ordering::Acquire) {
                return;
            }
            if !self.phases[index].pending.is_empty() {
                let mut frame = [0.0; MODEL_FRAME_SAMPLES];
                let pending = &mut self.phases[index].pending;
                frame[..pending.len()].copy_from_slice(pending);
                pending.clear();
                if !self.score(model, index, &frame, false) {
                    return;
                }
            }
            for _ in 0..TERMINAL_FRAMES {
                if self.session.invalid.load(Ordering::Acquire)
                    || !self.score(model, index, &[0.0; MODEL_FRAME_SAMPLES], true)
                {
                    return;
                }
            }
        }
    }

    fn covered(&self) -> bool {
        self.phases.iter().all(|phase| match self.positive_prefix {
            // Only claim coverage up to the last synchronized interval.
            Some(prefix) => {
                phase.covered_samples >= self.cursor as usize
                    && phase.covered_samples + phase.pending.len() == prefix
            }
            None => phase.covered_samples == self.raw_samples,
        })
    }
}

fn run_worker(model_path: PathBuf, rx: mpsc::Receiver<Message>) {
    let mut model: Option<Model> = None;
    let mut active: Option<WorkerSession> = None;
    let mut init_micros = 0;
    while let Ok(message) = rx.recv() {
        match message {
            Message::Begin(session) => {
                if let Some(previous) = active.take() {
                    previous.session.invalidate(2);
                }
                if session.invalid.load(Ordering::Acquire) {
                    continue;
                }
                init_micros = 0;
                if model.is_none() {
                    let started = Instant::now();
                    match Model::new(&model_path) {
                        Ok(loaded) => model = Some(loaded),
                        Err(error) => {
                            log::warn!("Dictation speech observer could not load: {error}");
                            session.invalidate(5);
                        }
                    }
                    init_micros = started.elapsed().as_micros();
                }
                session.loaded.store(model.is_some(), Ordering::Release);
                active = Some(WorkerSession::new(session));
            }
            Message::Samples(session, samples) => {
                if let (Some(worker), Some(model)) = (active.as_mut(), model.as_mut()) {
                    if Arc::ptr_eq(&worker.session, &session)
                        && !session.invalid.load(Ordering::Acquire)
                    {
                        worker.observe(model, &samples);
                    }
                }
            }
            Message::Retained(session, retained_len, source) => {
                if !active
                    .as_ref()
                    .is_some_and(|worker| Arc::ptr_eq(&worker.session, &session))
                    || session.invalid.load(Ordering::Acquire)
                {
                    continue;
                }
                let mut state = session.state.lock().unwrap();
                if state.retained_blocks >= MAX_RETAINED_BLOCKS
                    || state.retained_samples.saturating_add(retained_len) > MAX_SAMPLES
                {
                    drop(state);
                    session.invalidate(1);
                    continue;
                }
                state.retained_blocks += 1;
                state.retained_samples += retained_len;
                state.retained_source_end = state.retained_source_end.max(source.end);
            }
            Message::Finish(session) => {
                let Some(mut worker) = active.take() else {
                    continue;
                };
                if !Arc::ptr_eq(&worker.session, &session) {
                    active = Some(worker);
                    continue;
                }
                let terminal_started = Instant::now();
                if !session.invalid.load(Ordering::Acquire) {
                    if let Some(model) = model.as_mut() {
                        worker.finish(model);
                    }
                }
                let terminal_micros = terminal_started.elapsed().as_micros();
                let mut state = session.state.lock().unwrap();
                state.raw_samples = worker.raw_samples;
                let covered = worker.covered();
                if state.retained_source_end > worker.raw_samples
                    || (worker.raw_samples >= MODEL_FRAME_SAMPLES && !covered)
                {
                    drop(state);
                    session.invalidate(3);
                    state = session.state.lock().unwrap();
                }
                let complete = !session.invalid.load(Ordering::Acquire)
                    && covered
                    && worker.raw_samples >= MODEL_FRAME_SAMPLES
                    && worker.intervals > 0;
                state.evidence = if !complete {
                    SpeechEvidence::Unknown
                } else if worker.positive_prefix.is_some() {
                    SpeechEvidence::PositivePrefix
                } else {
                    SpeechEvidence::Complete {
                        max_score: worker.max_score as f32,
                    }
                };
                let retained_samples = state.retained_samples;
                drop(state);
                // Publish after releasing the evidence lock. A late cancellation still wins.
                if !session.invalid.load(Ordering::Acquire) {
                    session.completion.send_replace(Completion::Finished);
                }
                let reason = match session.invalid_reason.load(Ordering::Acquire) {
                    1 => "queue-or-memory-limit",
                    2 => "cancelled-or-replaced",
                    3 => "invalid-audio-coverage",
                    4 => "invalid-pcm",
                    5 => "model-error",
                    _ if worker.raw_samples < MODEL_FRAME_SAMPLES => "insufficient-real-audio",
                    _ if !complete => "incomplete-analysis",
                    _ if worker.positive_prefix.is_some() => "positive-prefix",
                    _ => "complete",
                };
                let release_elapsed = session
                    .finish_readiness
                    .lock()
                    .unwrap()
                    .map(|readiness| readiness.deadline - OUTPUT_WAIT)
                    .map(|released| released.elapsed().as_micros());
                log::info!(
                    "[speech-observer] binding={} operation={} raw_samples={} retained_samples={} observed_max_score={:.9} complete={} reason={} init_us={} process_us={} terminal_us={} release_elapsed_us={:?}",
                    session.binding_id, session.operation_id, worker.raw_samples, retained_samples,
                    worker.max_score, complete, reason, init_micros, worker.process_micros,
                    terminal_micros, release_elapsed,
                );
            }
        }
    }
    if let Some(worker) = active {
        worker.session.invalidate(2);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wait_until(ready: impl Fn() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !ready() {
            assert!(Instant::now() < deadline, "observer did not drain");
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    fn analyze(
        observer: &SpeechObserver,
        operation_id: u64,
        samples: &[f32],
        retained_end: usize,
    ) -> DictationAnalysis {
        let analysis = observer.begin("transcribe", operation_id);
        analysis.observe(samples, Some(samples.len()));
        analysis.retain(retained_end, 0..retained_end);
        // The retained block is queued after all samples, including any positive prefix.
        wait_until(|| analysis.session.state.lock().unwrap().retained_blocks == 1);
        assert!(matches!(
            analysis.whole_recording_evidence(),
            SpeechEvidence::Unknown
        ));
        analysis.finish();
        wait_until(|| *analysis.session.completion.borrow() != Completion::Pending);
        analysis
    }

    fn positive_samples() -> Vec<f32> {
        // A synthetic harmonic sweep crosses the positive threshold before the quiet tail.
        let mut samples: Vec<f32> = (0..16_000)
            .map(|i| {
                let t = i as f32 / 16_000.0;
                let phase = std::f32::consts::TAU * (130.0 + 120.0 * t) * t;
                (1..=32)
                    .map(|k| (phase * k as f32).sin() / k as f32)
                    .sum::<f32>()
                    * (0.1 + 0.09 * (34.0 * t).sin())
            })
            .collect();
        samples.resize(32_001, 0.0);
        samples
    }

    #[test]
    fn positive_prefix_still_requires_the_entire_retained_range() {
        let observer = SpeechObserver::new("resources/models/silero_vad_v4.onnx".into());
        let samples = positive_samples();
        let invalid = analyze(&observer, 1, &samples, samples.len() + 1);
        assert!(invalid.session.invalid.load(Ordering::Acquire));
        assert!(matches!(
            invalid.whole_recording_evidence(),
            SpeechEvidence::Unknown
        ));
    }

    #[test]
    fn positive_prefix_expires_on_invalidation_and_never_carries_into_silence() {
        let observer = SpeechObserver::new("resources/models/silero_vad_v4.onnx".into());
        let samples = positive_samples();
        let valid = analyze(&observer, 1, &samples, samples.len());
        assert!(matches!(
            valid.whole_recording_evidence(),
            SpeechEvidence::PositivePrefix
        ));
        let state = valid.session.state.lock().unwrap();
        assert_eq!(state.raw_samples, samples.len());
        assert_eq!(state.retained_samples, samples.len());
        drop(state);

        let silence = analyze(&observer, 2, &[0.0; 1_001], 1_001);
        assert!(matches!(silence.whole_recording_evidence(),
            SpeechEvidence::Complete { max_score } if max_score < 0.16));

        valid.invalidate();
        assert!(matches!(
            valid.whole_recording_evidence(),
            SpeechEvidence::Unknown
        ));
    }
}
