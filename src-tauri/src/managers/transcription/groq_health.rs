//! A press owns one speech route. Only committing an admitted operation can
//! change the next press, even if several chunks or a full-pass retry ran.
use super::{groq_api_model_name, AppSettings, DictationPass, EngineType, ModelInfo};
use crate::groq_client::{DirectTranscriptionErrorKind, GroqLimits};
use sha2::{Digest, Sha256};
use std::sync::{Arc, Mutex, Once};
use std::time::{Duration, Instant};

#[derive(PartialEq)]
struct Configuration {
    model: String,
    language: String,
    credential: [u8; 32],
}

#[derive(Default)]
pub(super) struct GroqHealth {
    configuration: Option<Arc<Configuration>>,
    previous_failure: bool,
    local_until: Option<Instant>,
    limits: GroqLimits,
}

pub(super) struct GroqRoute {
    configuration: Arc<Configuration>,
    pub(super) local_model: Option<String>,
    pub(super) rate_limited_at_press: bool,
    pub(super) local_notice: Once,
    limits: Mutex<GroqLimits>,
    outcome: Mutex<Option<Outcome>>,
}

#[derive(Clone, Copy, PartialEq)]
enum Outcome {
    Started,
    Success,
    Error(DirectTranscriptionErrorKind),
}

impl GroqHealth {
    pub(super) fn begin(
        &mut self,
        settings: &AppSettings,
        credential: Option<&str>,
        now: Instant,
        choose_local: impl FnOnce() -> Option<String>,
    ) -> Option<GroqRoute> {
        let configuration = credential
            .filter(|key| {
                !key.trim().is_empty()
                    && !settings.live_dictation_enabled()
                    && groq_api_model_name(&settings.selected_model).is_some()
            })
            .map(|key| Configuration {
                model: settings.selected_model.clone(),
                language: settings.selected_language.clone(),
                credential: Sha256::digest(key.trim()).into(),
            });
        let changed = self.configuration.as_deref() != configuration.as_ref();
        if changed || self.local_until.is_some_and(|until| now >= until) {
            // Invalidate old operations. Expiry alone doesn't change the daily budget.
            let daily_requests = if changed {
                None
            } else {
                self.limits.daily_requests
            };
            *self = Self {
                configuration: configuration.map(Arc::new),
                limits: GroqLimits {
                    daily_requests,
                    retry_at: None,
                },
                ..Default::default()
            };
        }
        if settings.translate_to_english {
            return None;
        }
        Some(GroqRoute {
            configuration: self.configuration.clone()?,
            local_model: self.local_until.and_then(|_| choose_local()),
            rate_limited_at_press: self.limits.retry_at.is_some(),
            local_notice: Once::new(),
            limits: Mutex::new(self.limits),
            outcome: Mutex::new(None),
        })
    }

    pub(super) fn commit(&mut self, route: &GroqRoute, now: Instant) {
        if !self
            .configuration
            .as_ref()
            .is_some_and(|key| Arc::ptr_eq(&route.configuration, key))
        {
            return;
        }
        let Some(outcome) = route.outcome.lock().unwrap().take() else {
            return;
        };
        self.limits = *route.limits.lock().unwrap();
        if let Some(until) = self.limits.retry_at {
            // Use the provider's deadline from receipt, not the later Stop or
            // local model completion time. A single 429 is authoritative.
            self.local_until = Some(until);
            self.previous_failure = false;
            return;
        }
        use DirectTranscriptionErrorKind::*;
        match outcome {
            Outcome::Error(NetworkError | Timeout | Provider5xx) => {
                if self.previous_failure {
                    self.local_until = Some(now + Duration::from_secs(30));
                    self.previous_failure = false;
                } else {
                    self.previous_failure = true;
                }
            }
            Outcome::Success | Outcome::Error(_) => {
                self.previous_failure = false;
                self.local_until = None;
            }
            Outcome::Started => {}
        }
    }
}

impl GroqRoute {
    pub(super) fn observe_limits(&self, limits: GroqLimits) {
        let mut observed = self.limits.lock().unwrap();
        observed.daily_requests = limits.daily_requests.or(observed.daily_requests);
        observed.retry_at = limits.retry_at.or(observed.retry_at);
    }

    pub(super) fn rate_limited(&self) -> bool {
        self.limits.lock().unwrap().retry_at.is_some()
    }

    pub(super) fn allow_incremental(&self) -> bool {
        // Learn the account limit with a single final pass. On the 100
        // requests/day tier a speculative chunk can cost another dictation.
        let limits = self.limits.lock().unwrap();
        self.local_model.is_none()
            && limits.retry_at.is_none()
            && limits.daily_requests.is_some_and(|n| n > 100)
    }

    pub(super) fn settings(&self, mut settings: AppSettings) -> AppSettings {
        settings.selected_model = self
            .local_model
            .as_ref()
            .unwrap_or(&self.configuration.model)
            .clone();
        settings
            .selected_language
            .clone_from(&self.configuration.language);
        settings.translate_to_english = false;
        settings
    }

    pub(super) fn eligible(&self, pass: DictationPass) -> bool {
        pass == DictationPass::Primary && self.local_model.is_none()
    }

    pub(super) fn validate_credential(&self, key: &str) -> anyhow::Result<()> {
        let digest: [u8; 32] = Sha256::digest(key.trim()).into();
        if self.configuration.credential != digest {
            anyhow::bail!("The Groq API key changed during dictation. Please try again.");
        }
        Ok(())
    }

    pub(super) fn started(&self) {
        let mut outcome = self.outcome.lock().unwrap();
        if !matches!(*outcome, Some(Outcome::Error(_))) {
            *outcome = Some(Outcome::Started);
        }
    }

    pub(super) fn finished(&self, error: Option<DirectTranscriptionErrorKind>) {
        let mut outcome = self.outcome.lock().unwrap();
        // The first failed primary chunk decides this operation. Full-pass
        // retries and local recovery cannot add or erase a second failure.
        if *outcome == Some(Outcome::Started) {
            *outcome = Some(error.map_or(Outcome::Success, Outcome::Error));
        }
    }
}

pub(super) fn supports_language(model: &ModelInfo, language: &str) -> bool {
    if language == "auto" {
        return !model.is_custom
            && model.supported_languages.len() > 1
            && matches!(
                model.engine_type,
                EngineType::Whisper
                    | EngineType::SenseVoice
                    | EngineType::Parakeet
                    | EngineType::Cohere
            );
    }
    model
        .supported_languages
        .iter()
        .any(|supported| supported == language)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::managers::model::{
        DEFAULT_LOCAL_MODEL_ID, GROQ_MODEL_WHISPER_LARGE_V3, GROQ_MODEL_WHISPER_LARGE_V3_TURBO,
        OPENAI_MODEL_GPT_4O_TRANSCRIBE,
    };
    use DirectTranscriptionErrorKind::*;

    fn settings() -> AppSettings {
        let mut settings = crate::settings::get_default_settings();
        settings.select_dictation_model(GROQ_MODEL_WHISPER_LARGE_V3_TURBO.to_owned());
        settings.selected_language = "en".into();
        settings.translate_to_english = false;
        settings
    }

    fn begin(health: &mut GroqHealth, settings: &AppSettings, now: Instant) -> GroqRoute {
        health
            .begin(settings, Some("a"), now, || {
                Some(DEFAULT_LOCAL_MODEL_ID.into())
            })
            .unwrap()
    }

    fn complete(
        health: &mut GroqHealth,
        settings: &AppSettings,
        now: Instant,
        error: Option<DirectTranscriptionErrorKind>,
    ) {
        let route = begin(health, settings, now);
        assert!(route.eligible(DictationPass::Primary));
        assert!(!route.eligible(DictationPass::GroqRecovery));
        route.started();
        route.finished(error);
        health.commit(&route, now);
    }

    #[test]
    fn a_single_429_blocks_reuploads_and_uses_the_response_deadline() {
        let now = Instant::now();
        let settings = settings();
        let mut health = GroqHealth::default();
        let route = begin(&mut health, &settings, now);
        assert!(!route.allow_incremental());
        route.started();
        let deadline = now + Duration::from_secs(864);
        route.observe_limits(GroqLimits {
            daily_requests: Some(100),
            retry_at: Some(deadline),
        });
        route.finished(Some(RateLimited));
        assert!(route.rate_limited());
        // A cancelled operation would never commit.
        assert!(!begin(&mut health, &settings, now).rate_limited());
        health.commit(&route, now + Duration::from_secs(3));

        let before = deadline - Duration::from_millis(1);
        let local = begin(&mut health, &settings, before);
        assert!(local.rate_limited_at_press);
        assert_eq!(local.local_model.as_deref(), Some(DEFAULT_LOCAL_MODEL_ID));
        assert!(!local.allow_incremental());
        let unavailable = health.begin(&settings, Some("a"), before, || None).unwrap();
        assert!(unavailable.rate_limited_at_press);
        assert!(unavailable.local_model.is_none());
        health.commit(&local, before);
        let retry = begin(&mut health, &settings, deadline);
        assert!(retry.eligible(DictationPass::Primary));
        assert!(!retry.rate_limited());
        assert!(!retry.allow_incremental());
    }

    #[test]
    fn speculative_chunks_require_a_confirmed_larger_daily_budget_for_this_key() {
        let now = Instant::now();
        let settings = settings();
        let mut health = GroqHealth::default();
        for (budget, enabled) in [(None, false), (Some(100), false), (Some(14400), true)] {
            let route = begin(&mut health, &settings, now);
            route.started();
            route.observe_limits(GroqLimits {
                daily_requests: budget,
                retry_at: None,
            });
            route.finished(None);
            health.commit(&route, now);
            assert_eq!(
                begin(&mut health, &settings, now).allow_incremental(),
                enabled
            );
        }
        let other = health.begin(&settings, Some("b"), now, || None).unwrap();
        assert!(!other.allow_incremental());
    }

    #[test]
    fn counts_one_affected_operation_before_recovery_and_expires_at_thirty_seconds() {
        let now = Instant::now();
        let mut health = GroqHealth::default();
        let mut settings = settings();
        let first = begin(&mut health, &settings, now);
        first.validate_credential(" a ").unwrap();
        for other in ["changed-key", ""] {
            assert!(first.validate_credential(other).is_err());
        }
        for error in [Some(NetworkError), Some(Timeout), None] {
            first.started();
            first.finished(error);
        }
        health.commit(&first, now);
        health.commit(&first, now);
        // A cancelled operation never commits, and a silent one has no result.
        let cancelled = begin(&mut health, &settings, now);
        cancelled.started();
        cancelled.finished(None);
        let silent = begin(&mut health, &settings, now);
        health.commit(&silent, now);

        complete(&mut health, &settings, now, Some(Provider5xx));
        let unavailable = health.begin(&settings, Some("a"), now, || None).unwrap();
        assert!(unavailable.local_model.is_none());
        for cleanup in [false, true] {
            settings.post_process_enabled = cleanup;
            let local = begin(&mut health, &settings, now + Duration::from_millis(29999));
            assert_eq!(local.local_model.as_deref(), Some(DEFAULT_LOCAL_MODEL_ID));
            assert!(!local.eligible(DictationPass::Primary));
            let routed = local.settings(settings.clone());
            assert_eq!(routed.selected_model, DEFAULT_LOCAL_MODEL_ID);
            assert_eq!(settings.selected_model, GROQ_MODEL_WHISPER_LARGE_V3_TURBO);
            assert_eq!(routed.post_process_enabled, cleanup);
            // Local success and failure have no direct result and cannot extend the window.
            health.commit(&local, now + Duration::from_secs(29));
        }
        complete(
            &mut health,
            &settings,
            now + Duration::from_secs(30),
            Some(Timeout),
        );
        assert!(begin(&mut health, &settings, now + Duration::from_secs(31))
            .local_model
            .is_none());
    }

    #[test]
    fn openai_selected_after_press_cannot_enable_recovery_for_local_or_groq_timeout() {
        use super::super::{DictationRequestContext, ProviderFailure};
        let now = Instant::now();
        let mut health = GroqHealth::default();
        let pressed = settings();
        let mut stopped = pressed.clone();
        stopped.select_dictation_model(OPENAI_MODEL_GPT_4O_TRANSCRIBE.into());
        let duration = Duration::from_secs(45);
        let mut context = DictationRequestContext::new("transcribe", 1, None);
        assert!(context
            .timeout_error(&stopped, duration)
            .is::<ProviderFailure>());
        for local in [false, true] {
            if local {
                complete(&mut health, &pressed, now, Some(Timeout));
                complete(&mut health, &pressed, now, Some(NetworkError));
            }
            context.groq = Some(Arc::new(begin(&mut health, &pressed, now)));
            assert_eq!(context.local_override().is_some(), local);
            assert!(!context
                .timeout_error(&stopped, duration)
                .is::<ProviderFailure>());
            assert!(!context.allows_groq_recovery());
            assert_eq!(stopped.selected_model, OPENAI_MODEL_GPT_4O_TRANSCRIBE);
        }
    }

    #[test]
    fn direct_success_other_errors_and_changed_configuration_break_the_streak() {
        let now = Instant::now();
        let settings = settings();
        for breaker in [
            None,
            Some(AuthFailed),
            Some(RateLimited),
            Some(ParseFailed),
            Some(Provider4xx),
            Some(QuotaExceeded),
        ] {
            let mut health = GroqHealth::default();
            for result in [Some(Timeout), breaker, Some(NetworkError)] {
                complete(&mut health, &settings, now, result);
            }
            assert!(begin(&mut health, &settings, now).local_model.is_none());
        }
        for change in [
            "model",
            "language",
            "credential",
            "proxy",
            "scribe",
            "openai",
        ] {
            let mut health = GroqHealth::default();
            complete(&mut health, &settings, now, Some(Timeout));
            let mut changed = settings.clone();
            let mut key = Some("a");
            match change {
                "model" => changed.selected_model = GROQ_MODEL_WHISPER_LARGE_V3.into(),
                "language" => changed.selected_language = "fr".into(),
                "credential" => key = Some("b"),
                "proxy" => key = None,
                "scribe" => changed.scribe_live_dictation = true,
                "openai" => changed.selected_model = OPENAI_MODEL_GPT_4O_TRANSCRIBE.into(),
                _ => unreachable!(),
            }
            let route = health.begin(&changed, key, now, || panic!("unexpected fallback"));
            assert_eq!(
                route.is_some(),
                matches!(change, "model" | "language" | "credential")
            );
            complete(&mut health, &settings, now, Some(NetworkError));
            assert!(begin(&mut health, &settings, now).local_model.is_none());
        }
        let mut translated = settings.clone();
        translated.translate_to_english = true;
        assert!(GroqHealth::default()
            .begin(&translated, Some("a"), now, || None)
            .is_none());
    }
}
