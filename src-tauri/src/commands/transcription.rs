use crate::access::{
    bootstrap_install_state, get_install_access_snapshot, install_access_allows_premium_features,
    premium_feature_access_message, refresh_entitlement_state,
};
use crate::actions::finalize_transcription_output;
use crate::audio_toolkit::stage_audio_file;
use crate::byok_secrets::{load_groq_api_key, load_openai_api_key};
use crate::diagnostics::{report_byok_transcription_failure, report_missing_byok_api_key};
use crate::groq_client::{
    self, DirectTranscriptionProvider, ProxyTranscriptionMetadata, DIRECT_GROQ_UPLOAD_LIMIT_BYTES,
    PROXY_GROQ_UPLOAD_LIMIT_BYTES,
};
use crate::managers::model::{
    groq_api_model_name, is_cloud_model_id, openai_api_model_name, GROQ_MODEL_WHISPER_LARGE_V3,
};
use crate::managers::transcription::{stitch_transcription_text, TranscriptionManager};
use crate::settings::{get_settings, write_settings, ModelUnloadTimeout, SavedFileTranscription};
use once_cell::sync::Lazy;
use serde::Serialize;
use specta::Type;
use std::future::Future;
use std::path::Path;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex, OnceLock,
};
use tauri::{AppHandle, Emitter, State};

const FILE_TRANSCRIPTION_SAMPLE_RATE: usize = 16_000;
const FILE_TRANSCRIPTION_OVERLAP_SAMPLES: usize = FILE_TRANSCRIPTION_SAMPLE_RATE * 2;
const DIRECT_CHUNK_SAFETY_MARGIN_BYTES: usize = 1 * 1024 * 1024;
const PROXY_CHUNK_SAFETY_MARGIN_BYTES: usize = 4 * 1024 * 1024;
const FILE_TRANSCRIPTION_SOURCE: &str = "file_transcription";
const MAX_FILE_TRANSCRIPTION_HISTORY: usize = 5;

#[derive(Default)]
struct FileTranscriptionSignal {
    token: Arc<AtomicBool>,
    wake: tokio::sync::Notify,
}

static ACTIVE_FILE_TRANSCRIPTION: Lazy<Mutex<Option<Arc<FileTranscriptionSignal>>>> =
    Lazy::new(|| Mutex::new(None));

struct FileTranscriptionCancellation {
    signal: Arc<FileTranscriptionSignal>,
    // A failed read in a streaming body otherwise looks like a provider failure.
    read_error: Arc<OnceLock<String>>,
}

impl FileTranscriptionCancellation {
    fn begin() -> Result<Self, String> {
        let mut active = ACTIVE_FILE_TRANSCRIPTION.lock().unwrap();
        if active.is_some() {
            return Err("Another file transcription is already running.".to_string());
        }

        let signal = Arc::new(FileTranscriptionSignal::default());
        *active = Some(Arc::clone(&signal));
        Ok(Self {
            signal,
            read_error: Arc::default(),
        })
    }

    fn ensure_active(&self) -> Result<(), String> {
        if self.signal.token.load(Ordering::Acquire) {
            Err("Transcription cancelled".to_string())
        } else if let Some(error) = self.read_error.get() {
            Err(error.clone())
        } else {
            Ok(())
        }
    }

    async fn wait_for_request<T>(&self, request: impl Future<Output = T>) -> Result<T, String> {
        self.ensure_active()?;
        // Only one request runs at a time. notify_one also covers cancellation
        // between the check above and registering this wait.
        let output = tokio::select! {
            biased;
            _ = self.signal.wake.notified() => return Err("Transcription cancelled".into()),
            output = request => output,
        };
        self.ensure_active()?;
        Ok(output)
    }

    async fn run_import_io<T: Send + 'static>(
        &self,
        work: impl FnOnce(&AtomicBool) -> anyhow::Result<T> + Send + 'static,
    ) -> Result<T, String> {
        self.ensure_active()?;
        let token = Arc::clone(&self.signal.token);
        let result = tokio::task::spawn_blocking(move || work(&token)).await;
        self.ensure_active()?;
        result
            .map_err(|err| format!("Failed to import audio file: {err}"))?
            .map_err(|err| format!("Failed to import audio file: {err}"))
    }
}

impl Drop for FileTranscriptionCancellation {
    fn drop(&mut self) {
        // A blocking decode/read can outlive a dropped command future.
        self.signal.token.store(true, Ordering::Release);
        let mut active = ACTIVE_FILE_TRANSCRIPTION.lock().unwrap();
        if active
            .as_ref()
            .is_some_and(|signal| Arc::ptr_eq(signal, &self.signal))
        {
            *active = None;
        }
    }
}

pub fn request_file_transcription_cancel() {
    if let Some(signal) = ACTIVE_FILE_TRANSCRIPTION.lock().unwrap().as_ref() {
        signal.token.store(true, Ordering::Release);
        signal.wake.notify_one();
    }
}

#[derive(Serialize, Type)]
pub struct ModelLoadStatus {
    is_loaded: bool,
    current_model: Option<String>,
}

#[derive(Serialize, Debug, Clone, Type)]
pub struct FileTranscriptionResult {
    file_name: String,
    transcription_text: String,
    post_processed_text: Option<String>,
}

#[derive(Clone, Serialize)]
struct FileTranscriptionProgressEvent {
    percentage: u8,
    stage: String,
    current_chunk: Option<u32>,
    total_chunks: Option<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FileTranscriptionRoute {
    DirectGroq,
    DirectOpenAi,
    BackendProxy,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ChunkRange {
    start: usize,
    end: usize,
}

fn emit_file_transcription_progress(
    app: &AppHandle,
    percentage: u8,
    stage: impl Into<String>,
    current_chunk: Option<u32>,
    total_chunks: Option<u32>,
) {
    let _ = app.emit(
        "file-transcription-progress",
        FileTranscriptionProgressEvent {
            percentage,
            stage: stage.into(),
            current_chunk,
            total_chunks,
        },
    );
}

fn nonempty_groq_api_key(app: &AppHandle) -> Option<String> {
    let settings = get_settings(app);
    load_groq_api_key(app, &settings)
        .ok()
        .flatten()
        .map(|key| key.trim().to_string())
        .filter(|key| !key.is_empty())
}

fn nonempty_openai_api_key(app: &AppHandle) -> Option<String> {
    let settings = get_settings(app);
    load_openai_api_key(app, &settings)
        .ok()
        .flatten()
        .map(|key| key.trim().to_string())
        .filter(|key| !key.is_empty())
}

fn resolve_file_transcription_route(app: &AppHandle, model_id: &str) -> FileTranscriptionRoute {
    if openai_api_model_name(model_id).is_some() {
        return FileTranscriptionRoute::DirectOpenAi;
    }

    if nonempty_groq_api_key(app).is_some() {
        FileTranscriptionRoute::DirectGroq
    } else {
        FileTranscriptionRoute::BackendProxy
    }
}

fn resolve_file_transcription_model_id(selected_model: &str) -> String {
    if is_cloud_model_id(selected_model) {
        selected_model.to_string()
    } else {
        GROQ_MODEL_WHISPER_LARGE_V3.to_string()
    }
}

fn safe_chunk_limit_bytes(route: FileTranscriptionRoute) -> usize {
    match route {
        FileTranscriptionRoute::DirectGroq => {
            DIRECT_GROQ_UPLOAD_LIMIT_BYTES.saturating_sub(DIRECT_CHUNK_SAFETY_MARGIN_BYTES)
        }
        FileTranscriptionRoute::DirectOpenAi => groq_client::DIRECT_OPENAI_UPLOAD_LIMIT_BYTES
            .saturating_sub(DIRECT_CHUNK_SAFETY_MARGIN_BYTES),
        FileTranscriptionRoute::BackendProxy => {
            PROXY_GROQ_UPLOAD_LIMIT_BYTES.saturating_sub(PROXY_CHUNK_SAFETY_MARGIN_BYTES)
        }
    }
}

fn max_chunk_samples(limit_bytes: usize) -> Result<usize, String> {
    if limit_bytes <= groq_client::WAV_HEADER_BYTES {
        return Err("Configured Groq upload limit is too small for audio chunks.".to_string());
    }

    let samples = (limit_bytes - groq_client::WAV_HEADER_BYTES) / groq_client::WAV_BYTES_PER_SAMPLE;
    if samples <= FILE_TRANSCRIPTION_OVERLAP_SAMPLES {
        return Err(
            "Configured Groq upload limit leaves no room for file transcription chunks."
                .to_string(),
        );
    }

    Ok(samples)
}

fn plan_chunk_ranges(sample_count: usize, limit_bytes: usize) -> Result<Vec<ChunkRange>, String> {
    if sample_count == 0 {
        return Ok(Vec::new());
    }

    let chunk_samples = max_chunk_samples(limit_bytes)?;
    let mut ranges = Vec::new();
    let mut start = 0usize;

    while start < sample_count {
        let end = (start + chunk_samples).min(sample_count);
        ranges.push(ChunkRange { start, end });
        if end == sample_count {
            break;
        }

        let next_start = end.saturating_sub(FILE_TRANSCRIPTION_OVERLAP_SAMPLES);
        if next_start <= start {
            return Err(
                "Failed to plan file transcription chunks without overlap deadlock.".to_string(),
            );
        }
        start = next_start;
    }

    Ok(ranges)
}

fn chunk_unique_audio_seconds(chunk: ChunkRange, current_chunk: u32) -> u32 {
    let unique_start = if current_chunk == 1 {
        chunk.start
    } else {
        chunk
            .start
            .saturating_add(FILE_TRANSCRIPTION_OVERLAP_SAMPLES)
    };
    let unique_samples = chunk.end.saturating_sub(unique_start);
    if unique_samples == 0 {
        0
    } else {
        unique_samples.div_ceil(FILE_TRANSCRIPTION_SAMPLE_RATE) as u32
    }
}

fn updated_file_transcription_history(
    mut existing: Vec<SavedFileTranscription>,
    new_entry: SavedFileTranscription,
) -> Vec<SavedFileTranscription> {
    existing.retain(|entry| entry != &new_entry);
    existing.truncate(MAX_FILE_TRANSCRIPTION_HISTORY - 1);
    existing.insert(0, new_entry);
    existing
}

fn persist_file_transcription_history(app: &AppHandle, new_entry: Option<SavedFileTranscription>) {
    let mut settings = get_settings(app);
    settings.file_transcription_history = match new_entry {
        Some(entry) => {
            updated_file_transcription_history(settings.file_transcription_history, entry)
        }
        None => Vec::new(),
    };
    write_settings(app, settings);
}

async fn ensure_backend_install_token(app: &AppHandle) -> Result<String, String> {
    let settings = get_settings(app);
    if settings.install_token.trim().is_empty() {
        bootstrap_install_state(app).await?;
    } else {
        refresh_entitlement_state(app).await?;
    }

    let refreshed = get_settings(app);
    if refreshed.install_token.trim().is_empty() {
        return Err("Install token is required for cloud transcription.".to_string());
    }

    Ok(refreshed.install_token)
}

fn sync_proxy_access_state(
    app: &AppHandle,
    trial_state: crate::settings::TrialState,
    access_state: crate::settings::AccessState,
    entitlement_state: crate::settings::EntitlementState,
) {
    let mut settings = get_settings(app);
    settings.anonymous_trial_state = trial_state;
    settings.access_state = access_state;
    settings.entitlement_state = entitlement_state;
    write_settings(app, settings);
}

async fn transcribe_chunk_with_groq(
    app: &AppHandle,
    route: FileTranscriptionRoute,
    model_id: &str,
    audio: groq_client::TranscriptionAudio<'_>,
    cancellation: &FileTranscriptionCancellation,
    install_token: Option<&str>,
    selected_language: &str,
    translate_to_english: bool,
    audio_seconds: u32,
    current_chunk: u32,
    total_chunks: u32,
) -> Result<String, String> {
    let sample_count = audio.sample_count();
    match route {
        FileTranscriptionRoute::DirectGroq => {
            let groq_model = groq_api_model_name(model_id)
                .ok_or_else(|| format!("Unknown Groq model id: {}", model_id))?;
            let api_key = match nonempty_groq_api_key(app) {
                Some(api_key) => api_key,
                None => {
                    let settings = get_settings(app);
                    let error = report_missing_byok_api_key(
                        &settings,
                        DirectTranscriptionProvider::Groq,
                        model_id,
                        sample_count,
                        "Groq API key is required for direct file transcription.",
                    );
                    return Err(error.to_string());
                }
            };
            let request_started = std::time::Instant::now();
            match groq_client::transcribe_samples_direct(
                &api_key,
                groq_model,
                audio,
                selected_language,
                translate_to_english,
                |_| {},
            )
            .await
            {
                Ok(text) => Ok(text),
                Err(error) => {
                    cancellation.ensure_active()?;
                    let settings = get_settings(app);
                    report_byok_transcription_failure(
                        &settings,
                        model_id,
                        sample_count,
                        request_started.elapsed(),
                        &error,
                    );
                    Err(error.to_string())
                }
            }
        }
        FileTranscriptionRoute::DirectOpenAi => {
            let openai_model = openai_api_model_name(model_id)
                .ok_or_else(|| format!("Unknown OpenAI model id: {}", model_id))?;
            let api_key = match nonempty_openai_api_key(app) {
                Some(api_key) => api_key,
                None => {
                    let settings = get_settings(app);
                    let error = report_missing_byok_api_key(
                        &settings,
                        DirectTranscriptionProvider::OpenAi,
                        model_id,
                        sample_count,
                        "OpenAI API key is required for direct file transcription.",
                    );
                    return Err(error.to_string());
                }
            };
            let request_started = std::time::Instant::now();
            match groq_client::transcribe_samples_direct_openai(
                &api_key,
                openai_model,
                audio,
                selected_language,
                translate_to_english,
            )
            .await
            {
                Ok(text) => Ok(text),
                Err(error) => {
                    cancellation.ensure_active()?;
                    let settings = get_settings(app);
                    report_byok_transcription_failure(
                        &settings,
                        model_id,
                        sample_count,
                        request_started.elapsed(),
                        &error,
                    );
                    Err(error.to_string())
                }
            }
        }
        FileTranscriptionRoute::BackendProxy => {
            let groq_model = groq_api_model_name(model_id)
                .ok_or_else(|| format!("Unknown Groq model id: {}", model_id))?;
            let result = groq_client::transcribe_samples_with_metadata(
                install_token
                    .ok_or_else(|| {
                        "Install token is required for backend file transcription.".to_string()
                    })?
                    .trim(),
                groq_model,
                audio,
                selected_language,
                translate_to_english,
                ProxyTranscriptionMetadata {
                    source: Some(FILE_TRANSCRIPTION_SOURCE),
                    chunk_index: Some(current_chunk),
                    chunk_count: Some(total_chunks),
                    audio_seconds: Some(audio_seconds),
                },
            )
            .await
            .map_err(|error| error.to_message());
            if result.is_err() {
                cancellation.ensure_active()?;
            }
            let result = result?;
            sync_proxy_access_state(
                app,
                result.trial_state,
                result.access_state,
                result.entitlement_state,
            );
            Ok(result.text)
        }
    }
}

#[tauri::command]
#[specta::specta]
pub fn set_model_unload_timeout(app: AppHandle, timeout: ModelUnloadTimeout) {
    let mut settings = get_settings(&app);
    settings.model_unload_timeout = timeout;
    write_settings(&app, settings);
}

#[tauri::command]
#[specta::specta]
pub fn get_model_load_status(
    transcription_manager: State<Arc<TranscriptionManager>>,
) -> Result<ModelLoadStatus, String> {
    Ok(ModelLoadStatus {
        is_loaded: transcription_manager.is_model_loaded(),
        current_model: transcription_manager.get_current_model(),
    })
}

#[tauri::command]
#[specta::specta]
pub fn unload_model_manually(
    transcription_manager: State<Arc<TranscriptionManager>>,
) -> Result<(), String> {
    transcription_manager
        .unload_model()
        .map_err(|e| format!("Failed to unload model: {}", e))
}

#[tauri::command]
#[specta::specta]
pub fn clear_file_transcription_history(app: AppHandle) -> Result<(), String> {
    persist_file_transcription_history(&app, None);
    Ok(())
}

#[tauri::command]
#[specta::specta]
pub async fn transcribe_audio_file(
    app: AppHandle,
    _transcription_manager: State<'_, Arc<TranscriptionManager>>,
    path: String,
) -> Result<FileTranscriptionResult, String> {
    let access = refresh_entitlement_state(&app)
        .await
        .unwrap_or_else(|_| get_install_access_snapshot(&app));
    if !install_access_allows_premium_features(&access) {
        return Err(premium_feature_access_message().to_string());
    }

    let cancellation = FileTranscriptionCancellation::begin()?;
    emit_file_transcription_progress(&app, 5, "Importing audio file", None, None);

    let import_path = path.clone();
    let imported = cancellation
        .run_import_io(move |token| stage_audio_file(import_path, || token.load(Ordering::Acquire)))
        .await?;

    let file_name = Path::new(&path)
        .file_name()
        .and_then(|name| name.to_str())
        .map(|name| name.to_string())
        .unwrap_or_else(|| path.clone());

    let settings = get_settings(&app);
    let model_id = resolve_file_transcription_model_id(&settings.selected_model);
    let route = resolve_file_transcription_route(&app, &model_id);
    let chunk_limit_bytes = safe_chunk_limit_bytes(route);
    let chunks = plan_chunk_ranges(imported.sample_count(), chunk_limit_bytes)?;
    if chunks.is_empty() {
        return Err("The selected audio file did not contain any usable audio.".to_string());
    }
    let backend_install_token = if route == FileTranscriptionRoute::BackendProxy {
        Some(ensure_backend_install_token(&app).await?)
    } else {
        None
    };

    emit_file_transcription_progress(
        &app,
        12,
        format!("Preparing {}", file_name),
        None,
        Some(chunks.len() as u32),
    );

    let total_chunks = chunks.len() as u32;
    let mut stitched_transcription = String::new();
    let imported = Arc::new(Mutex::new(imported));

    for (index, chunk) in chunks.into_iter().enumerate() {
        cancellation.ensure_active()?;

        let current_chunk = (index + 1) as u32;
        let progress_percentage = 15u8.saturating_add(
            (((current_chunk - 1) as f32 / total_chunks as f32) * 70.0).round() as u8,
        );
        emit_file_transcription_progress(
            &app,
            progress_percentage.min(85),
            format!("Transcribing chunk {} of {}", current_chunk, total_chunks),
            Some(current_chunk),
            Some(total_chunks),
        );

        let file = Arc::clone(&imported);
        let token = Arc::clone(&cancellation.signal.token);
        let read_error = Arc::clone(&cancellation.read_error);
        let audio = groq_client::file_audio(chunk.start..chunk.end, token, move |range, token| {
            file.lock()
                .unwrap()
                .read_samples(range, || token.load(Ordering::Acquire))
                .inspect_err(|error| {
                    let _ = read_error.set(format!("Failed to import audio file: {error}"));
                })
        })?;
        cancellation.ensure_active()?;
        let request = transcribe_chunk_with_groq(
            &app,
            route,
            &model_id,
            audio,
            &cancellation,
            backend_install_token.as_deref(),
            &settings.selected_language,
            settings.translate_to_english,
            chunk_unique_audio_seconds(chunk, current_chunk),
            current_chunk,
            total_chunks,
        );
        // A successful proxy response also synchronizes trial and entitlement state.
        let chunk_text = if route == FileTranscriptionRoute::BackendProxy {
            request.await?
        } else {
            cancellation.wait_for_request(request).await??
        };

        cancellation.ensure_active()?;

        stitch_transcription_text(&mut stitched_transcription, &chunk_text);
    }
    drop(imported);

    emit_file_transcription_progress(&app, 90, "Stitching transcript", None, Some(total_chunks));
    emit_file_transcription_progress(
        &app,
        95,
        "Post-processing transcript",
        None,
        Some(total_chunks),
    );
    let finalized = cancellation
        .wait_for_request(finalize_transcription_output(
            &app,
            &settings,
            &stitched_transcription,
            settings.post_process_enabled,
            None,
        ))
        .await?;
    cancellation.ensure_active()?;
    emit_file_transcription_progress(
        &app,
        100,
        "Transcription complete",
        None,
        Some(total_chunks),
    );

    let result = FileTranscriptionResult {
        file_name: file_name.clone(),
        transcription_text: stitched_transcription,
        post_processed_text: finalized.post_processed_text.clone(),
    };

    cancellation.ensure_active()?;
    persist_file_transcription_history(
        &app,
        Some(SavedFileTranscription {
            file_name,
            transcription_text: result.transcription_text.clone(),
            post_processed_text: result.post_processed_text.clone(),
            source_path: Some(path),
        }),
    );

    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    static FILE_CANCEL_TEST_LOCK: Lazy<Mutex<()>> = Lazy::new(|| Mutex::new(()));

    #[tokio::test]
    async fn cancellation_during_import_discards_the_result_before_upload() {
        let _lock = FILE_CANCEL_TEST_LOCK.lock().unwrap();
        for fail in [false, true] {
            let cancellation = FileTranscriptionCancellation::begin().unwrap();
            let result = cancellation
                .run_import_io(move |token| {
                    request_file_transcription_cancel();
                    assert!(token.load(Ordering::Acquire));
                    anyhow::ensure!(!fail, "worker cancelled");
                    Ok(vec![0.5])
                })
                .await;
            assert_eq!(result.unwrap_err(), "Transcription cancelled");
        }
        let cancellation = FileTranscriptionCancellation::begin().unwrap();
        let worker_token = Arc::clone(&cancellation.signal.token);
        drop(cancellation);
        assert!(worker_token.load(Ordering::Acquire));
    }

    #[tokio::test]
    async fn cancellation_wakes_a_stalled_file_request_and_releases_the_slot() {
        let _lock = FILE_CANCEL_TEST_LOCK.lock().unwrap();
        let cancellation = FileTranscriptionCancellation::begin().unwrap();
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let task = tokio::spawn(async move {
            cancellation
                .wait_for_request(async move {
                    started_tx.send(()).unwrap();
                    std::future::pending::<()>().await
                })
                .await
        });

        started_rx.await.unwrap();
        request_file_transcription_cancel();
        let result = tokio::time::timeout(std::time::Duration::from_secs(2), task)
            .await
            .expect("cancel did not wake the file request")
            .unwrap();
        assert_eq!(result.unwrap_err(), "Transcription cancelled");

        let next = FileTranscriptionCancellation::begin().unwrap();
        assert_eq!(
            next.wait_for_request(async { "next" }).await.unwrap(),
            "next"
        );
    }

    #[tokio::test]
    async fn file_cancel_prevents_start_and_discards_simultaneous_completion() {
        let _lock = FILE_CANCEL_TEST_LOCK.lock().unwrap();
        let cancellation = FileTranscriptionCancellation::begin().unwrap();
        let result = cancellation
            .wait_for_request(async {
                request_file_transcription_cancel();
                "finalized"
            })
            .await;
        assert_eq!(result.unwrap_err(), "Transcription cancelled");
        let result = cancellation
            .wait_for_request(async { panic!("started after cancel") })
            .await;
        assert_eq!(result.unwrap_err(), "Transcription cancelled");
    }

    #[test]
    fn concurrent_file_transcription_cannot_replace_active_cancel_token() {
        let _lock = FILE_CANCEL_TEST_LOCK.lock().unwrap();
        let cancellation = FileTranscriptionCancellation::begin().unwrap();

        request_file_transcription_cancel();
        assert!(FileTranscriptionCancellation::begin().is_err());
        assert_eq!(
            cancellation.ensure_active(),
            Err("Transcription cancelled".to_string())
        );
    }

    #[test]
    fn backend_chunk_plan_stays_under_proxy_limit_and_uses_fewer_chunks() {
        let sample_count = FILE_TRANSCRIPTION_SAMPLE_RATE * 60 * 80;
        let direct_ranges = plan_chunk_ranges(
            sample_count,
            safe_chunk_limit_bytes(FileTranscriptionRoute::DirectGroq),
        )
        .unwrap();
        let proxy_ranges = plan_chunk_ranges(
            sample_count,
            safe_chunk_limit_bytes(FileTranscriptionRoute::BackendProxy),
        )
        .unwrap();
        assert!(proxy_ranges.len() < direct_ranges.len());
        for route in [
            FileTranscriptionRoute::DirectGroq,
            FileTranscriptionRoute::DirectOpenAi,
            FileTranscriptionRoute::BackendProxy,
        ] {
            let limit = safe_chunk_limit_bytes(route);
            let max = max_chunk_samples(limit).unwrap();
            for count in [max, max + 1, FILE_TRANSCRIPTION_SAMPLE_RATE * 7200] {
                let ranges = plan_chunk_ranges(count, limit).unwrap();
                assert_eq!(ranges.first().unwrap().start, 0);
                assert_eq!(ranges.last().unwrap().end, count);
                for pair in ranges.windows(2) {
                    assert_eq!(pair[0].end - pair[1].start, 32_000);
                }
                for range in ranges {
                    let bytes =
                        groq_client::estimate_wav_size_bytes(range.end - range.start).unwrap();
                    assert!(bytes <= limit);
                }
            }
        }
    }

    #[test]
    fn defaults_to_groq_large_v3_when_local_model_is_selected() {
        assert_eq!(
            resolve_file_transcription_model_id("parakeet-tdt-0.6b-v3"),
            GROQ_MODEL_WHISPER_LARGE_V3
        );
    }

    #[test]
    fn overlap_only_counts_once_for_usage_seconds() {
        let rate = FILE_TRANSCRIPTION_SAMPLE_RATE;
        let limit = groq_client::estimate_wav_size_bytes(rate * 20).unwrap();
        for (count, seconds, text) in [
            (rate * 30, vec![20, 10], "First two words stay"),
            (rate * 30 + 1, vec![20, 11], "First two words stay"),
            (rate * 38 + 1, vec![20, 18, 1], "First two words stay last"),
        ] {
            let chunks = plan_chunk_ranges(count, limit).unwrap();
            assert_eq!(chunks.len(), seconds.len());
            let responses = ["First two words", "Two words stay", "stay last"];
            let mut stitched = String::new();
            for (i, chunk) in chunks.into_iter().enumerate() {
                assert_eq!(
                    chunk_unique_audio_seconds(chunk, (i + 1) as u32),
                    seconds[i]
                );
                stitch_transcription_text(&mut stitched, responses[i]);
            }
            assert_eq!(stitched, text);
        }
    }

    #[test]
    fn file_history_removes_only_exact_matches_of_the_new_entry() {
        let new_entry = SavedFileTranscription {
            file_name: "notes.wav".to_string(),
            transcription_text: "hello".to_string(),
            post_processed_text: Some("Hello.".to_string()),
            source_path: Some("/tmp/notes.wav".to_string()),
        };
        let other_path = SavedFileTranscription {
            source_path: Some("/archive/notes.wav".to_string()),
            ..new_entry.clone()
        };
        let unprocessed = SavedFileTranscription {
            post_processed_text: None,
            ..new_entry.clone()
        };
        let existing = vec![
            other_path.clone(),
            new_entry.clone(),
            unprocessed.clone(),
            new_entry.clone(),
        ];

        let history = updated_file_transcription_history(existing, new_entry.clone());

        assert_eq!(history, vec![new_entry, other_path, unprocessed]);
    }

    #[test]
    fn newest_file_transcription_is_inserted_first_and_history_is_capped() {
        let existing = (0..5)
            .map(|index| SavedFileTranscription {
                file_name: format!("older-{}.wav", index),
                transcription_text: format!("older transcript {}", index),
                post_processed_text: None,
                source_path: Some(format!("/tmp/older-{}.wav", index)),
            })
            .collect::<Vec<_>>();

        let history = updated_file_transcription_history(
            existing,
            SavedFileTranscription {
                file_name: "new.wav".to_string(),
                transcription_text: "new transcript".to_string(),
                post_processed_text: Some("new transcript".to_string()),
                source_path: Some("/tmp/new.wav".to_string()),
            },
        );

        assert_eq!(history.len(), 5);
        assert_eq!(history[0].file_name, "new.wav");
        assert_eq!(history[0].source_path.as_deref(), Some("/tmp/new.wav"));
        assert_eq!(history[0].transcription_text, "new transcript");
        assert_eq!(
            history[0].post_processed_text.as_deref(),
            Some("new transcript")
        );
        assert_eq!(history[1].file_name, "older-0.wav");
        assert_eq!(history[4].file_name, "older-3.wav");
    }
}
