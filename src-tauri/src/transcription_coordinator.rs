use crate::actions::{promote_active_transcription_to_edit_mode, ACTION_MAP};
use crate::managers::audio::AudioRecordingManager;
use crate::managers::full_system_audio::FullSystemAudioSessionManager;
use crate::managers::transcription::TranscriptionManager;
use crate::scribe_live::{FnPress, LiveGate};
use crate::{shortcut, utils};
use log::{debug, error, info, warn};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter, Manager};

const DEBOUNCE: Duration = Duration::from_millis(30);
const PROCESSING_WATCHDOG: Duration = Duration::from_secs(20);
const SUPPRESS_AFTER_IGNORED_PUSH_TO_TALK_RELEASE: Duration = Duration::from_millis(1500);
const SLOW_START_LOG_THRESHOLD: Duration = Duration::from_millis(500);
static NEXT_OPERATION_ID: AtomicU64 = AtomicU64::new(1);

pub type OperationId = u64;

#[derive(Clone, Debug, PartialEq, Eq)]
struct Operation {
    binding_id: String,
    id: OperationId,
    push_to_talk_shortcut: Option<String>,
}

impl Operation {
    fn new(binding_id: &str, hotkey: &str, push_to_talk: bool) -> Self {
        Self {
            binding_id: binding_id.to_string(),
            id: next_operation_id(),
            push_to_talk_shortcut: (push_to_talk && binding_id == "transcribe")
                .then(|| hotkey.to_string()),
        }
    }

    #[cfg(test)]
    fn with_id(binding_id: &str, id: OperationId) -> Self {
        Self {
            binding_id: binding_id.to_string(),
            id,
            push_to_talk_shortcut: None,
        }
    }

    fn matches_push_to_talk_release(&self, hotkey: &str) -> bool {
        // A delayed hardware release can arrive after a signal or toggle starts a new operation.
        self.push_to_talk_shortcut.as_deref() == Some(hotkey)
    }

    fn fn_hold_on_release(&self, hotkey: &str, observed: Option<Duration>) -> Option<Duration> {
        observed.filter(|_| self.matches_push_to_talk_release(hotkey))
    }

    fn matches(&self, binding_id: &str, operation_id: OperationId) -> bool {
        self.binding_id == binding_id && self.id == operation_id
    }
}

fn next_operation_id() -> OperationId {
    NEXT_OPERATION_ID.fetch_add(1, Ordering::Relaxed)
}

/// Commands processed sequentially by the coordinator thread.
enum Command {
    Input {
        binding_id: String,
        hotkey_string: String,
        is_pressed: bool,
        push_to_talk: bool,
        received_at: Instant,
        fn_press: Option<FnPress>,
        observed_fn_hold: Option<Duration>,
    },
    StartMeeting {
        display_id: Option<u32>,
        reply: tokio::sync::oneshot::Sender<Result<(), String>>,
    },
    StopMeeting,
    UserCancel,
    CancelFinished,
    ProcessingFinished {
        binding_id: String,
        operation_id: OperationId,
    },
}

/// Pipeline lifecycle, owned exclusively by the coordinator thread.
#[derive(Clone, Debug, PartialEq, Eq)]
enum QuickDictationStage {
    Recording(Operation),
    Processing(Operation),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum QuickDictationInputAction {
    Start,
    Stop,
    Ignore,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MeetingStopAction {
    StopMeeting,
    StopQuickThenMeeting,
    StopMeetingAndWaitForQuick,
    Ignore,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum UserCancelAction {
    CancelStandalone,
    CancelQuickRecording,
    CancelQuickProcessing,
    CancelPendingQuickProcessing,
    CancelStoppingDictationRecording,
    CancelStoppingDictationProcessing,
    Ignore,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum ProcessingFinishedAction {
    None,
    DispatchMeetingStop(Operation),
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum ControlEffect {
    EndMeetingCapture(Operation),
    DispatchMeetingStop(Operation),
    StopTrackedDictation(Operation),
    CancelStandaloneRecording(OperationId),
    CancelStandaloneProcessing(OperationId),
    CancelQuickRecording {
        meeting: Operation,
        quick: Operation,
    },
    CancelQuickProcessing(Operation),
    CancelStoppingDictationRecording(Operation),
    CancelStoppingDictationProcessing(Operation),
    ClearQuickUi(OperationId),
    ReleaseDictationOperation(OperationId),
    ReleaseMeeting(OperationId),
    IgnoreCancel,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Stage {
    Idle,
    Recording(Operation),
    MeetingRecording {
        meeting: Operation,
        quick_dictation: Option<QuickDictationStage>,
    },
    MeetingStopPendingQuick {
        meeting: Operation,
        quick_processing: Operation,
    },
    MeetingStopping {
        meeting: Operation,
        dictation: Option<QuickDictationStage>,
        meeting_finished: bool,
    },
    Processing(Operation),
}

fn stage_label(stage: &Stage) -> String {
    match stage {
        Stage::Idle => "Idle".to_string(),
        Stage::Recording(operation) => {
            format!("Recording({}:{})", operation.binding_id, operation.id)
        }
        Stage::MeetingRecording {
            meeting,
            quick_dictation,
        } => match quick_dictation {
            Some(QuickDictationStage::Recording(quick)) => {
                format!(
                    "MeetingRecording({}:{}, quick=Recording({}:{}))",
                    meeting.binding_id, meeting.id, quick.binding_id, quick.id
                )
            }
            Some(QuickDictationStage::Processing(quick)) => {
                format!(
                    "MeetingRecording({}:{}, quick=Processing({}:{}))",
                    meeting.binding_id, meeting.id, quick.binding_id, quick.id
                )
            }
            None => format!("MeetingRecording({}:{})", meeting.binding_id, meeting.id),
        },
        Stage::MeetingStopPendingQuick {
            meeting,
            quick_processing,
        } => format!(
            "MeetingStopPendingQuick({}:{}, quick={}:{})",
            meeting.binding_id, meeting.id, quick_processing.binding_id, quick_processing.id
        ),
        Stage::MeetingStopping {
            meeting,
            dictation,
            meeting_finished,
        } => format!(
            "MeetingStopping({}:{}, dictation={dictation:?}, meeting_finished={meeting_finished})",
            meeting.binding_id, meeting.id
        ),
        Stage::Processing(operation) => {
            format!("Processing({}:{})", operation.binding_id, operation.id)
        }
    }
}

fn processing_watchdog_can_reset(stage: &Stage) -> bool {
    matches!(
        stage,
        Stage::Processing(operation)
            if operation.binding_id != "transcribe_full_system_audio"
    )
}

fn meeting_stop_action(stage: &Stage) -> MeetingStopAction {
    match stage {
        Stage::MeetingRecording {
            quick_dictation: None,
            ..
        } => MeetingStopAction::StopMeeting,
        Stage::MeetingRecording {
            quick_dictation: Some(QuickDictationStage::Recording(_)),
            ..
        } => MeetingStopAction::StopQuickThenMeeting,
        Stage::MeetingRecording {
            quick_dictation: Some(QuickDictationStage::Processing(_)),
            ..
        } => MeetingStopAction::StopMeetingAndWaitForQuick,
        _ => MeetingStopAction::Ignore,
    }
}

fn user_cancel_action(stage: &Stage) -> UserCancelAction {
    match stage {
        Stage::Recording(_) => UserCancelAction::CancelStandalone,
        Stage::Processing(operation) if operation.binding_id != "transcribe_full_system_audio" => {
            UserCancelAction::CancelStandalone
        }
        Stage::MeetingRecording {
            quick_dictation: Some(QuickDictationStage::Recording(_)),
            ..
        } => UserCancelAction::CancelQuickRecording,
        Stage::MeetingRecording {
            quick_dictation: Some(QuickDictationStage::Processing(_)),
            ..
        } => UserCancelAction::CancelQuickProcessing,
        Stage::MeetingStopPendingQuick { .. } => UserCancelAction::CancelPendingQuickProcessing,
        Stage::MeetingStopping {
            dictation: Some(QuickDictationStage::Recording(_)),
            ..
        } => UserCancelAction::CancelStoppingDictationRecording,
        Stage::MeetingStopping {
            dictation: Some(QuickDictationStage::Processing(_)),
            ..
        } => UserCancelAction::CancelStoppingDictationProcessing,
        Stage::Idle
        | Stage::Processing(_)
        | Stage::MeetingRecording {
            quick_dictation: None,
            ..
        }
        | Stage::MeetingStopping {
            dictation: None, ..
        } => UserCancelAction::Ignore,
    }
}

fn is_repeated_meeting_input(stage: &Stage, binding_id: &str) -> bool {
    match stage {
        Stage::MeetingRecording { meeting, .. } | Stage::MeetingStopping { meeting, .. } => {
            meeting.binding_id == binding_id
        }
        Stage::Processing(operation) => {
            operation.binding_id == "transcribe_full_system_audio"
                && operation.binding_id == binding_id
        }
        _ => false,
    }
}

fn can_start_dictation_while_legacy_meeting_processing(stage: &Stage, binding_id: &str) -> bool {
    binding_id == "transcribe"
        && matches!(
            stage,
            Stage::Processing(Operation { binding_id: active_binding, .. })
                if active_binding == "transcribe_full_system_audio"
        )
}

fn cancel_shortcut_should_be_registered(stage: &Stage) -> bool {
    match stage {
        Stage::Recording(operation) | Stage::Processing(operation) => {
            operation.binding_id != "transcribe_full_system_audio"
        }
        Stage::MeetingRecording {
            quick_dictation: Some(_),
            ..
        }
        | Stage::MeetingStopPendingQuick { .. }
        | Stage::MeetingStopping {
            dictation: Some(_), ..
        } => true,
        Stage::Idle
        | Stage::MeetingRecording {
            quick_dictation: None,
            ..
        }
        | Stage::MeetingStopping {
            dictation: None, ..
        } => false,
    }
}

fn sync_cancel_shortcut(app: &AppHandle, stage: &Stage) {
    if cancel_shortcut_should_be_registered(stage) {
        shortcut::register_cancel_shortcut(app);
    } else {
        shortcut::unregister_cancel_shortcut(app);
    }
}

#[derive(Default)]
struct PushToTalkSuppression {
    ignored_press_binding: Option<String>,
    suppress_until: Option<Instant>,
}

impl PushToTalkSuppression {
    fn note_ignored_processing_press(&mut self, binding_id: &str) {
        self.ignored_press_binding = Some(binding_id.to_string());
    }

    fn consume_release_after_ignored_press(&mut self, binding_id: &str, now: Instant) -> bool {
        if self.ignored_press_binding.as_deref() != Some(binding_id) {
            return false;
        }

        self.ignored_press_binding = None;
        self.suppress_until = Some(now + SUPPRESS_AFTER_IGNORED_PUSH_TO_TALK_RELEASE);
        true
    }

    fn suppresses_press(&mut self, binding_id: &str, now: Instant) -> bool {
        match self.suppress_until {
            Some(until) if now <= until => {
                debug!(
                    "Suppressing push-to-talk press for '{}' after ignored processing press",
                    binding_id
                );
                true
            }
            Some(_) => {
                self.suppress_until = None;
                false
            }
            None => false,
        }
    }
}

/// Serialises all transcription lifecycle events through a single thread
/// to eliminate race conditions between keyboard shortcuts, signals, and
/// the async transcribe-paste pipeline.
pub struct TranscriptionCoordinator {
    app: AppHandle,
    tx: Mutex<Sender<Command>>,
}

pub fn is_transcribe_binding(id: &str) -> bool {
    id == "transcribe" || id == "transcribe_full_system_audio" || id == "edit_mode"
}

pub fn transcribe_binding_push_to_talk(id: &str, push_to_talk: bool) -> bool {
    push_to_talk && matches!(id, "transcribe" | "edit_mode")
}

pub fn transcription_session_is_active(
    audio_recording_active: bool,
    full_system_active: bool,
) -> bool {
    audio_recording_active || full_system_active
}

impl TranscriptionCoordinator {
    pub fn new(app: AppHandle) -> Self {
        let tx = Self::spawn_worker(app.clone());

        Self {
            app,
            tx: Mutex::new(tx),
        }
    }

    fn spawn_worker(app: AppHandle) -> Sender<Command> {
        let (tx, rx) = mpsc::channel();

        thread::spawn(move || {
            Self::run_worker(app, rx);
        });

        tx
    }

    fn run_worker(app: AppHandle, rx: Receiver<Command>) {
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let mut stage = Stage::Idle;
            let mut last_press: Option<(String, Instant)> = None;
            let mut processing_started_at: Option<Instant> = None;
            let mut push_to_talk_suppression = PushToTalkSuppression::default();

            while let Ok(cmd) = rx.recv() {
                match cmd {
                    Command::Input {
                        binding_id,
                        hotkey_string,
                        is_pressed,
                        push_to_talk,
                        received_at,
                        fn_press,
                        observed_fn_hold,
                    } => {
                        warn!(
                            "[ask-hotkey] coordinator_input binding={} pressed={} push_to_talk={} stage={}",
                            binding_id,
                            is_pressed,
                            push_to_talk,
                            stage_label(&stage)
                        );
                        // Debounce rapid-fire press events (key repeat / double-tap).
                        // Releases always pass through for push-to-talk.
                        if is_pressed {
                            if should_debounce_press(&last_press, &binding_id, received_at) {
                                debug!("Debounced press for '{binding_id}'");
                                continue;
                            }
                            last_press = Some((binding_id.clone(), received_at));

                            if processing_watchdog_can_reset(&stage)
                                && processing_started_at
                                    .map(|started| started.elapsed() > PROCESSING_WATCHDOG)
                                    .unwrap_or(false)
                            {
                                warn!(
                                    "Processing watchdog exceeded {:?}; resetting coordinator to idle",
                                    PROCESSING_WATCHDOG
                                );
                                stage = Stage::Idle;
                                processing_started_at = None;
                                sync_cancel_shortcut(&app, &stage);
                            }
                        }

                        let push_to_talk =
                            transcribe_binding_push_to_talk(&binding_id, push_to_talk);
                        let observed_fn_hold =
                            observed_fn_hold.filter(|_| push_to_talk && !is_pressed);

                        if handle_meeting_quick_dictation_input(
                            &app,
                            &mut stage,
                            &binding_id,
                            &hotkey_string,
                            push_to_talk,
                            is_pressed,
                            observed_fn_hold,
                        ) {
                            continue;
                        }

                        if push_to_talk {
                            if is_pressed && matches!(stage, Stage::Idle) {
                                if push_to_talk_suppression
                                    .suppresses_press(&binding_id, Instant::now())
                                {
                                    continue;
                                }
                                start(
                                    &app,
                                    &mut stage,
                                    &binding_id,
                                    &hotkey_string,
                                    push_to_talk,
                                    fn_press,
                                );
                            } else if is_pressed
                                && can_start_dictation_while_legacy_meeting_processing(
                                    &stage,
                                    &binding_id,
                                )
                            {
                                if push_to_talk_suppression
                                    .suppresses_press(&binding_id, Instant::now())
                                {
                                    continue;
                                }
                                start_legacy_meeting_processing_dictation(
                                    &app,
                                    &mut stage,
                                    &binding_id,
                                    &hotkey_string,
                                    push_to_talk,
                                );
                            } else if is_pressed
                                && matches!(&stage, Stage::Recording(operation)
                                    if operation.binding_id == binding_id)
                            {
                                warn!(
                                    "Received push-to-talk press while already recording '{}'; treating as stop",
                                    binding_id
                                );
                                stop(&app, &mut stage, &binding_id, &hotkey_string, None);
                                processing_started_at = Some(Instant::now());
                            } else if is_pressed
                                && matches!(&stage, Stage::Recording(operation)
                                    if binding_id == "edit_mode"
                                        && operation.binding_id == "transcribe")
                            {
                                let Stage::Recording(operation) = &stage else {
                                    unreachable!();
                                };
                                let from_binding_id = operation.binding_id.clone();
                                let operation_id = operation.id;
                                if promote_active_transcription_to_edit_mode(
                                    &app,
                                    &from_binding_id,
                                    &binding_id,
                                    operation_id,
                                ) {
                                    info!(
                                        "Promoted push-to-talk recording from '{}' to '{}'",
                                        from_binding_id, binding_id
                                    );
                                    stage = Stage::Recording(Operation {
                                        binding_id: binding_id.clone(),
                                        id: operation_id,
                                        push_to_talk_shortcut: None,
                                    });
                                } else {
                                    warn!(
                                        "[ask-hotkey] promotion_failed from={} to={} stage={}",
                                        from_binding_id,
                                        binding_id,
                                        stage_label(&stage)
                                    );
                                }
                            } else if !is_pressed
                                && matches!(&stage, Stage::Recording(operation)
                                    if operation.binding_id == binding_id)
                            {
                                if release_predates_recording_start(&app, &binding_id, received_at)
                                {
                                    cancel_stale_push_to_talk_recording(
                                        &app,
                                        &mut stage,
                                        &binding_id,
                                    );
                                    processing_started_at = None;
                                } else {
                                    stop(
                                        &app,
                                        &mut stage,
                                        &binding_id,
                                        &hotkey_string,
                                        observed_fn_hold,
                                    );
                                    processing_started_at = Some(Instant::now());
                                }
                            } else if is_pressed && matches!(stage, Stage::Processing(_)) {
                                debug!(
                                    "Ignoring push-to-talk press for '{}' while transcription is processing",
                                    binding_id
                                );
                                push_to_talk_suppression.note_ignored_processing_press(&binding_id);
                            } else if !is_pressed
                                && (matches!(stage, Stage::Idle)
                                    || matches!(stage, Stage::Processing(_)))
                            {
                                if push_to_talk_suppression.consume_release_after_ignored_press(
                                    &binding_id,
                                    Instant::now(),
                                ) {
                                    debug!(
                                        "Consumed push-to-talk release for '{}' after ignored processing press",
                                        binding_id
                                    );
                                }
                            }
                        } else if is_pressed {
                            match &stage {
                                Stage::Idle => {
                                    start(
                                        &app,
                                        &mut stage,
                                        &binding_id,
                                        &hotkey_string,
                                        push_to_talk,
                                        None,
                                    );
                                }
                                _ if can_start_dictation_while_legacy_meeting_processing(
                                    &stage,
                                    &binding_id,
                                ) =>
                                {
                                    start_legacy_meeting_processing_dictation(
                                        &app,
                                        &mut stage,
                                        &binding_id,
                                        &hotkey_string,
                                        push_to_talk,
                                    );
                                }
                                Stage::Recording(operation)
                                    if operation.binding_id == binding_id =>
                                {
                                    stop(&app, &mut stage, &binding_id, &hotkey_string, None);
                                    processing_started_at = Some(Instant::now());
                                }
                                _ if is_repeated_meeting_input(&stage, &binding_id) => {
                                    debug!(
                                        "Ignoring repeated meeting shortcut '{}'; use the Stop button",
                                        binding_id
                                    );
                                }
                                _ => debug!("Ignoring press for '{binding_id}': pipeline busy"),
                            }
                        }
                    }
                    Command::StartMeeting { display_id, reply } => {
                        let result = start_meeting(&app, &mut stage, display_id);
                        let _ = reply.send(result);
                    }
                    Command::StopMeeting => {
                        handle_meeting_stop(&app, &mut stage);
                        sync_cancel_shortcut(&app, &stage);
                        if matches!(stage, Stage::MeetingStopping { .. }) {
                            processing_started_at = Some(Instant::now());
                        }
                    }
                    Command::UserCancel => {
                        handle_user_cancel(&app, &mut stage);
                        sync_cancel_shortcut(&app, &stage);
                        if matches!(stage, Stage::Idle) {
                            processing_started_at = None;
                            last_press = None;
                        }
                    }
                    Command::CancelFinished => {
                        let effects = apply_control_command(&mut stage, &Command::CancelFinished);
                        execute_control_effects(&app, effects);
                        sync_cancel_shortcut(&app, &stage);
                        if matches!(stage, Stage::Idle) {
                            processing_started_at = None;
                            last_press = None;
                        }
                    }
                    Command::ProcessingFinished {
                        binding_id,
                        operation_id,
                    } => {
                        let command = Command::ProcessingFinished {
                            binding_id,
                            operation_id,
                        };
                        let effects = apply_control_command(&mut stage, &command);
                        execute_control_effects(&app, effects);
                        sync_cancel_shortcut(&app, &stage);
                        if matches!(stage, Stage::Idle) {
                            processing_started_at = None;
                        }
                    }
                }
            }
            debug!("Transcription coordinator exited");
        }));
        if let Err(e) = result {
            error!("Transcription coordinator panicked: {e:?}");
        }
    }

    fn send_with_recovery(&self, command: Command) {
        let mut sender = self.tx.lock().unwrap();
        let Err(mpsc::SendError(retry_command)) = sender.send(command) else {
            return;
        };

        warn!("Transcription coordinator channel closed; restarting worker");
        *sender = Self::spawn_worker(self.app.clone());

        if sender.send(retry_command).is_err() {
            warn!("Transcription coordinator restart failed");
        }
    }

    /// Send a keyboard/signal input event for a transcribe binding.
    /// For signal-based toggles, use `is_pressed: true` and `push_to_talk: false`.
    pub fn send_input(
        &self,
        binding_id: &str,
        hotkey_string: &str,
        is_pressed: bool,
        push_to_talk: bool,
        observed_fn_hold: Option<Duration>,
    ) {
        self.send_input_with_fn_press(
            binding_id,
            hotkey_string,
            is_pressed,
            push_to_talk,
            observed_fn_hold,
            None,
        );
    }

    pub(crate) fn send_input_with_fn_press(
        &self,
        binding_id: &str,
        hotkey_string: &str,
        is_pressed: bool,
        push_to_talk: bool,
        observed_fn_hold: Option<Duration>,
        fn_press: Option<FnPress>,
    ) {
        self.send_with_recovery(Command::Input {
            binding_id: binding_id.to_string(),
            hotkey_string: hotkey_string.to_string(),
            is_pressed,
            push_to_talk,
            received_at: Instant::now(),
            fn_press,
            observed_fn_hold,
        });
    }

    pub async fn request_meeting_start(&self, display_id: Option<u32>) -> Result<(), String> {
        let (reply, result) = tokio::sync::oneshot::channel();
        self.send_with_recovery(Command::StartMeeting { display_id, reply });
        result
            .await
            .map_err(|_| "Could not start the meeting.".to_string())?
    }

    pub fn request_meeting_stop(&self) {
        self.send_with_recovery(Command::StopMeeting);
    }

    pub fn request_user_cancel(&self) {
        self.send_with_recovery(Command::UserCancel);
    }

    pub fn notify_cancel_finished(&self) {
        self.send_with_recovery(Command::CancelFinished);
    }

    pub fn notify_processing_finished(&self, binding_id: &str, operation_id: OperationId) {
        self.send_with_recovery(Command::ProcessingFinished {
            binding_id: binding_id.to_string(),
            operation_id,
        });
    }
}

fn start_meeting(
    app: &AppHandle,
    stage: &mut Stage,
    display_id: Option<u32>,
) -> Result<(), String> {
    if !matches!(stage, Stage::Idle) {
        return Err("A recording or transcription is already in progress.".into());
    }
    let binding_id = "transcribe_full_system_audio";
    crate::actions::FullSystemTranscribeAction::start_recording(app, binding_id, display_id)?;
    if !app
        .state::<Arc<FullSystemAudioSessionManager>>()
        .is_active()
    {
        return Err("Could not start the meeting.".into());
    }
    *stage = recording_meeting(Operation::new(binding_id, "Home Start", false));
    Ok(())
}

fn recording_meeting(meeting: Operation) -> Stage {
    crate::actions::bind_meeting_operation(&meeting.binding_id, meeting.id);
    Stage::MeetingRecording {
        meeting,
        quick_dictation: None,
    }
}

fn handle_meeting_stop(app: &AppHandle, stage: &mut Stage) {
    let effects = apply_control_command(stage, &Command::StopMeeting);
    execute_control_effects(app, effects);
}

fn apply_control_command(stage: &mut Stage, command: &Command) -> Vec<ControlEffect> {
    let stopping = match stage {
        Stage::MeetingStopping { meeting, .. } => Some(meeting.id),
        _ => None,
    };
    let mut effects = match command {
        Command::StopMeeting => apply_meeting_stop_command(stage),
        Command::UserCancel => apply_user_cancel_command(stage),
        Command::CancelFinished => {
            if matches!(stage, Stage::Recording(_))
                || matches!(
                    stage,
                    Stage::Processing(operation)
                        if operation.binding_id != "transcribe_full_system_audio"
                )
            {
                *stage = Stage::Idle;
            }
            Vec::new()
        }
        Command::ProcessingFinished {
            binding_id,
            operation_id,
        } => {
            let mut effects = vec![ControlEffect::ClearQuickUi(*operation_id)];
            if let ProcessingFinishedAction::DispatchMeetingStop(meeting) =
                finish_processing_stage(stage, binding_id, *operation_id)
            {
                effects.push(ControlEffect::DispatchMeetingStop(meeting));
            }
            effects.push(ControlEffect::ReleaseDictationOperation(*operation_id));
            effects
        }
        Command::Input { .. } | Command::StartMeeting { .. } => Vec::new(),
    };
    // Speech and a nested dictation may finish in either order. Only the
    // transition back to Idle permits another Start, regardless of History.
    if let (Some(operation_id), Stage::Idle) = (stopping, stage) {
        effects.push(ControlEffect::ReleaseMeeting(operation_id));
    }
    effects
}

fn apply_meeting_stop_command(stage: &mut Stage) -> Vec<ControlEffect> {
    let action = meeting_stop_action(stage);
    let Stage::MeetingRecording {
        meeting,
        quick_dictation,
    } = stage
    else {
        debug!(
            "Ignoring duplicate meeting Stop while stage={}",
            stage_label(stage)
        );
        return Vec::new();
    };
    let meeting = meeting.clone();

    match action {
        MeetingStopAction::StopMeeting => {
            transition_to_meeting_stopping(stage, &meeting, None);
            vec![ControlEffect::DispatchMeetingStop(meeting)]
        }
        MeetingStopAction::StopQuickThenMeeting => {
            let quick = match quick_dictation.as_ref() {
                Some(QuickDictationStage::Recording(operation)) => operation.clone(),
                _ => return Vec::new(),
            };
            defer_meeting_stop_until_quick_finishes(stage, meeting.clone(), quick.clone());
            vec![
                ControlEffect::EndMeetingCapture(meeting),
                ControlEffect::StopTrackedDictation(quick),
            ]
        }
        MeetingStopAction::StopMeetingAndWaitForQuick => {
            let quick = match quick_dictation.as_ref() {
                Some(QuickDictationStage::Processing(operation)) => operation.clone(),
                _ => return Vec::new(),
            };
            defer_meeting_stop_until_quick_finishes(stage, meeting.clone(), quick);
            vec![ControlEffect::EndMeetingCapture(meeting)]
        }
        MeetingStopAction::Ignore => Vec::new(),
    }
}

fn defer_meeting_stop_until_quick_finishes(
    stage: &mut Stage,
    meeting: Operation,
    quick_processing: Operation,
) {
    *stage = Stage::MeetingStopPendingQuick {
        meeting,
        quick_processing,
    };
}

fn begin_meeting_stop_after_pending_quick_cancel(
    stage: &mut Stage,
) -> Option<(Operation, Operation)> {
    let Stage::MeetingStopPendingQuick {
        meeting,
        quick_processing,
    } = stage
    else {
        return None;
    };
    let meeting = meeting.clone();
    let quick_processing = quick_processing.clone();
    *stage = Stage::MeetingStopping {
        meeting: meeting.clone(),
        dictation: Some(QuickDictationStage::Processing(quick_processing.clone())),
        meeting_finished: false,
    };
    Some((meeting, quick_processing))
}

fn begin_quick_processing_cancel(stage: &mut Stage) -> Option<Operation> {
    let Stage::MeetingRecording {
        quick_dictation: Some(QuickDictationStage::Processing(operation)),
        ..
    } = stage
    else {
        return None;
    };
    let operation = operation.clone();
    if let Stage::MeetingRecording {
        quick_dictation, ..
    } = stage
    {
        *quick_dictation = None;
    }
    Some(operation)
}

fn handle_user_cancel(app: &AppHandle, stage: &mut Stage) {
    let effects = apply_control_command(stage, &Command::UserCancel);
    execute_control_effects(app, effects);
}

fn apply_user_cancel_command(stage: &mut Stage) -> Vec<ControlEffect> {
    match user_cancel_action(stage) {
        UserCancelAction::CancelStandalone => {
            let effect = match stage {
                Stage::Recording(operation) => {
                    ControlEffect::CancelStandaloneRecording(operation.id)
                }
                Stage::Processing(operation) => {
                    ControlEffect::CancelStandaloneProcessing(operation.id)
                }
                _ => unreachable!("standalone cancellation requires an active operation"),
            };
            *stage = Stage::Idle;
            vec![effect]
        }
        UserCancelAction::CancelQuickRecording => {
            let Stage::MeetingRecording {
                meeting,
                quick_dictation: Some(QuickDictationStage::Recording(quick)),
            } = stage
            else {
                return Vec::new();
            };
            let meeting = meeting.clone();
            let quick = quick.clone();
            *stage = Stage::MeetingRecording {
                meeting: meeting.clone(),
                quick_dictation: None,
            };
            vec![ControlEffect::CancelQuickRecording { meeting, quick }]
        }
        UserCancelAction::CancelQuickProcessing => {
            let Some(operation) = begin_quick_processing_cancel(stage) else {
                return Vec::new();
            };
            vec![ControlEffect::CancelQuickProcessing(operation)]
        }
        UserCancelAction::CancelPendingQuickProcessing => {
            let Some((meeting, quick_processing)) =
                begin_meeting_stop_after_pending_quick_cancel(stage)
            else {
                return Vec::new();
            };
            vec![
                ControlEffect::CancelQuickProcessing(quick_processing),
                ControlEffect::DispatchMeetingStop(meeting),
            ]
        }
        UserCancelAction::CancelStoppingDictationRecording => {
            let Stage::MeetingStopping {
                meeting,
                dictation: Some(QuickDictationStage::Recording(dictation)),
                meeting_finished,
            } = stage
            else {
                return Vec::new();
            };
            let meeting = meeting.clone();
            let dictation = dictation.clone();
            let meeting_finished = *meeting_finished;
            *stage = if meeting_finished {
                Stage::Idle
            } else {
                Stage::MeetingStopping {
                    meeting,
                    dictation: None,
                    meeting_finished: false,
                }
            };
            vec![ControlEffect::CancelStoppingDictationRecording(dictation)]
        }
        UserCancelAction::CancelStoppingDictationProcessing => {
            let Stage::MeetingStopping {
                meeting,
                dictation: Some(QuickDictationStage::Processing(dictation)),
                meeting_finished,
            } = stage
            else {
                return Vec::new();
            };
            let meeting = meeting.clone();
            let dictation = dictation.clone();
            let meeting_finished = *meeting_finished;
            *stage = if meeting_finished {
                Stage::Idle
            } else {
                Stage::MeetingStopping {
                    meeting,
                    dictation: None,
                    meeting_finished: false,
                }
            };
            vec![ControlEffect::CancelStoppingDictationProcessing(dictation)]
        }
        UserCancelAction::Ignore => {
            vec![ControlEffect::IgnoreCancel]
        }
    }
}

fn execute_control_effects(app: &AppHandle, effects: Vec<ControlEffect>) {
    for effect in effects {
        match effect {
            ControlEffect::EndMeetingCapture(meeting) => {
                crate::actions::end_meeting_capture(&meeting.binding_id, meeting.id);
            }
            ControlEffect::DispatchMeetingStop(meeting) => {
                let stop_time = Instant::now();
                info!(
                    "[latency] coordinator stop begin binding={}",
                    meeting.binding_id
                );
                dispatch_meeting_stop(app, &meeting);
                info!(
                    "[latency] coordinator meeting stop dispatched binding={} elapsed_ms={}",
                    meeting.binding_id,
                    stop_time.elapsed().as_millis()
                );
            }
            ControlEffect::StopTrackedDictation(operation) => {
                let Some(action) = ACTION_MAP.get(&operation.binding_id) else {
                    warn!("No action in ACTION_MAP for '{}'", operation.binding_id);
                    continue;
                };
                action.stop(
                    app,
                    &operation.binding_id,
                    "Meeting Stop",
                    operation.id,
                    None,
                );
            }
            ControlEffect::CancelStandaloneRecording(operation_id) => {
                crate::scribe_live::cancel(operation_id);
                utils::cancel_non_meeting_operation(app);
            }
            ControlEffect::CancelStandaloneProcessing(operation_id) => {
                if crate::actions::cancel_dictation_operation(operation_id) {
                    crate::actions::cancel_ask_selection_operation(app, operation_id);
                    utils::cancel_non_meeting_operation(app);
                } else {
                    debug!("Ignoring cancellation after dictation operation committed");
                }
            }
            ControlEffect::CancelQuickRecording { meeting, quick } => {
                crate::actions::cancel_meeting_quick_dictation_recording(
                    app,
                    &quick.binding_id,
                    &meeting.binding_id,
                    quick.id,
                );
            }
            ControlEffect::CancelQuickProcessing(operation) => {
                crate::actions::cancel_meeting_quick_dictation_operation(app, operation.id);
            }
            ControlEffect::CancelStoppingDictationRecording(operation) => {
                crate::actions::cancel_standalone_dictation_recording_operation(
                    app,
                    &operation.binding_id,
                    operation.id,
                );
            }
            ControlEffect::CancelStoppingDictationProcessing(operation) => {
                crate::actions::cancel_standalone_dictation_processing_operation(app, operation.id);
            }
            ControlEffect::ClearQuickUi(operation_id) => {
                crate::actions::clear_active_quick_dictation_ui_operation(operation_id);
            }
            ControlEffect::ReleaseDictationOperation(operation_id) => {
                crate::actions::release_dictation_operation(operation_id);
            }
            ControlEffect::ReleaseMeeting(operation_id) => {
                if let Err(error) = app.emit("meeting-released", operation_id) {
                    warn!("Could not announce meeting release: {error}");
                }
            }
            ControlEffect::IgnoreCancel => {
                shortcut::unregister_cancel_shortcut(app);
                debug!("Ignoring Escape while meeting-owned work remains active");
            }
        }
    }
}

fn start(
    app: &AppHandle,
    stage: &mut Stage,
    binding_id: &str,
    hotkey_string: &str,
    push_to_talk: bool,
    fn_press: Option<FnPress>,
) {
    let start_time = Instant::now();
    let operation = Operation::new(binding_id, hotkey_string, push_to_talk);

    let Some(action) = ACTION_MAP.get(binding_id) else {
        warn!("No action in ACTION_MAP for '{binding_id}'");
        return;
    };
    let plain_fn = hotkey_string
        .parse::<handy_keys::Hotkey>()
        .is_ok_and(|hotkey| hotkey.key.is_none() && hotkey.modifiers == handy_keys::Modifiers::FN);
    let gate = if push_to_talk && plain_fn {
        LiveGate::Fn(fn_press)
    } else {
        LiveGate::Open
    };
    action.start_with_operation(app, binding_id, hotkey_string, operation.id, Some(gate));
    let audio_recording_active = app
        .try_state::<Arc<AudioRecordingManager>>()
        .map_or(false, |a| a.is_recording());
    let full_system_active = app
        .try_state::<Arc<FullSystemAudioSessionManager>>()
        .map_or(false, |a| a.is_active());

    if transcription_session_is_active(audio_recording_active, full_system_active) {
        *stage = if binding_id == "transcribe_full_system_audio" && full_system_active {
            recording_meeting(operation)
        } else {
            Stage::Recording(operation)
        };
        info!(
            "[latency] coordinator start active binding={} elapsed_ms={}",
            binding_id,
            start_time.elapsed().as_millis()
        );
    } else {
        debug!("Start for '{binding_id}' did not begin recording; staying idle");
        if start_time.elapsed() >= SLOW_START_LOG_THRESHOLD {
            warn!(
                "[latency] coordinator slow inactive start binding={} elapsed_ms={}",
                binding_id,
                start_time.elapsed().as_millis()
            );
        }
    }
}

fn transition_legacy_meeting_processing_to_dictation(
    stage: &mut Stage,
    dictation: Operation,
) -> bool {
    let Stage::Processing(meeting) = stage else {
        return false;
    };
    if meeting.binding_id != "transcribe_full_system_audio" {
        return false;
    }

    *stage = Stage::MeetingStopping {
        meeting: meeting.clone(),
        dictation: Some(QuickDictationStage::Recording(dictation)),
        meeting_finished: false,
    };
    true
}

fn start_legacy_meeting_processing_dictation(
    app: &AppHandle,
    stage: &mut Stage,
    binding_id: &str,
    hotkey_string: &str,
    push_to_talk: bool,
) {
    let operation = Operation::new(binding_id, hotkey_string, push_to_talk);
    let Some(action) = ACTION_MAP.get(binding_id) else {
        warn!("No action in ACTION_MAP for '{binding_id}'");
        return;
    };
    action.start_with_operation(app, binding_id, hotkey_string, operation.id, None);

    let audio_recording_active = app
        .try_state::<Arc<AudioRecordingManager>>()
        .and_then(|manager| manager.current_recording_started_at(binding_id))
        .is_some();

    if audio_recording_active {
        if transition_legacy_meeting_processing_to_dictation(stage, operation) {
            info!("Started dictation while legacy meeting finalization remains active");
        }
    } else {
        warn!("Dictation did not start while legacy meeting finalization remains active");
    }
}

fn handle_meeting_quick_dictation_input(
    app: &AppHandle,
    stage: &mut Stage,
    binding_id: &str,
    hotkey_string: &str,
    push_to_talk: bool,
    is_pressed: bool,
    observed_fn_hold: Option<Duration>,
) -> bool {
    if binding_id != "transcribe" {
        return false;
    }

    match stage {
        Stage::MeetingRecording {
            meeting,
            quick_dictation,
        } => handle_recording_meeting_dictation_input(
            app,
            meeting,
            quick_dictation,
            binding_id,
            hotkey_string,
            push_to_talk,
            is_pressed,
            observed_fn_hold,
        ),
        Stage::MeetingStopping {
            dictation,
            meeting_finished: _,
            meeting: _,
        } => handle_stopping_meeting_dictation_input(
            app,
            dictation,
            binding_id,
            hotkey_string,
            push_to_talk,
            is_pressed,
            observed_fn_hold,
        ),
        _ => false,
    }
}

fn handle_recording_meeting_dictation_input(
    app: &AppHandle,
    meeting: &Operation,
    quick_dictation: &mut Option<QuickDictationStage>,
    binding_id: &str,
    hotkey_string: &str,
    push_to_talk: bool,
    is_pressed: bool,
    observed_fn_hold: Option<Duration>,
) -> bool {
    match quick_dictation_input_action(binding_id, push_to_talk, is_pressed, quick_dictation) {
        Some(QuickDictationInputAction::Start) => {
            start_meeting_quick_dictation(
                app,
                &meeting.binding_id,
                quick_dictation,
                binding_id,
                hotkey_string,
                push_to_talk,
            );
            true
        }
        Some(QuickDictationInputAction::Stop) => {
            let Some(QuickDictationStage::Recording(operation)) = quick_dictation.as_ref() else {
                return true;
            };
            let operation = operation.clone();
            stop_tracked_dictation(
                app,
                quick_dictation,
                &operation,
                hotkey_string,
                observed_fn_hold,
            );
            true
        }
        Some(QuickDictationInputAction::Ignore) => {
            debug!("Ignoring quick dictation press while meeting quick dictation is active");
            true
        }
        None => false,
    }
}

fn handle_stopping_meeting_dictation_input(
    app: &AppHandle,
    dictation: &mut Option<QuickDictationStage>,
    binding_id: &str,
    hotkey_string: &str,
    push_to_talk: bool,
    is_pressed: bool,
    observed_fn_hold: Option<Duration>,
) -> bool {
    match quick_dictation_input_action(binding_id, push_to_talk, is_pressed, dictation) {
        Some(QuickDictationInputAction::Start) => {
            start_stopping_meeting_dictation(
                app,
                dictation,
                binding_id,
                hotkey_string,
                push_to_talk,
            );
            true
        }
        Some(QuickDictationInputAction::Stop) => {
            let Some(QuickDictationStage::Recording(operation)) = dictation.as_ref() else {
                return true;
            };
            let operation = operation.clone();
            stop_tracked_dictation(app, dictation, &operation, hotkey_string, observed_fn_hold);
            true
        }
        Some(QuickDictationInputAction::Ignore) => {
            debug!("Ignoring dictation press while meeting finalization dictation is active");
            true
        }
        None => false,
    }
}

fn quick_dictation_input_action(
    binding_id: &str,
    push_to_talk: bool,
    is_pressed: bool,
    quick_dictation: &Option<QuickDictationStage>,
) -> Option<QuickDictationInputAction> {
    if binding_id != "transcribe" {
        return None;
    }

    match (push_to_talk, is_pressed, quick_dictation) {
        (true, true, None) => Some(QuickDictationInputAction::Start),
        (true, false, Some(QuickDictationStage::Recording(active)))
            if active.binding_id == binding_id =>
        {
            Some(QuickDictationInputAction::Stop)
        }
        (true, _, _) => Some(QuickDictationInputAction::Ignore),
        (false, true, None) => Some(QuickDictationInputAction::Start),
        (false, true, Some(QuickDictationStage::Recording(active)))
            if active.binding_id == binding_id =>
        {
            Some(QuickDictationInputAction::Stop)
        }
        (false, _, _) => Some(QuickDictationInputAction::Ignore),
    }
}

fn start_meeting_quick_dictation(
    app: &AppHandle,
    meeting_binding_id: &str,
    quick_dictation: &mut Option<QuickDictationStage>,
    binding_id: &str,
    hotkey_string: &str,
    push_to_talk: bool,
) {
    let operation = Operation::new(binding_id, hotkey_string, push_to_talk);
    let Some(action) = ACTION_MAP.get(binding_id) else {
        warn!("No action in ACTION_MAP for '{binding_id}'");
        return;
    };
    crate::actions::set_active_quick_dictation_ui_operation(operation.id);
    action.start_with_operation(app, binding_id, hotkey_string, operation.id, None);

    let audio_recording_active = app
        .try_state::<Arc<AudioRecordingManager>>()
        .and_then(|a| a.current_recording_started_at(binding_id))
        .is_some();

    if audio_recording_active {
        *quick_dictation = Some(QuickDictationStage::Recording(operation));
        info!(
            "Started quick dictation '{}' while meeting '{}' remains active",
            binding_id, meeting_binding_id
        );
    } else {
        crate::actions::clear_active_quick_dictation_ui_operation(operation.id);
        warn!(
            "Quick dictation '{}' did not start while meeting '{}' remains active",
            binding_id, meeting_binding_id
        );
    }
}

fn start_stopping_meeting_dictation(
    app: &AppHandle,
    dictation: &mut Option<QuickDictationStage>,
    binding_id: &str,
    hotkey_string: &str,
    push_to_talk: bool,
) {
    let operation = Operation::new(binding_id, hotkey_string, push_to_talk);
    let Some(action) = ACTION_MAP.get(binding_id) else {
        warn!("No action in ACTION_MAP for '{binding_id}'");
        return;
    };
    action.start_with_operation(app, binding_id, hotkey_string, operation.id, None);

    let audio_recording_active = app
        .try_state::<Arc<AudioRecordingManager>>()
        .and_then(|manager| manager.current_recording_started_at(binding_id))
        .is_some();

    if audio_recording_active {
        *dictation = Some(QuickDictationStage::Recording(operation));
        info!("Started dictation while meeting finalization remains active");
    } else {
        warn!("Dictation did not start while meeting finalization remains active");
    }
}

fn stop_tracked_dictation(
    app: &AppHandle,
    quick_dictation: &mut Option<QuickDictationStage>,
    operation: &Operation,
    hotkey_string: &str,
    observed_fn_hold: Option<Duration>,
) {
    let binding_id = &operation.binding_id;
    let Some(action) = ACTION_MAP.get(binding_id) else {
        warn!("No action in ACTION_MAP for '{binding_id}'");
        return;
    };
    if operation.matches_push_to_talk_release(hotkey_string) {
        crate::overlay::release_dictation_overlay(app);
    }
    action.stop(
        app,
        binding_id,
        hotkey_string,
        operation.id,
        operation.fn_hold_on_release(hotkey_string, observed_fn_hold),
    );
    *quick_dictation = Some(QuickDictationStage::Processing(operation.clone()));
    info!(
        "Stopped quick dictation '{}' while meeting remains active",
        binding_id
    );
}

fn transition_to_meeting_stopping(
    stage: &mut Stage,
    meeting: &Operation,
    quick_processing: Option<Operation>,
) {
    *stage = Stage::MeetingStopping {
        meeting: meeting.clone(),
        dictation: quick_processing.map(QuickDictationStage::Processing),
        meeting_finished: false,
    };
}

#[cfg(test)]
pub(crate) struct MeetingControlTestDriver {
    stage: Stage,
}

#[cfg(test)]
impl MeetingControlTestDriver {
    pub(crate) fn with_processing_quick(meeting_id: OperationId, quick_id: OperationId) -> Self {
        Self {
            stage: Stage::MeetingRecording {
                meeting: Operation::with_id("transcribe_full_system_audio", meeting_id),
                quick_dictation: Some(QuickDictationStage::Processing(Operation::with_id(
                    "transcribe",
                    quick_id,
                ))),
            },
        }
    }

    pub(crate) fn request_user_cancel(&mut self) -> OperationId {
        let effects = apply_control_command(&mut self.stage, &Command::UserCancel);
        let [ControlEffect::CancelQuickProcessing(operation)] = effects.as_slice() else {
            panic!("production cancel command should target only the nested quick operation");
        };
        operation.id
    }

    pub(crate) fn request_meeting_stop(&mut self) -> OperationId {
        let effects = apply_control_command(&mut self.stage, &Command::StopMeeting);
        let [ControlEffect::DispatchMeetingStop(meeting)] = effects.as_slice() else {
            panic!("production Stop command should dispatch one meeting finalization");
        };
        meeting.id
    }

    pub(crate) fn notify_stale_quick_finished(&mut self, quick_id: OperationId) {
        let stage_before = self.stage.clone();
        let effects = apply_control_command(
            &mut self.stage,
            &Command::ProcessingFinished {
                binding_id: "transcribe".to_string(),
                operation_id: quick_id,
            },
        );
        assert_eq!(
            effects,
            vec![
                ControlEffect::ClearQuickUi(quick_id),
                ControlEffect::ReleaseDictationOperation(quick_id),
            ]
        );
        assert_eq!(self.stage, stage_before);
    }

    pub(crate) fn assert_duplicate_stop_is_ignored(&mut self) {
        assert!(apply_control_command(&mut self.stage, &Command::StopMeeting).is_empty());
    }

    pub(crate) fn notify_meeting_finished(&mut self, meeting_id: OperationId) {
        let effects = apply_control_command(
            &mut self.stage,
            &Command::ProcessingFinished {
                binding_id: "transcribe_full_system_audio".to_string(),
                operation_id: meeting_id,
            },
        );
        assert_eq!(
            effects,
            vec![
                ControlEffect::ClearQuickUi(meeting_id),
                ControlEffect::ReleaseDictationOperation(meeting_id),
                ControlEffect::ReleaseMeeting(meeting_id),
            ]
        );
        assert_eq!(self.stage, Stage::Idle);
    }
}

fn dispatch_meeting_stop(app: &AppHandle, meeting: &Operation) {
    let Some(action) = ACTION_MAP.get(&meeting.binding_id) else {
        warn!("No action in ACTION_MAP for '{}'", meeting.binding_id);
        return;
    };
    action.stop(app, &meeting.binding_id, "Home Stop", meeting.id, None);
}

fn finish_processing_stage(
    stage: &mut Stage,
    binding_id: &str,
    operation_id: OperationId,
) -> ProcessingFinishedAction {
    match stage {
        Stage::MeetingRecording {
            meeting,
            quick_dictation: Some(QuickDictationStage::Processing(active)),
        } if active.matches(binding_id, operation_id) => {
            *stage = Stage::MeetingRecording {
                meeting: meeting.clone(),
                quick_dictation: None,
            };
            ProcessingFinishedAction::None
        }
        Stage::Processing(active) if active.matches(binding_id, operation_id) => {
            *stage = Stage::Idle;
            ProcessingFinishedAction::None
        }
        Stage::MeetingStopPendingQuick {
            meeting,
            quick_processing,
        } if quick_processing.matches(binding_id, operation_id) => {
            let meeting = meeting.clone();
            *stage = Stage::MeetingStopping {
                meeting: meeting.clone(),
                dictation: None,
                meeting_finished: false,
            };
            ProcessingFinishedAction::DispatchMeetingStop(meeting)
        }
        Stage::MeetingStopping {
            meeting,
            dictation,
            meeting_finished,
        } if meeting.matches(binding_id, operation_id) => {
            if dictation.is_none() {
                *stage = Stage::Idle;
            } else {
                *stage = Stage::MeetingStopping {
                    meeting: meeting.clone(),
                    dictation: dictation.clone(),
                    meeting_finished: true,
                };
            }
            ProcessingFinishedAction::None
        }
        Stage::MeetingStopping {
            meeting,
            dictation: Some(QuickDictationStage::Processing(active)),
            meeting_finished,
        } if active.matches(binding_id, operation_id) => {
            if *meeting_finished {
                *stage = Stage::Idle;
            } else {
                *stage = Stage::MeetingStopping {
                    meeting: meeting.clone(),
                    dictation: None,
                    meeting_finished: false,
                };
            }
            ProcessingFinishedAction::None
        }
        _ => ProcessingFinishedAction::None,
    }
}

fn release_predates_recording_start(
    app: &AppHandle,
    binding_id: &str,
    release_received_at: Instant,
) -> bool {
    release_received_before_recording_started(
        release_received_at,
        app.try_state::<Arc<AudioRecordingManager>>()
            .and_then(|manager| manager.current_recording_started_at(binding_id)),
    )
}

fn release_received_before_recording_started(
    release_received_at: Instant,
    recording_started_at: Option<Instant>,
) -> bool {
    recording_started_at
        .map(|started_at| release_received_at < started_at)
        .unwrap_or(false)
}

fn should_debounce_press(
    last_press: &Option<(String, Instant)>,
    binding_id: &str,
    received_at: Instant,
) -> bool {
    last_press
        .as_ref()
        .map(|(last_binding_id, last_received_at)| {
            last_binding_id == binding_id
                && received_at.saturating_duration_since(*last_received_at) < DEBOUNCE
        })
        .unwrap_or(false)
}

fn cancel_stale_push_to_talk_recording(app: &AppHandle, stage: &mut Stage, binding_id: &str) {
    warn!(
        "Discarding stale push-to-talk recording for '{}' because release arrived before audio became active",
        binding_id
    );

    if let Stage::Recording(operation) = stage {
        crate::scribe_live::cancel(operation.id);
    }
    shortcut::unregister_cancel_shortcut(app);

    if let Some(audio_manager) = app.try_state::<Arc<AudioRecordingManager>>() {
        audio_manager.cancel_recording();
    }
    if let Some(tm) = app.try_state::<Arc<TranscriptionManager>>() {
        tm.cancel_incremental_session();
    }

    utils::change_tray_icon(app, crate::tray::TrayIconState::Idle);
    utils::hide_recording_overlay(app);
    *stage = Stage::Idle;
}

fn stop(
    app: &AppHandle,
    stage: &mut Stage,
    binding_id: &str,
    hotkey_string: &str,
    observed_fn_hold: Option<Duration>,
) {
    let stop_time = Instant::now();
    info!("[latency] coordinator stop begin binding={}", binding_id);

    let Stage::Recording(operation) = stage else {
        debug!("Ignoring stop for '{binding_id}' outside a recording stage");
        return;
    };
    if operation.binding_id != binding_id {
        debug!("Ignoring stop for inactive binding '{binding_id}'");
        return;
    }
    let operation = operation.clone();

    let Some(action) = ACTION_MAP.get(binding_id) else {
        warn!("No action in ACTION_MAP for '{binding_id}'");
        return;
    };
    if operation.matches_push_to_talk_release(hotkey_string) {
        crate::overlay::release_dictation_overlay(app);
    }
    action.stop(
        app,
        binding_id,
        hotkey_string,
        operation.id,
        operation.fn_hold_on_release(hotkey_string, observed_fn_hold),
    );
    *stage = Stage::Processing(operation);
    info!(
        "[latency] coordinator stop dispatched binding={} elapsed_ms={}",
        binding_id,
        stop_time.elapsed().as_millis()
    );
}

#[cfg(test)]
mod tests {
    use super::{
        apply_control_command, begin_meeting_stop_after_pending_quick_cancel,
        can_start_dictation_while_legacy_meeting_processing, cancel_shortcut_should_be_registered,
        defer_meeting_stop_until_quick_finishes, finish_processing_stage,
        is_repeated_meeting_input, meeting_stop_action, processing_watchdog_can_reset,
        release_received_before_recording_started, should_debounce_press,
        transition_legacy_meeting_processing_to_dictation, user_cancel_action, Command,
        ControlEffect, MeetingStopAction, Operation, ProcessingFinishedAction,
        PushToTalkSuppression, QuickDictationStage, Stage, UserCancelAction, DEBOUNCE,
        SUPPRESS_AFTER_IGNORED_PUSH_TO_TALK_RELEASE,
    };
    use std::time::{Duration, Instant};

    fn operation(binding_id: &str, id: u64) -> Operation {
        Operation::with_id(binding_id, id)
    }

    #[test]
    fn meeting_stop_handles_each_quick_dictation_stage() {
        let meeting = |quick_dictation| Stage::MeetingRecording {
            meeting: operation("transcribe_full_system_audio", 1),
            quick_dictation,
        };

        assert_eq!(
            meeting_stop_action(&meeting(None)),
            MeetingStopAction::StopMeeting
        );
        assert_eq!(
            meeting_stop_action(&meeting(Some(QuickDictationStage::Recording(operation(
                "transcribe",
                2
            ))))),
            MeetingStopAction::StopQuickThenMeeting
        );
        assert_eq!(
            meeting_stop_action(&meeting(Some(QuickDictationStage::Processing(operation(
                "transcribe",
                2
            ))))),
            MeetingStopAction::StopMeetingAndWaitForQuick
        );
    }

    #[test]
    fn meeting_stop_ends_capture_once_before_waiting_for_quick_dictation() {
        let meeting = operation("transcribe_full_system_audio", 1);
        let quick = operation("transcribe", 2);
        for quick_stage in [
            QuickDictationStage::Recording(quick.clone()),
            QuickDictationStage::Processing(quick.clone()),
        ] {
            let mut expected = vec![ControlEffect::EndMeetingCapture(meeting.clone())];
            if matches!(quick_stage, QuickDictationStage::Recording(_)) {
                expected.push(ControlEffect::StopTrackedDictation(quick.clone()));
            }
            let mut stage = Stage::MeetingRecording {
                meeting: meeting.clone(),
                quick_dictation: Some(quick_stage),
            };
            assert_eq!(
                apply_control_command(&mut stage, &Command::StopMeeting),
                expected
            );
            assert!(apply_control_command(&mut stage, &Command::StopMeeting).is_empty());
            assert_eq!(
                finish_processing_stage(&mut stage, &quick.binding_id, 99),
                ProcessingFinishedAction::None
            );
            assert_eq!(
                finish_processing_stage(&mut stage, &quick.binding_id, quick.id),
                ProcessingFinishedAction::DispatchMeetingStop(meeting.clone())
            );
        }
    }

    #[test]
    fn escape_cancels_pending_quick_then_waits_for_both_meeting_completions() {
        let meeting = operation("transcribe_full_system_audio", 1);
        let quick = operation("transcribe", 2);
        let mut stage = Stage::MeetingStopPendingQuick {
            meeting: meeting.clone(),
            quick_processing: quick.clone(),
        };

        assert_eq!(
            begin_meeting_stop_after_pending_quick_cancel(&mut stage),
            Some((meeting.clone(), quick.clone()))
        );
        assert_eq!(
            stage,
            Stage::MeetingStopping {
                meeting: meeting.clone(),
                dictation: Some(QuickDictationStage::Processing(quick.clone())),
                meeting_finished: false,
            }
        );

        let finished = |op: &Operation| Command::ProcessingFinished {
            binding_id: op.binding_id.clone(),
            operation_id: op.id,
        };
        assert!(!apply_control_command(&mut stage, &finished(&meeting))
            .contains(&ControlEffect::ReleaseMeeting(meeting.id)));
        assert_eq!(
            stage,
            Stage::MeetingStopping {
                meeting: meeting.clone(),
                dictation: Some(QuickDictationStage::Processing(quick.clone())),
                meeting_finished: true,
            }
        );
        for last in [finished(&quick), Command::UserCancel] {
            let mut pending = stage.clone();
            assert!(apply_control_command(&mut pending, &last)
                .contains(&ControlEffect::ReleaseMeeting(meeting.id)));
            assert_eq!(pending, Stage::Idle);
            assert!(!apply_control_command(&mut pending, &finished(&meeting))
                .contains(&ControlEffect::ReleaseMeeting(meeting.id)));
        }
    }

    #[test]
    fn escape_targets_only_the_active_dictation_stage() {
        let mut recording = Stage::Recording(operation("transcribe", 1));
        assert_eq!(
            apply_control_command(&mut recording, &Command::UserCancel),
            vec![ControlEffect::CancelStandaloneRecording(1)]
        );
        assert_eq!(recording, Stage::Idle);

        assert_eq!(
            user_cancel_action(&Stage::Recording(operation("transcribe", 1))),
            UserCancelAction::CancelStandalone
        );
        assert_eq!(
            user_cancel_action(&Stage::Processing(operation("transcribe", 1))),
            UserCancelAction::CancelStandalone
        );
        assert_eq!(
            user_cancel_action(&Stage::MeetingRecording {
                meeting: operation("transcribe_full_system_audio", 1),
                quick_dictation: Some(QuickDictationStage::Recording(operation("transcribe", 2,))),
            }),
            UserCancelAction::CancelQuickRecording
        );
        assert_eq!(
            user_cancel_action(&Stage::MeetingRecording {
                meeting: operation("transcribe_full_system_audio", 1),
                quick_dictation: Some(QuickDictationStage::Processing(operation("transcribe", 2,))),
            }),
            UserCancelAction::CancelQuickProcessing
        );
        assert_eq!(
            user_cancel_action(&Stage::Processing(operation(
                "transcribe_full_system_audio",
                3,
            ))),
            UserCancelAction::Ignore
        );
        assert_eq!(
            user_cancel_action(&Stage::MeetingStopping {
                meeting: operation("transcribe_full_system_audio", 1),
                dictation: Some(QuickDictationStage::Recording(operation("transcribe", 2))),
                meeting_finished: false,
            }),
            UserCancelAction::CancelStoppingDictationRecording
        );
        assert_eq!(
            user_cancel_action(&Stage::MeetingStopping {
                meeting: operation("transcribe_full_system_audio", 1),
                dictation: Some(QuickDictationStage::Processing(operation("transcribe", 2))),
                meeting_finished: false,
            }),
            UserCancelAction::CancelStoppingDictationProcessing
        );
    }

    #[test]
    fn meeting_processing_allows_starting_normal_dictation() {
        let stage = Stage::Processing(operation("transcribe_full_system_audio", 1));

        assert!(can_start_dictation_while_legacy_meeting_processing(
            &stage,
            "transcribe"
        ));
    }

    #[test]
    fn legacy_meeting_processing_keeps_ownership_across_dictation_cancel() {
        let meeting = operation("transcribe_full_system_audio", 1);
        let dictation = operation("transcribe", 2);
        let mut stage = Stage::Processing(meeting.clone());

        assert!(transition_legacy_meeting_processing_to_dictation(
            &mut stage,
            dictation.clone(),
        ));
        assert_eq!(
            stage,
            Stage::MeetingStopping {
                meeting: meeting.clone(),
                dictation: Some(QuickDictationStage::Recording(dictation.clone())),
                meeting_finished: false,
            }
        );

        assert_eq!(
            apply_control_command(&mut stage, &Command::UserCancel),
            vec![ControlEffect::CancelStoppingDictationRecording(
                dictation.clone()
            )]
        );
        let meeting_only = Stage::MeetingStopping {
            meeting: meeting.clone(),
            dictation: None,
            meeting_finished: false,
        };
        assert_eq!(stage, meeting_only);
        assert!(is_repeated_meeting_input(
            &stage,
            "transcribe_full_system_audio"
        ));

        assert_eq!(
            apply_control_command(
                &mut stage,
                &Command::ProcessingFinished {
                    binding_id: dictation.binding_id.clone(),
                    operation_id: dictation.id,
                },
            ),
            vec![
                ControlEffect::ClearQuickUi(dictation.id),
                ControlEffect::ReleaseDictationOperation(dictation.id),
            ]
        );
        assert_eq!(stage, meeting_only);

        assert_eq!(
            apply_control_command(
                &mut stage,
                &Command::ProcessingFinished {
                    binding_id: meeting.binding_id.clone(),
                    operation_id: meeting.id,
                },
            ),
            vec![
                ControlEffect::ClearQuickUi(meeting.id),
                ControlEffect::ReleaseDictationOperation(meeting.id),
                ControlEffect::ReleaseMeeting(meeting.id),
            ]
        );
        assert_eq!(stage, Stage::Idle);
    }

    #[test]
    fn late_completion_from_cancelled_quick_a_does_not_clear_new_quick_b() {
        let meeting = operation("transcribe_full_system_audio", 1);
        let quick_a = operation("transcribe", 2);
        let quick_b = operation("transcribe", 3);
        let mut stage = Stage::MeetingRecording {
            meeting: meeting.clone(),
            quick_dictation: Some(QuickDictationStage::Processing(quick_b.clone())),
        };

        finish_processing_stage(&mut stage, &quick_a.binding_id, quick_a.id);

        assert_eq!(
            stage,
            Stage::MeetingRecording {
                meeting: meeting.clone(),
                quick_dictation: Some(QuickDictationStage::Processing(quick_b.clone())),
            }
        );

        finish_processing_stage(&mut stage, &quick_b.binding_id, quick_b.id);

        assert_eq!(
            stage,
            Stage::MeetingRecording {
                meeting,
                quick_dictation: None,
            }
        );
    }

    #[test]
    fn meeting_stop_defers_dispatch_until_exact_quick_processing_finishes() {
        let meeting = operation("transcribe_full_system_audio", 1);
        let stale_quick = operation("transcribe", 2);
        let quick = operation("transcribe", 2);
        let quick = Operation::with_id(&quick.binding_id, 3);
        let mut stage = Stage::MeetingRecording {
            meeting: meeting.clone(),
            quick_dictation: Some(QuickDictationStage::Processing(quick.clone())),
        };

        defer_meeting_stop_until_quick_finishes(&mut stage, meeting.clone(), quick.clone());

        assert_eq!(
            stage,
            Stage::MeetingStopPendingQuick {
                meeting: meeting.clone(),
                quick_processing: quick.clone(),
            }
        );

        assert_eq!(
            finish_processing_stage(&mut stage, &stale_quick.binding_id, stale_quick.id),
            ProcessingFinishedAction::None
        );
        assert_eq!(
            stage,
            Stage::MeetingStopPendingQuick {
                meeting: meeting.clone(),
                quick_processing: quick.clone(),
            }
        );

        assert_eq!(
            finish_processing_stage(&mut stage, &quick.binding_id, quick.id),
            ProcessingFinishedAction::DispatchMeetingStop(meeting.clone())
        );

        assert_eq!(
            stage,
            Stage::MeetingStopping {
                meeting: meeting.clone(),
                dictation: None,
                meeting_finished: false,
            }
        );

        finish_processing_stage(&mut stage, &meeting.binding_id, meeting.id);

        assert_eq!(stage, Stage::Idle);
    }

    #[test]
    fn dictation_can_finish_while_meeting_finalization_retains_ownership() {
        let meeting = operation("transcribe_full_system_audio", 1);
        let dictation = operation("transcribe", 2);
        let mut stage = Stage::MeetingStopping {
            meeting: meeting.clone(),
            dictation: Some(QuickDictationStage::Processing(dictation.clone())),
            meeting_finished: false,
        };

        finish_processing_stage(&mut stage, &dictation.binding_id, dictation.id);
        assert_eq!(
            stage,
            Stage::MeetingStopping {
                meeting: meeting.clone(),
                dictation: None,
                meeting_finished: false,
            }
        );

        finish_processing_stage(&mut stage, &meeting.binding_id, meeting.id);
        assert_eq!(stage, Stage::Idle);
    }

    #[test]
    fn processing_watchdog_never_resets_meeting_finalization() {
        assert!(processing_watchdog_can_reset(&Stage::Processing(
            operation("transcribe", 1,)
        )));
        assert!(!processing_watchdog_can_reset(&Stage::MeetingStopping {
            meeting: operation("transcribe_full_system_audio", 1),
            dictation: Some(QuickDictationStage::Processing(operation("transcribe", 2))),
            meeting_finished: false,
        }));
        assert!(!processing_watchdog_can_reset(&Stage::Processing(
            operation("transcribe_full_system_audio", 3)
        )));
        assert!(!processing_watchdog_can_reset(
            &Stage::MeetingStopPendingQuick {
                meeting: operation("transcribe_full_system_audio", 1),
                quick_processing: operation("transcribe", 2),
            }
        ));
        assert!(!processing_watchdog_can_reset(&Stage::Idle));
        assert!(!processing_watchdog_can_reset(&Stage::MeetingRecording {
            meeting: operation("transcribe_full_system_audio", 1),
            quick_dictation: Some(QuickDictationStage::Processing(operation("transcribe", 2))),
        }));
    }

    #[test]
    fn escape_registration_follows_dictation_processing_lifecycle() {
        assert!(cancel_shortcut_should_be_registered(&Stage::Recording(
            operation("transcribe", 1)
        )));
        assert!(cancel_shortcut_should_be_registered(&Stage::Processing(
            operation("transcribe", 1)
        )));
        assert!(cancel_shortcut_should_be_registered(
            &Stage::MeetingRecording {
                meeting: operation("transcribe_full_system_audio", 2),
                quick_dictation: Some(QuickDictationStage::Processing(operation("transcribe", 3))),
            }
        ));
        assert!(cancel_shortcut_should_be_registered(
            &Stage::MeetingStopPendingQuick {
                meeting: operation("transcribe_full_system_audio", 2),
                quick_processing: operation("transcribe", 3),
            }
        ));
        assert!(cancel_shortcut_should_be_registered(
            &Stage::MeetingStopping {
                meeting: operation("transcribe_full_system_audio", 2),
                dictation: Some(QuickDictationStage::Processing(operation("transcribe", 3))),
                meeting_finished: false,
            }
        ));
        assert!(!cancel_shortcut_should_be_registered(&Stage::Processing(
            operation("transcribe_full_system_audio", 4)
        )));
        assert!(!cancel_shortcut_should_be_registered(
            &Stage::MeetingRecording {
                meeting: operation("transcribe_full_system_audio", 2),
                quick_dictation: None,
            }
        ));
        assert!(!cancel_shortcut_should_be_registered(&Stage::Idle));
    }

    #[test]
    fn ignored_processing_press_release_suppresses_immediate_next_press() {
        let mut suppression = PushToTalkSuppression::default();
        let now = Instant::now();

        suppression.note_ignored_processing_press("transcribe");

        assert!(suppression.consume_release_after_ignored_press("transcribe", now));
        assert!(suppression.suppresses_press("transcribe", now + Duration::from_millis(500)));
        assert!(!suppression.suppresses_press(
            "transcribe",
            now + SUPPRESS_AFTER_IGNORED_PUSH_TO_TALK_RELEASE + Duration::from_millis(1)
        ));
    }

    #[test]
    fn ignored_processing_press_release_is_binding_scoped() {
        let mut suppression = PushToTalkSuppression::default();
        let now = Instant::now();

        suppression.note_ignored_processing_press("transcribe");

        assert!(
            !suppression.consume_release_after_ignored_press("transcribe_full_system_audio", now)
        );
        assert!(!suppression.suppresses_press("transcribe", now));
    }

    #[test]
    fn release_before_recording_start_is_stale_push_to_talk() {
        let release_received_at = Instant::now();
        let recording_started_at = release_received_at + Duration::from_millis(250);

        assert!(release_received_before_recording_started(
            release_received_at,
            Some(recording_started_at)
        ));
    }

    #[test]
    fn delayed_fn_release_only_supplies_timing_to_the_matching_push_to_talk_operation() {
        let hold = Some(Duration::from_millis(120));
        for (source, push_to_talk, expected) in [
            ("fn", true, hold),
            ("fn", false, None),
            ("SIGUSR2", false, None),
            ("option+fn", true, None),
        ] {
            let operation = Operation::new("transcribe", source, push_to_talk);
            assert_eq!(
                operation.matches_push_to_talk_release("fn"),
                expected.is_some()
            );
            assert_eq!(operation.fn_hold_on_release("fn", hold), expected);
        }
        assert_eq!(
            Operation::new("edit_mode", "fn", true).fn_hold_on_release("fn", hold),
            None
        );
    }

    #[test]
    fn press_debounce_only_suppresses_same_binding_repeats() {
        let now = Instant::now();
        let last_press = Some(("transcribe".to_string(), now));

        assert!(should_debounce_press(
            &last_press,
            "transcribe",
            now + DEBOUNCE - Duration::from_millis(1)
        ));
        assert!(!should_debounce_press(
            &last_press,
            "edit_mode",
            now + Duration::from_millis(1)
        ));
    }
}
