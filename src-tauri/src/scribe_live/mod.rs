mod fn_hold;
mod fn_timing;
mod wire;
pub(crate) use fn_hold::FnPress;
#[cfg(target_os = "macos")]
pub(crate) use fn_timing::FnTimingMonitor;

use crate::{
    byok_secrets,
    dictation_fallback::ProviderFailure,
    groq_client,
    managers::{audio::AudioRecordingManager, transcription::DictationRequestContext},
    settings::AppSettings,
};
use once_cell::sync::Lazy;
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tauri::AppHandle;
use tokio::{
    sync::oneshot,
    task::{AbortHandle, JoinHandle},
    time::timeout,
};
use wire::{Failure, ReadAudio};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Provider {
    ElevenLabs,
    Soniox,
}

impl Provider {
    fn error(self, failure: Failure) -> anyhow::Error {
        if self == Self::ElevenLabs {
            return ProviderFailure::ElevenLabs(failure.message()).into();
        }
        // Keep a Soniox trial on the selected provider. Only a user model
        // change should send the recording to another transcription service.
        anyhow::anyhow!(match failure {
            Failure::MissingKey => "Add your Soniox key in API Keys to use live dictation.",
            Failure::CredentialStore => "Uttr could not read the Soniox API key.",
            Failure::Authentication => "Soniox rejected the API key. Check it in API Keys.",
            Failure::Quota => "Soniox reached a usage or rate limit.",
            Failure::Timeout(_) => "Soniox timed out.",
            Failure::Connection => "Uttr lost the connection to Soniox.",
            Failure::Coverage => "Soniox could not confirm the full recording.",
            Failure::Provider => "Soniox could not transcribe this recording.",
        })
    }
}

#[derive(Clone)]
pub(crate) enum LiveGate {
    Open,
    Fn(Option<FnPress>),
    VerifiedAtRelease(Duration),
}

impl LiveGate {
    fn admitted(&self, start: Instant) -> bool {
        match self {
            Self::Open => true,
            Self::Fn(press) => press.as_ref().is_some_and(|p| p.verified_during(start)),
            Self::VerifiedAtRelease(_) => false,
        }
    }
}

struct Slot {
    recording: Option<Session>,
    abort: AbortHandle,
}

// Cancellation can still abort a socket after the stop task has taken the session.
static SESSIONS: Lazy<Mutex<HashMap<u64, Slot>>> = Lazy::new(Default::default);

pub(crate) struct Session {
    provider: Provider,
    gate: Arc<Mutex<LiveGate>>,
    recording_start: Instant,
    finish: Option<oneshot::Sender<Vec<f32>>>,
    worker: JoinHandle<wire::Result<String>>,
}

impl Drop for Session {
    fn drop(&mut self) {
        self.worker.abort();
    }
}

impl Session {
    pub(crate) fn is_soniox(&self) -> bool {
        self.provider == Provider::Soniox
    }

    fn freeze_gate(&self, operation: u64) {
        let mut gate = self.gate.lock().unwrap();
        if gate.admitted(self.recording_start) {
            *gate = LiveGate::Open;
            return;
        }
        if let LiveGate::Fn(Some(press)) = &*gate {
            if let Some(hold) = press.verified_at_release(self.recording_start) {
                log::debug!("Live Fn hold verified on release operation={operation}");
                *gate = LiveGate::VerifiedAtRelease(hold);
                return;
            }
            press.log_unverified(operation);
        } else {
            log::debug!("Live Fn input witness missing operation={operation}");
        }
        *gate = LiveGate::Fn(None);
    }

    pub(crate) fn verified_release_hold(&self) -> Option<Duration> {
        match &*self.gate.lock().unwrap() {
            LiveGate::VerifiedAtRelease(hold) => Some(*hold),
            _ => None,
        }
    }

    pub(crate) async fn finish(mut self, samples: Vec<f32>) -> anyhow::Result<String> {
        {
            let mut gate = self.gate.lock().unwrap();
            let recovered = matches!(&*gate, LiveGate::VerifiedAtRelease(_));
            if !recovered && !gate.admitted(self.recording_start) {
                return Err(anyhow::anyhow!(
                    "Uttr couldn't verify the Fn hold for live dictation. Try the dictation again."
                ));
            }
            if let Some(finish) = self.finish.take() {
                let _ = finish.send(samples);
            }
            // Queue the finalized recording before the worker can connect.
            // A recovered session has no live samples or earlier commits.
            if recovered {
                *gate = LiveGate::Open;
            }
        }
        let result = timeout(Duration::from_secs(20), &mut self.worker)
            .await
            .map_err(|_| Failure::Timeout("finalization"))
            .and_then(|joined| joined.map_err(|_| Failure::Connection))
            .and_then(|result| result);
        result.map_err(|reason| {
            log::warn!("{:?} finalization failed: {reason:?}", self.provider);
            self.provider.error(reason)
        })
    }
}

pub(crate) fn start(
    app: &AppHandle,
    settings: AppSettings,
    rm: Arc<AudioRecordingManager>,
    binding: String,
    operation: u64,
    gate: LiveGate,
    recording_start: Instant,
    context: DictationRequestContext,
) {
    let app = app.clone();
    let provider = if settings.soniox_live_dictation {
        Provider::Soniox
    } else {
        Provider::ElevenLabs
    };
    spawn_live_session(
        provider,
        operation,
        gate,
        recording_start,
        move |receive| async move {
            let language = groq_client::normalize_language(&settings.selected_language)
                .and_then(|code| code.split('-').next())
                .filter(|code| {
                    (2..=3).contains(&code.len()) && code.bytes().all(|b| b.is_ascii_lowercase())
                })
                .map(str::to_owned);
            let key_lookup = timeout(
                wire::CONNECT_WAIT,
                tokio::task::spawn_blocking(move || match provider {
                    Provider::ElevenLabs => byok_secrets::load_elevenlabs_api_key(&app, &settings),
                    Provider::Soniox => byok_secrets::load_provider_api_key(
                        &app,
                        &settings,
                        byok_secrets::SONIOX_SECRET_KEY,
                    ),
                }),
            )
            .await
            .map_err(|_| Failure::Timeout("key_lookup"))?
            .map_err(|_| Failure::CredentialStore)?;
            let key = require_api_key(key_lookup)?;
            let read: ReadAudio = Arc::new(move |offset| {
                rm.read_dictation_samples(&binding, operation, offset, wire::MAX_PENDING)
            });
            let result = match provider {
                Provider::Soniox => {
                    wire::soniox::run(
                        wire::soniox::ENDPOINT,
                        &key,
                        language.as_deref(),
                        read,
                        receive,
                        &context,
                    )
                    .await
                }
                Provider::ElevenLabs => {
                    let mut endpoint = wire::ENDPOINT.to_string();
                    if let Some(lang) = language {
                        endpoint.push_str("&language_code=");
                        endpoint.push_str(&lang);
                    }
                    wire::run(&endpoint, &key, read, receive, Some(&context)).await
                }
            };
            if let Ok(text) = &result {
                log::debug!(
                    "{provider:?} finished operation={operation} empty={}",
                    text.is_empty()
                );
            }
            result
        },
    );
}

fn require_api_key(lookup: Result<Option<String>, String>) -> wire::Result<String> {
    lookup
        .map_err(|_| Failure::CredentialStore)?
        .ok_or(Failure::MissingKey)
}

#[cfg(test)]
#[test]
fn unreadable_key_store_is_distinct_from_a_missing_key() {
    assert_eq!(require_api_key(Ok(None)), Err(Failure::MissingKey));
    assert_eq!(
        require_api_key(Ok(Some("test-local".into()))).unwrap(),
        "test-local"
    );
    assert_eq!(
        require_api_key(Err("private credential store detail".into())),
        Err(Failure::CredentialStore)
    );
    assert!(!Failure::CredentialStore.message().contains("private"));
}

#[cfg(test)]
fn spawn_session<F, Fut>(operation: u64, gate: LiveGate, recording_start: Instant, connect: F)
where
    F: FnOnce(oneshot::Receiver<Vec<f32>>) -> Fut + Send + 'static,
    Fut: std::future::Future<Output = wire::Result<String>> + Send,
{
    spawn_live_session(
        Provider::ElevenLabs,
        operation,
        gate,
        recording_start,
        connect,
    )
}

fn spawn_live_session<F, Fut>(
    provider: Provider,
    operation: u64,
    gate: LiveGate,
    recording_start: Instant,
    connect: F,
) where
    F: FnOnce(oneshot::Receiver<Vec<f32>>) -> Fut + Send + 'static,
    Fut: std::future::Future<Output = wire::Result<String>> + Send,
{
    if let LiveGate::Fn(Some(press)) = &gate {
        press.arm(recording_start);
    }
    let gate = Arc::new(Mutex::new(gate));
    let (finish, receive) = oneshot::channel();
    let gate_for_worker = gate.clone();
    let worker = tauri::async_runtime::handle().inner().spawn(async move {
        loop {
            {
                let gate = gate_for_worker.lock().unwrap();
                if matches!(&*gate, LiveGate::Fn(None)) {
                    return Ok(String::new());
                }
                if gate.admitted(recording_start) {
                    break;
                }
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        log::debug!("{provider:?} input admitted operation={operation}");
        connect(receive).await
    });
    let abort = worker.abort_handle();
    let session = Session {
        provider,
        gate,
        recording_start,
        finish: Some(finish),
        worker,
    };
    SESSIONS.lock().unwrap().insert(
        operation,
        Slot {
            recording: Some(session),
            abort,
        },
    );
}

pub(crate) fn take_for_stop(operation: u64) -> Option<Session> {
    let session = SESSIONS
        .lock()
        .unwrap()
        .get_mut(&operation)?
        .recording
        .take()?;
    session.freeze_gate(operation);
    Some(session)
}

pub(crate) fn cancel(operation: u64) {
    if let Some(slot) = SESSIONS.lock().unwrap().remove(&operation) {
        slot.abort.abort();
    }
}

#[cfg(test)]
#[tokio::test]
async fn failed_scribe_session_retries_the_retained_recording_only_after_admission() {
    use crate::dictation_fallback::{retry_with_groq, GroqFallback};
    use crate::managers::transcription::DictationTranscription;

    let samples = vec![0.1, -0.3, 0.2];
    let groq = GroqFallback::for_recording(false);
    for (operation, gate, admitted) in [
        (u64::MAX - 300, LiveGate::Open, true),
        (u64::MAX - 301, LiveGate::Fn(None), false),
    ] {
        spawn_session(operation, gate, Instant::now(), |finished| async move {
            let _samples = finished.await.unwrap();
            Err(Failure::Quota)
        });
        let failed = take_for_stop(operation)
            .unwrap()
            .finish(samples.clone())
            .await;
        let outcome = retry_with_groq(
            failed.map(DictationTranscription::Text),
            groq,
            &samples,
            |audio| async move {
                assert!(admitted);
                assert_eq!(audio, [0.1, -0.3, 0.2]);
                Ok(DictationTranscription::Text("Recovered words".to_string()))
            },
        )
        .await;
        if admitted {
            let (text, notice) = outcome.unwrap();
            assert!(
                matches!(text, DictationTranscription::Text(value) if value == "Recovered words")
            );
            let notice = notice.unwrap();
            assert_eq!(
                notice.model_id(),
                crate::managers::model::ELEVENLABS_MODEL_SCRIBE_V3_LIVE
            );
            assert!(groq
                .recovery_message(notice, Ok(true))
                .contains("is now your dictation model"));
        } else {
            assert!(outcome
                .err()
                .unwrap()
                .to_string()
                .contains("verify the Fn hold"));
        }
        cancel(operation);
    }
}
