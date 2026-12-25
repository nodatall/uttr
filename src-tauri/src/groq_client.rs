use crate::access::backend_base_url;
use crate::settings::{AccessState, EntitlementState, TrialState};
use log::debug;
use once_cell::sync::Lazy;
use reqwest::{multipart, Client, StatusCode};
use serde::Deserialize;
use std::fmt;
use std::ops::Range;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use std::time::{Duration, Instant};

const GROQ_BASE_URL: &str = "https://api.groq.com/openai/v1";
const OPENAI_BASE_URL: &str = "https://api.openai.com/v1";
const OPENAI_DICTATION_PROMPT: &str = "Transcribe short desktop dictation accurately. The speaker may be quiet, fast, or mumbled. If speech is present, transcribe the spoken words verbatim with normal punctuation.";
const GROQ_REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const OPENAI_REQUEST_TIMEOUT: Duration = Duration::from_secs(45);
pub const WAV_HEADER_BYTES: usize = 44;
pub const WAV_BYTES_PER_SAMPLE: usize = 2;
pub const DIRECT_GROQ_UPLOAD_LIMIT_BYTES: usize = 25 * 1024 * 1024;
pub const DIRECT_OPENAI_UPLOAD_LIMIT_BYTES: usize = 25 * 1024 * 1024;
pub const PROXY_GROQ_UPLOAD_LIMIT_BYTES: usize = 100 * 1024 * 1024;
const PROXY_REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

static GROQ_HTTP_CLIENT: Lazy<Client> = Lazy::new(|| {
    Client::builder()
        .timeout(GROQ_REQUEST_TIMEOUT)
        .build()
        .expect("Failed to build Groq HTTP client")
});

static OPENAI_HTTP_CLIENT: Lazy<Client> = Lazy::new(|| {
    Client::builder()
        .timeout(OPENAI_REQUEST_TIMEOUT)
        .build()
        .expect("Failed to build OpenAI HTTP client")
});

static PROXY_HTTP_CLIENT: Lazy<Client> = Lazy::new(|| {
    Client::builder()
        .timeout(PROXY_REQUEST_TIMEOUT)
        .build()
        .expect("Failed to build proxy HTTP client")
});

#[derive(Debug, Deserialize)]
struct GroqTranscriptionResponse {
    text: String,
}

#[derive(Debug, Deserialize)]
struct OpenAiTranscriptionResponse {
    text: String,
}

#[derive(Debug, Deserialize)]
struct ProxyTranscriptionResponse {
    text: String,
    trial_state: TrialState,
    access_state: AccessState,
    entitlement_state: EntitlementState,
}

#[derive(Debug)]
pub enum ProxyTranscriptionError {
    Request(String),
    Status { status: StatusCode, body: String },
    Parse(String),
}

impl ProxyTranscriptionError {
    pub fn is_retryable(&self) -> bool {
        match self {
            ProxyTranscriptionError::Request(_) => true,
            ProxyTranscriptionError::Status { status, .. } => {
                status.is_server_error()
                    || *status == StatusCode::REQUEST_TIMEOUT
                    || *status == StatusCode::TOO_MANY_REQUESTS
            }
            ProxyTranscriptionError::Parse(_) => true,
        }
    }

    pub fn is_blocked(&self) -> bool {
        matches!(
            self,
            ProxyTranscriptionError::Status { status, .. } if *status == StatusCode::FORBIDDEN
        )
    }

    pub fn to_message(&self) -> String {
        match self {
            ProxyTranscriptionError::Request(message) => message.clone(),
            ProxyTranscriptionError::Status { status, body } => {
                format!("Backend transcription failed ({}): {}", status, body)
            }
            ProxyTranscriptionError::Parse(message) => message.clone(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DirectTranscriptionProvider {
    Groq,
    OpenAi,
}

impl DirectTranscriptionProvider {
    pub fn key(self) -> &'static str {
        match self {
            DirectTranscriptionProvider::Groq => "byok_groq",
            DirectTranscriptionProvider::OpenAi => "byok_openai",
        }
    }

    fn label(self) -> &'static str {
        match self {
            DirectTranscriptionProvider::Groq => "Groq",
            DirectTranscriptionProvider::OpenAi => "OpenAI",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DirectTranscriptionErrorKind {
    AuthFailed,
    RateLimited,
    QuotaExceeded,
    Provider4xx,
    Provider5xx,
    Timeout,
    NetworkError,
    ParseFailed,
    PayloadTooLarge,
    UnsupportedFeature,
    MissingApiKey,
    RequestFailed,
    Unknown,
}

impl DirectTranscriptionErrorKind {
    pub fn as_str(self) -> &'static str {
        match self {
            DirectTranscriptionErrorKind::AuthFailed => "auth_failed",
            DirectTranscriptionErrorKind::RateLimited => "rate_limited",
            DirectTranscriptionErrorKind::QuotaExceeded => "quota_exceeded",
            DirectTranscriptionErrorKind::Provider4xx => "provider_4xx",
            DirectTranscriptionErrorKind::Provider5xx => "provider_5xx",
            DirectTranscriptionErrorKind::Timeout => "timeout",
            DirectTranscriptionErrorKind::NetworkError => "network_error",
            DirectTranscriptionErrorKind::ParseFailed => "parse_failed",
            DirectTranscriptionErrorKind::PayloadTooLarge => "payload_too_large",
            DirectTranscriptionErrorKind::UnsupportedFeature => "unsupported_feature",
            DirectTranscriptionErrorKind::MissingApiKey => "missing_api_key",
            DirectTranscriptionErrorKind::RequestFailed => "request_failed",
            DirectTranscriptionErrorKind::Unknown => "unknown",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirectTranscriptionError {
    provider: DirectTranscriptionProvider,
    kind: DirectTranscriptionErrorKind,
    status: Option<StatusCode>,
    message: String,
}

impl DirectTranscriptionError {
    pub fn provider(&self) -> DirectTranscriptionProvider {
        self.provider
    }

    pub fn kind(&self) -> DirectTranscriptionErrorKind {
        self.kind
    }

    pub fn status_code(&self) -> Option<u16> {
        self.status.map(|status| status.as_u16())
    }

    pub fn missing_api_key(
        provider: DirectTranscriptionProvider,
        message: impl Into<String>,
    ) -> Self {
        Self::new(
            provider,
            DirectTranscriptionErrorKind::MissingApiKey,
            None,
            message,
        )
    }

    pub fn unsupported_feature(
        provider: DirectTranscriptionProvider,
        message: impl Into<String>,
    ) -> Self {
        Self::new(
            provider,
            DirectTranscriptionErrorKind::UnsupportedFeature,
            None,
            message,
        )
    }

    fn payload_too_large(
        provider: DirectTranscriptionProvider,
        message: impl Into<String>,
    ) -> Self {
        Self::new(
            provider,
            DirectTranscriptionErrorKind::PayloadTooLarge,
            None,
            message,
        )
    }

    fn parse(provider: DirectTranscriptionProvider, message: impl Into<String>) -> Self {
        Self::new(
            provider,
            DirectTranscriptionErrorKind::ParseFailed,
            None,
            message,
        )
    }

    fn request(provider: DirectTranscriptionProvider, error: reqwest::Error) -> Self {
        let kind = classify_request_error(&error);
        Self::new(
            provider,
            kind,
            None,
            format!("{} request failed.", provider.label()),
        )
    }

    fn status(provider: DirectTranscriptionProvider, status: StatusCode) -> Self {
        let kind = classify_status_error(status);
        Self::new(
            provider,
            kind,
            Some(status),
            format!("{} API request failed ({}).", provider.label(), status),
        )
    }

    fn new(
        provider: DirectTranscriptionProvider,
        kind: DirectTranscriptionErrorKind,
        status: Option<StatusCode>,
        message: impl Into<String>,
    ) -> Self {
        Self {
            provider,
            kind,
            status,
            message: message.into(),
        }
    }
}

impl fmt::Display for DirectTranscriptionError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for DirectTranscriptionError {}

pub fn classify_status_error(status: StatusCode) -> DirectTranscriptionErrorKind {
    match status.as_u16() {
        401 | 403 => DirectTranscriptionErrorKind::AuthFailed,
        413 => DirectTranscriptionErrorKind::PayloadTooLarge,
        429 => DirectTranscriptionErrorKind::RateLimited,
        402 => DirectTranscriptionErrorKind::QuotaExceeded,
        400..=499 => DirectTranscriptionErrorKind::Provider4xx,
        500..=599 => DirectTranscriptionErrorKind::Provider5xx,
        _ => DirectTranscriptionErrorKind::Unknown,
    }
}

fn classify_request_error(error: &reqwest::Error) -> DirectTranscriptionErrorKind {
    if error.is_timeout() {
        return DirectTranscriptionErrorKind::Timeout;
    }

    if error.is_connect() {
        return DirectTranscriptionErrorKind::NetworkError;
    }

    DirectTranscriptionErrorKind::RequestFailed
}

#[derive(Debug, Clone)]
pub struct ProxyTranscriptionResult {
    pub text: String,
    pub trial_state: TrialState,
    pub access_state: AccessState,
    pub entitlement_state: EntitlementState,
}

#[derive(Debug, Clone, Default)]
pub struct ProxyTranscriptionMetadata<'a> {
    pub source: Option<&'a str>,
    pub chunk_index: Option<u32>,
    pub chunk_count: Option<u32>,
    pub audio_seconds: Option<u32>,
}

pub(crate) fn normalize_language(language: &str) -> Option<&str> {
    match language {
        "" | "auto" => None,
        "zh-Hans" | "zh-Hant" => Some("zh"),
        _ => Some(language),
    }
}

pub fn estimate_wav_size_bytes(sample_count: usize) -> Result<usize, String> {
    let data_size = sample_count
        .checked_mul(WAV_BYTES_PER_SAMPLE)
        .ok_or_else(|| "Audio too large to encode as WAV".to_string())?;
    WAV_HEADER_BYTES
        .checked_add(data_size)
        .ok_or_else(|| "Audio too large to encode as WAV".to_string())
}

fn write_wav_header(wav: &mut Vec<u8>, wav_size: usize) {
    let data_size = wav_size - WAV_HEADER_BYTES;
    let riff_size = 36 + data_size;
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(riff_size as u32).to_le_bytes());
    wav.extend_from_slice(b"WAVE");
    wav.extend_from_slice(b"fmt ");
    wav.extend_from_slice(&16u32.to_le_bytes()); // PCM chunk size
    wav.extend_from_slice(&1u16.to_le_bytes()); // PCM format
    wav.extend_from_slice(&1u16.to_le_bytes()); // mono
    wav.extend_from_slice(&16000u32.to_le_bytes()); // sample rate
    wav.extend_from_slice(&(16000u32 * 2).to_le_bytes()); // byte rate
    wav.extend_from_slice(&2u16.to_le_bytes()); // block align
    wav.extend_from_slice(&16u16.to_le_bytes()); // bits per sample
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&(data_size as u32).to_le_bytes());
}

fn write_wav_samples(wav: &mut Vec<u8>, samples: &[f32]) {
    for &sample in samples {
        let sample_i16 = (sample.clamp(-1.0, 1.0) * i16::MAX as f32).round() as i16;
        wav.extend_from_slice(&sample_i16.to_le_bytes());
    }
}

pub(crate) enum TranscriptionAudio<'a> {
    Samples(&'a [f32]),
    File {
        sample_count: usize,
        body: reqwest::Body,
    },
}

impl<'a, T: AsRef<[f32]> + ?Sized> From<&'a T> for TranscriptionAudio<'a> {
    fn from(samples: &'a T) -> Self {
        Self::Samples(samples.as_ref())
    }
}

impl TranscriptionAudio<'_> {
    pub(crate) fn sample_count(&self) -> usize {
        match self {
            Self::Samples(samples) => samples.len(),
            Self::File { sample_count, .. } => *sample_count,
        }
    }

    fn timing_fields(&self) -> (&'static str, &'static str) {
        match self {
            Self::Samples(_) => ("encode_ms", "request_ms"),
            Self::File { .. } => ("stream_setup_ms", "request_with_encode_ms"),
        }
    }

    fn into_part(self) -> Result<multipart::Part, String> {
        let size = estimate_wav_size_bytes(self.sample_count())?;
        Ok(match self {
            Self::Samples(samples) => {
                let mut wav = Vec::with_capacity(size);
                write_wav_header(&mut wav, size);
                write_wav_samples(&mut wav, samples);
                multipart::Part::bytes(wav)
            }
            Self::File { body, .. } => multipart::Part::stream_with_length(body, size as u64),
        })
    }
}

// Pull one block at a time. A slow or abandoned request cannot queue more disk
// reads, and encoding never blocks the async runtime.
const UPLOAD_BLOCK_SAMPLES: usize = 128 * 1024;

pub(crate) fn file_audio(
    range: Range<usize>,
    token: Arc<AtomicBool>,
    read: impl FnMut(Range<usize>, &AtomicBool) -> anyhow::Result<Vec<f32>> + Send + 'static,
) -> Result<TranscriptionAudio<'static>, String> {
    if range.is_empty() {
        return Err("Invalid audio range".to_string());
    }
    let sample_count = range.len();
    let size = estimate_wav_size_bytes(sample_count)?;
    let blocks = futures_util::stream::try_unfold(
        (range.start, read, token),
        move |(start, mut read, token)| async move {
            anyhow::ensure!(!token.load(Ordering::Acquire), "Transcription cancelled");
            if start >= range.end {
                return Ok::<_, anyhow::Error>(None);
            }
            let end = (start + UPLOAD_BLOCK_SAMPLES).min(range.end);
            let (wav, read, token) = tokio::task::spawn_blocking(move || {
                let samples = read(start..end, &token)?;
                anyhow::ensure!(samples.len() == end - start, "Incomplete staged audio");
                let mut wav =
                    Vec::with_capacity(samples.len() * WAV_BYTES_PER_SAMPLE + WAV_HEADER_BYTES);
                if start == range.start {
                    write_wav_header(&mut wav, size);
                }
                write_wav_samples(&mut wav, &samples);
                Ok::<_, anyhow::Error>((wav, read, token))
            })
            .await??;
            // Cancellation may arrive during the last disk read or encoding.
            anyhow::ensure!(!token.load(Ordering::Acquire), "Transcription cancelled");
            Ok(Some((wav, (end, read, token))))
        },
    );
    Ok(TranscriptionAudio::File {
        sample_count,
        body: reqwest::Body::wrap_stream(blocks),
    })
}

async fn read_groq_response(
    response: reqwest::Response,
) -> Result<GroqTranscriptionResponse, DirectTranscriptionError> {
    let provider = DirectTranscriptionProvider::Groq;
    // Receiving a 2xx status does not guarantee the body arrived. Read it
    // separately so transport interruptions stay distinct from invalid JSON.
    let body = response.bytes().await.map_err(|error| {
        let kind = if error.is_timeout() {
            DirectTranscriptionErrorKind::Timeout
        } else {
            DirectTranscriptionErrorKind::NetworkError
        };
        DirectTranscriptionError::new(provider, kind, None, "Failed to receive Groq response.")
    })?;
    serde_json::from_slice(&body)
        .map_err(|_| DirectTranscriptionError::parse(provider, "Failed to parse Groq response."))
}

#[derive(Clone, Copy, Default)]
pub(crate) struct GroqLimits {
    pub daily_requests: Option<u32>,
    pub retry_at: Option<Instant>,
}

impl GroqLimits {
    fn from_response(
        status: StatusCode,
        headers: &reqwest::header::HeaderMap,
        now: Instant,
    ) -> Self {
        // Groq's request counters refer to requests per day. Retry-After
        // refers to the current 429 and is in seconds, not a reset date.
        let number = |name: &str| headers.get(name)?.to_str().ok()?.parse::<u32>().ok();
        let daily_requests = number("x-ratelimit-limit-requests");
        let retry_at = (status == StatusCode::TOO_MANY_REQUESTS).then(|| {
            let seconds = number("retry-after").unwrap_or(30).clamp(1, 86_400);
            log::warn!(
                "Groq rate limit: retry_after_s={seconds} daily_requests={daily_requests:?} remaining={:?}",
                number("x-ratelimit-remaining-requests")
            );
            now + Duration::from_secs(seconds.into())
        });
        Self {
            daily_requests,
            retry_at,
        }
    }
}

pub(crate) async fn transcribe_samples_direct<'a>(
    api_key: &str,
    model: &str,
    audio: impl Into<TranscriptionAudio<'a>>,
    selected_language: &str,
    translate_to_english: bool,
    observe_limits: impl FnOnce(GroqLimits),
) -> Result<String, DirectTranscriptionError> {
    let provider = DirectTranscriptionProvider::Groq;
    if api_key.trim().is_empty() {
        return Err(DirectTranscriptionError::missing_api_key(
            provider,
            "Groq API key is required. Unlock BYOK in Settings, save the key, and validate it there."
        ));
    }

    let prepare_started = Instant::now();
    let audio = audio.into();
    let sample_count = audio.sample_count();
    let (prepare_field, request_field) = audio.timing_fields();
    let file_part = audio
        .into_part()
        .map_err(|message| DirectTranscriptionError::payload_too_large(provider, message))?;
    let prepare_elapsed = prepare_started.elapsed();

    let endpoint = if translate_to_english {
        "audio/translations"
    } else {
        "audio/transcriptions"
    };
    let url = format!("{}/{}", GROQ_BASE_URL, endpoint);

    let file_part = file_part
        .file_name("uttr.wav")
        .mime_str("audio/wav")
        .map_err(|_| DirectTranscriptionError::parse(provider, "Failed to build audio payload."))?;

    let mut form = multipart::Form::new()
        .text("model", model.to_string())
        .part("file", file_part)
        .text("response_format", "json".to_string());

    if let Some(language) = normalize_language(selected_language) {
        form = form.text("language", language.to_string());
    }

    let request_started = Instant::now();
    let response = GROQ_HTTP_CLIENT
        .post(url)
        .bearer_auth(api_key.trim())
        .multipart(form)
        .send()
        .await
        .map_err(|error| DirectTranscriptionError::request(provider, error))?;
    let request_elapsed = request_started.elapsed();

    let status = response.status();
    observe_limits(GroqLimits::from_response(
        status,
        response.headers(),
        Instant::now(),
    ));
    if !status.is_success() {
        return Err(DirectTranscriptionError::status(provider, status));
    }

    let parse_started = Instant::now();
    let parsed = read_groq_response(response).await?;
    let parse_elapsed = parse_started.elapsed();

    debug!(
        "Groq direct transcription timing: model={}, samples={}, {prepare_field}={}, {request_field}={}, parse_ms={}",
        model,
        sample_count,
        prepare_elapsed.as_millis(),
        request_elapsed.as_millis(),
        parse_elapsed.as_millis()
    );

    Ok(parsed.text)
}

pub async fn transcribe_samples_direct_openai<'a>(
    api_key: &str,
    model: &str,
    audio: impl Into<TranscriptionAudio<'a>>,
    selected_language: &str,
    translate_to_english: bool,
) -> Result<String, DirectTranscriptionError> {
    let provider = DirectTranscriptionProvider::OpenAi;
    if api_key.trim().is_empty() {
        return Err(DirectTranscriptionError::missing_api_key(
            provider,
            "OpenAI API key is required. Add your OpenAI key in Settings -> API Keys.".to_string(),
        ));
    }

    if translate_to_english {
        return Err(DirectTranscriptionError::unsupported_feature(
            provider,
            "OpenAI GPT-4o transcription does not support Uttr's translate-to-English route yet.",
        ));
    }

    let prepare_started = Instant::now();
    let audio = audio.into();
    let sample_count = audio.sample_count();
    let (prepare_field, request_field) = audio.timing_fields();
    let file_part = audio
        .into_part()
        .map_err(|message| DirectTranscriptionError::payload_too_large(provider, message))?;
    let prepare_elapsed = prepare_started.elapsed();

    let file_part = file_part
        .file_name("uttr.wav")
        .mime_str("audio/wav")
        .map_err(|_| DirectTranscriptionError::parse(provider, "Failed to build audio payload."))?;

    let mut form = multipart::Form::new()
        .text("model", model.to_string())
        .part("file", file_part)
        .text("response_format", "json".to_string())
        .text("prompt", OPENAI_DICTATION_PROMPT.to_string());

    if let Some(language) = normalize_language(selected_language) {
        form = form.text("language", language.to_string());
    }

    let request_started = Instant::now();
    let response = OPENAI_HTTP_CLIENT
        .post(format!("{}/audio/transcriptions", OPENAI_BASE_URL))
        .bearer_auth(api_key.trim())
        .multipart(form)
        .send()
        .await
        .map_err(|error| DirectTranscriptionError::request(provider, error))?;
    let request_elapsed = request_started.elapsed();

    let status = response.status();
    if !status.is_success() {
        return Err(DirectTranscriptionError::status(provider, status));
    }

    let parse_started = Instant::now();
    let parsed: OpenAiTranscriptionResponse = response.json().await.map_err(|_| {
        DirectTranscriptionError::parse(provider, "Failed to parse OpenAI transcription response.")
    })?;
    let parse_elapsed = parse_started.elapsed();

    debug!(
        "OpenAI direct transcription timing: model={}, samples={}, {prepare_field}={}, {request_field}={}, parse_ms={}",
        model,
        sample_count,
        prepare_elapsed.as_millis(),
        request_elapsed.as_millis(),
        parse_elapsed.as_millis()
    );

    Ok(parsed.text)
}

pub async fn transcribe_samples_with_metadata<'a>(
    install_token: &str,
    model: &str,
    audio: impl Into<TranscriptionAudio<'a>>,
    selected_language: &str,
    translate_to_english: bool,
    metadata: ProxyTranscriptionMetadata<'_>,
) -> Result<ProxyTranscriptionResult, ProxyTranscriptionError> {
    if install_token.trim().is_empty() {
        return Err(ProxyTranscriptionError::Request(
            "Install token is required for cloud transcription.".to_string(),
        ));
    }

    let prepare_started = Instant::now();
    let audio = audio.into();
    let sample_count = audio.sample_count();
    let (prepare_field, request_field) = audio.timing_fields();
    let file_part = audio.into_part().map_err(ProxyTranscriptionError::Parse)?;
    let prepare_elapsed = prepare_started.elapsed();
    let mut form = multipart::Form::new()
        .text("model", model.to_string())
        .part(
            "file",
            file_part
                .file_name("uttr.wav")
                .mime_str("audio/wav")
                .map_err(|e| {
                    ProxyTranscriptionError::Parse(format!("Failed to build audio payload: {}", e))
                })?,
        )
        .text("response_format", "json".to_string())
        .text(
            "translate_to_english",
            if translate_to_english {
                "true"
            } else {
                "false"
            },
        );

    if let Some(source) = metadata.source {
        form = form.text("source", source.to_string());
    }
    if let Some(chunk_index) = metadata.chunk_index {
        form = form.text("chunk_index", chunk_index.to_string());
    }
    if let Some(chunk_count) = metadata.chunk_count {
        form = form.text("chunk_count", chunk_count.to_string());
    }
    if let Some(audio_seconds) = metadata.audio_seconds {
        form = form.text("audio_seconds", audio_seconds.to_string());
    }

    if let Some(language) = normalize_language(selected_language) {
        form = form.text("language", language.to_string());
    }

    let request_started = Instant::now();
    let response = PROXY_HTTP_CLIENT
        .post(format!("{}/api/transcribe/cloud", backend_base_url()))
        .header("install-token", install_token.trim())
        .multipart(form)
        .send()
        .await
        .map_err(|error| {
            ProxyTranscriptionError::Request(format!(
                "Backend transcription request failed: {}",
                error
            ))
        })?;
    let request_elapsed = request_started.elapsed();

    if !response.status().is_success() {
        let status = response.status();
        let body = response
            .text()
            .await
            .unwrap_or_else(|_| "Unable to read backend error response body".to_string());
        return Err(ProxyTranscriptionError::Status { status, body });
    }

    let parse_started = Instant::now();
    let parsed = response
        .json::<ProxyTranscriptionResponse>()
        .await
        .map_err(|error| {
            ProxyTranscriptionError::Parse(format!("Failed to parse backend response: {}", error))
        })?;
    let parse_elapsed = parse_started.elapsed();

    debug!(
        "Groq proxy transcription timing: model={}, samples={}, source={:?}, chunk_index={:?}, chunk_count={:?}, audio_seconds={:?}, {prepare_field}={}, {request_field}={}, parse_ms={}",
        model,
        sample_count,
        metadata.source,
        metadata.chunk_index,
        metadata.chunk_count,
        metadata.audio_seconds,
        prepare_elapsed.as_millis(),
        request_elapsed.as_millis(),
        parse_elapsed.as_millis()
    );

    Ok(ProxyTranscriptionResult {
        text: parsed.text,
        trial_state: parsed.trial_state,
        access_state: parsed.access_state,
        entitlement_state: parsed.entitlement_state,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use reqwest::StatusCode;

    async fn multipart_wav(audio: TranscriptionAudio<'_>) -> Vec<u8> {
        let form = multipart::Form::new().part("file", audio.into_part().unwrap());
        let end = format!("\r\n--{}--\r\n", form.boundary());
        let mut request = Client::builder()
            .no_proxy()
            .build()
            .unwrap()
            .post("http://localhost")
            .multipart(form)
            .build()
            .unwrap();
        let length = request.headers()[reqwest::header::CONTENT_LENGTH]
            .to_str()
            .unwrap()
            .parse::<usize>()
            .unwrap();
        let response: reqwest::Response =
            tauri::http::Response::new(request.body_mut().take().unwrap()).into();
        let bytes = response.bytes().await.unwrap();
        assert_eq!(bytes.len(), length);
        let start = bytes.windows(4).position(|b| b == b"\r\n\r\n").unwrap() + 4;
        bytes[start..]
            .strip_suffix(end.as_bytes())
            .unwrap()
            .to_vec()
    }

    #[tokio::test]
    async fn streamed_file_matches_in_memory_wav_including_partial_last_block() {
        let samples: Vec<_> = [-1.25, -0.5, 0.0, 0.5, 1.25, f32::NAN]
            .into_iter()
            .cycle()
            .take(UPLOAD_BLOCK_SAMPLES + 39)
            .collect();
        let range = 17..samples.len();
        let reference = multipart_wav((&samples[range.clone()]).into()).await;
        let audio = file_audio(range.clone(), Arc::default(), move |block, _| {
            assert!(block.len() <= UPLOAD_BLOCK_SAMPLES);
            Ok(samples[block].to_vec())
        })
        .unwrap();
        assert_eq!(audio.sample_count(), range.len());
        let uploaded = multipart_wav(audio).await;
        assert_eq!(
            uploaded.len(),
            estimate_wav_size_bytes(range.len()).unwrap()
        );
        assert_eq!(uploaded, reference);
    }

    #[tokio::test]
    async fn streamed_file_reads_on_demand_and_stops_on_failure() {
        use std::sync::atomic::AtomicUsize;

        let reads = Arc::new(AtomicUsize::new(0));
        let count = Arc::clone(&reads);
        let audio = file_audio(
            0..3 * UPLOAD_BLOCK_SAMPLES,
            Arc::default(),
            move |block, _| {
                anyhow::ensure!(count.fetch_add(1, Ordering::SeqCst) == 0, "cancelled");
                Ok(vec![0.0; block.len()])
            },
        )
        .unwrap();
        let TranscriptionAudio::File { body, .. } = audio else {
            unreachable!()
        };
        let mut response: reqwest::Response = tauri::http::Response::new(body).into();
        assert_eq!(reads.load(Ordering::SeqCst), 0);
        let block = response.chunk().await.unwrap().unwrap();
        assert_eq!(
            block.len(),
            estimate_wav_size_bytes(UPLOAD_BLOCK_SAMPLES).unwrap()
        );
        assert_eq!(reads.load(Ordering::SeqCst), 1);
        assert!(response.chunk().await.is_err());
        assert_eq!(reads.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn streamed_file_discards_the_final_block_if_cancelled_during_read() {
        let audio = file_audio(
            0..UPLOAD_BLOCK_SAMPLES + 7,
            Arc::default(),
            |block, token| {
                let samples = vec![0.0; block.len()];
                if block.start == UPLOAD_BLOCK_SAMPLES {
                    token.store(true, Ordering::Release);
                }
                Ok(samples)
            },
        )
        .unwrap();
        let TranscriptionAudio::File { body, .. } = audio else {
            unreachable!()
        };
        let mut response: reqwest::Response = tauri::http::Response::new(body).into();
        assert!(response.chunk().await.unwrap().is_some());
        assert!(response.chunk().await.is_err());
    }

    #[tokio::test]
    async fn interrupted_groq_body_is_a_network_failure_but_invalid_json_is_not() {
        let stream = futures_util::stream::iter([
            Ok(&b"{\"text\":"[..]),
            Err(std::io::Error::from(std::io::ErrorKind::ConnectionReset)),
        ]);
        let interrupted = reqwest::Body::wrap_stream(stream);
        for (body, expected) in [
            (interrupted, DirectTranscriptionErrorKind::NetworkError),
            (
                reqwest::Body::from("{\"text\":"),
                DirectTranscriptionErrorKind::ParseFailed,
            ),
        ] {
            let response = tauri::http::Response::new(body).into();
            let failure = read_groq_response(response).await.err().unwrap();
            assert_eq!(failure.kind(), expected);
        }
        let valid = tauri::http::Response::new(r#"{"text":"sample"}"#).into();
        assert_eq!(read_groq_response(valid).await.unwrap().text, "sample");
    }

    #[test]
    fn groq_daily_request_limit_and_retry_deadline_are_distinct() {
        let now = Instant::now();
        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert("x-ratelimit-limit-requests", "100".parse().unwrap());
        headers.insert("x-ratelimit-remaining-requests", "0".parse().unwrap());
        headers.insert("retry-after", "864".parse().unwrap());
        let success = GroqLimits::from_response(StatusCode::OK, &headers, now);
        assert_eq!(success.daily_requests, Some(100));
        assert_eq!(success.retry_at, None);
        for (value, wait) in [("864", 864), ("invalid", 30), ("0", 1), ("99000", 86400)] {
            headers.insert("retry-after", value.parse().unwrap());
            let limited = GroqLimits::from_response(StatusCode::TOO_MANY_REQUESTS, &headers, now);
            assert_eq!(limited.retry_at, Some(now + Duration::from_secs(wait)));
        }
    }

    #[test]
    fn direct_status_errors_are_classified_without_provider_body() {
        assert_eq!(
            classify_status_error(StatusCode::UNAUTHORIZED),
            DirectTranscriptionErrorKind::AuthFailed
        );
        assert_eq!(
            classify_status_error(StatusCode::TOO_MANY_REQUESTS),
            DirectTranscriptionErrorKind::RateLimited
        );
        assert_eq!(
            classify_status_error(StatusCode::PAYLOAD_TOO_LARGE),
            DirectTranscriptionErrorKind::PayloadTooLarge
        );
        assert_eq!(
            classify_status_error(StatusCode::INTERNAL_SERVER_ERROR),
            DirectTranscriptionErrorKind::Provider5xx
        );

        let sentinel = "transcript sk-test /Users/alice/secret https://example.test";
        let error = DirectTranscriptionError::status(
            DirectTranscriptionProvider::OpenAi,
            StatusCode::BAD_GATEWAY,
        );
        assert!(!error.to_string().contains(sentinel));
        assert_eq!(error.kind(), DirectTranscriptionErrorKind::Provider5xx);
        assert_eq!(error.status_code(), Some(502));
    }
}
