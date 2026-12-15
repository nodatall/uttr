use crate::groq_client::DirectTranscriptionErrorKind;
use crate::managers::model::{
    ELEVENLABS_MODEL_SCRIBE_V3_LIVE, GROQ_MODEL_WHISPER_LARGE_V3,
    GROQ_MODEL_WHISPER_LARGE_V3_TURBO, OPENAI_MODEL_GPT_4O_TRANSCRIBE,
};
use crate::managers::transcription::DictationTranscription;
use anyhow::Result;
use std::{fmt, future::Future};

// Only an admitted cloud dictation can produce this error. A local failure,
// unverified shortcut, cancellation, or Groq error must never initiate an upload.
#[derive(Clone, Copy, Debug)]
pub(crate) enum ProviderFailure {
    ElevenLabs(&'static str),
    OpenAi(DirectTranscriptionErrorKind),
    OpenAiEmpty,
}

impl ProviderFailure {
    pub(crate) fn model_id(self) -> &'static str {
        match self {
            Self::ElevenLabs(_) => ELEVENLABS_MODEL_SCRIBE_V3_LIVE,
            Self::OpenAi(_) | Self::OpenAiEmpty => OPENAI_MODEL_GPT_4O_TRANSCRIBE,
        }
    }
}

impl fmt::Display for ProviderFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        use DirectTranscriptionErrorKind::*;
        f.write_str(match self {
            Self::ElevenLabs(reason) => reason,
            Self::OpenAiEmpty => "OpenAI returned no text for this recording.",
            Self::OpenAi(QuotaExceeded | RateLimited) => "OpenAI reached a usage or rate limit.",
            Self::OpenAi(AuthFailed) => "OpenAI rejected the API key.",
            Self::OpenAi(MissingApiKey) => "OpenAI has no API key configured.",
            Self::OpenAi(Timeout) => "OpenAI timed out.",
            Self::OpenAi(NetworkError) => "Uttr could not connect to OpenAI.",
            Self::OpenAi(_) => "OpenAI could not transcribe this recording.",
        })
    }
}

impl std::error::Error for ProviderFailure {}

#[derive(Clone, Copy)]
pub(crate) struct GroqFallback {
    pub(crate) id: &'static str,
    pub(crate) name: &'static str,
}

impl GroqFallback {
    pub(crate) fn for_recording(translate_to_english: bool) -> Self {
        if translate_to_english {
            Self {
                id: GROQ_MODEL_WHISPER_LARGE_V3,
                name: "Groq Whisper Large V3",
            }
        } else {
            Self {
                id: GROQ_MODEL_WHISPER_LARGE_V3_TURBO,
                name: "Groq Whisper Large V3 Turbo",
            }
        }
    }

    pub(crate) fn recovery_message(
        self,
        failure: ProviderFailure,
        switched: Result<bool, String>,
    ) -> String {
        let recovery = format!("{failure} {} transcribed this recording", self.name);
        match switched {
            Ok(true) => format!("{recovery} and is now your dictation model."),
            Ok(false) => format!("{recovery}. Uttr kept your selected model."),
            Err(error) => format!("{recovery}. Uttr could not save the model change. {error}"),
        }
    }
}

pub(crate) async fn retry_with_groq<F: Future<Output = Result<DictationTranscription>>>(
    primary: Result<DictationTranscription>,
    model: GroqFallback,
    samples: &[f32],
    retry: impl FnOnce(Vec<f32>) -> F,
) -> Result<(DictationTranscription, Option<ProviderFailure>)> {
    let error = match primary {
        Ok(result) => return Ok((result, None)),
        Err(error) => error,
    };
    let Some(&failure) = error.downcast_ref::<ProviderFailure>() else {
        return Err(error);
    };
    let name = model.name;
    match retry(samples.to_vec()).await {
        Ok(DictationTranscription::NoSpeech) => Ok((DictationTranscription::NoSpeech, None)),
        Ok(DictationTranscription::Text(text)) if !text.trim().is_empty() => {
            Ok((DictationTranscription::Text(text), Some(failure)))
        }
        Ok(_) => anyhow::bail!("{failure} {name} returned no text for this recording."),
        Err(retry_error) => {
            anyhow::bail!("{failure} The retry with {name} failed. {retry_error}")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::future::ready;

    #[tokio::test]
    async fn primary_success_silence_and_non_provider_errors_do_not_retry() {
        for primary in [
            Ok(DictationTranscription::Text("First result".into())),
            Ok(DictationTranscription::NoSpeech),
            Err(anyhow::anyhow!("Groq failed")),
            Err(anyhow::anyhow!("Transcription cancelled")),
        ] {
            let result = retry_with_groq(
                primary,
                GroqFallback::for_recording(false),
                &[],
                |_| async { panic!("Unexpected Groq retry") },
            )
            .await;
            if let Ok((_, notice)) = result {
                assert!(notice.is_none());
            }
        }
    }

    #[tokio::test]
    async fn declined_openai_request_only_reports_recovery_for_usable_groq_text() {
        let model = GroqFallback::for_recording(true);
        assert_eq!(model.id, GROQ_MODEL_WHISPER_LARGE_V3);
        let failure = ProviderFailure::OpenAi(DirectTranscriptionErrorKind::AuthFailed);
        for retry in [
            Ok(DictationTranscription::Text("   ".into())),
            Err(anyhow::anyhow!("Groq timed out")),
        ] {
            let error = retry_with_groq(Err(failure.into()), model, &[0.2], |_| ready(retry))
                .await
                .err()
                .expect("A failed or empty retry cannot switch models");
            let message = error.to_string();
            assert!(message.contains("OpenAI rejected the API key"));
            assert!(message.contains(model.name));
        }
        assert!(model
            .recovery_message(failure, Ok(false))
            .contains("kept your selected model"));
        assert!(model
            .recovery_message(failure, Err("disk full".into()))
            .contains("could not save"));
    }
}
