use crate::managers::model::{is_cloud_model_id, is_live_dictation_model, ModelInfo, ModelManager};
use crate::managers::transcription::TranscriptionManager;
use crate::settings::{get_settings, update_settings, write_settings};
use std::sync::Arc;
use tauri::{AppHandle, Emitter, State};

#[tauri::command]
#[specta::specta]
pub async fn get_available_models(
    model_manager: State<'_, Arc<ModelManager>>,
) -> Result<Vec<ModelInfo>, String> {
    Ok(model_manager.get_available_models())
}

#[tauri::command]
#[specta::specta]
pub async fn get_model_info(
    model_manager: State<'_, Arc<ModelManager>>,
    model_id: String,
) -> Result<Option<ModelInfo>, String> {
    Ok(model_manager.get_model_info(&model_id))
}

#[tauri::command]
#[specta::specta]
pub async fn download_model(
    model_manager: State<'_, Arc<ModelManager>>,
    model_id: String,
) -> Result<(), String> {
    model_manager
        .download_model(&model_id)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
#[specta::specta]
pub async fn delete_model(
    app_handle: AppHandle,
    model_manager: State<'_, Arc<ModelManager>>,
    transcription_manager: State<'_, Arc<TranscriptionManager>>,
    model_id: String,
) -> Result<(), String> {
    if is_cloud_model_id(&model_id) {
        return Err(
            "Cloud models cannot be deleted. Deselect them by switching to another model."
                .to_string(),
        );
    }

    // Never move an offline Cohere user onto the cloud default by deleting it.
    if matches!(
        model_id.as_str(),
        crate::managers::model::COHERE_MODEL_ID | crate::managers::model::COHERE_NANO_MODEL_ID
    ) && get_settings(&app_handle).selected_model == model_id
    {
        return Err("Switch to another model before deleting Cohere.".into());
    }

    // If deleting the active model, unload it and clear the setting
    let settings = get_settings(&app_handle);
    if settings.selected_model == model_id {
        transcription_manager
            .unload_model()
            .map_err(|e| format!("Failed to unload model: {}", e))?;

        let mut settings = get_settings(&app_handle);
        settings.selected_model = String::new();
        write_settings(&app_handle, settings);
    }

    model_manager
        .delete_model(&model_id)
        .map_err(|e| e.to_string())
}

#[tauri::command]
#[specta::specta]
pub async fn set_active_model(
    app_handle: AppHandle,
    model_manager: State<'_, Arc<ModelManager>>,
    transcription_manager: State<'_, Arc<TranscriptionManager>>,
    model_id: String,
) -> Result<(), String> {
    // Check if model exists and is available
    let model_info = model_manager
        .get_model_info(&model_id)
        .ok_or_else(|| format!("Model not found: {}", model_id))?;

    if !model_info.is_downloaded && !is_cloud_model_id(&model_id) {
        return Err(format!("Model not downloaded: {}", model_id));
    }

    // Model initialization (including MLX warmup) must not block the async runtime.
    let manager = Arc::clone(transcription_manager.inner());
    tauri::async_runtime::spawn_blocking(move || {
        select_dictation_model(&app_handle, &manager, model_id, None).map(|_| ())
    })
    .await
    .map_err(|error| error.to_string())?
}

/// A recovered dictation may replace its failed model only while that choice is still current.
pub(crate) fn select_dictation_model(
    app_handle: &AppHandle,
    transcription_manager: &TranscriptionManager,
    model_id: String,
    expected_model: Option<&str>,
) -> Result<bool, String> {
    static MODEL_SELECTION: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _selection = MODEL_SELECTION.lock().unwrap();
    if expected_model
        .is_some_and(|expected| get_settings(app_handle).dictation_model_id() != expected)
    {
        return Ok(false);
    }

    // Live dictation owns its connection. Keep the compatible engine for other jobs.
    let previous_engine = transcription_manager.get_current_model();
    let switched_engine =
        !is_live_dictation_model(&model_id) && previous_engine.as_deref() != Some(&model_id);
    if !is_live_dictation_model(&model_id) {
        transcription_manager
            .load_model(&model_id)
            .map_err(|e| e.to_string())?;
    }
    let (scribe, soniox) = update_settings(app_handle, |settings| {
        if settings.dictation_model_id() != model_id {
            transcription_manager.reset_groq_health();
        }
        settings.select_dictation_model(model_id);
        (
            settings.scribe_live_dictation,
            settings.soniox_live_dictation,
        )
    })
    .inspect_err(|_| {
        if switched_engine {
            let restore = match previous_engine {
                Some(id) => transcription_manager.load_model(&id),
                None => transcription_manager.unload_model(),
            };
            if let Err(restore_error) = restore {
                log::warn!(
                    "Could not restore the previous engine after settings save failed: {}",
                    restore_error
                );
                let _ = transcription_manager.unload_model();
            }
        }
    })?;
    for (setting, value) in [
        ("scribe_live_dictation", scribe),
        ("soniox_live_dictation", soniox),
    ] {
        let _ = app_handle.emit(
            "settings-changed",
            serde_json::json!({ "setting": setting, "value": value }),
        );
    }
    let _ = app_handle.emit("model-state-changed", ());

    Ok(true)
}

#[tauri::command]
#[specta::specta]
pub async fn get_current_model(app_handle: AppHandle) -> Result<String, String> {
    let settings = get_settings(&app_handle);
    Ok(settings.dictation_model_id().to_string())
}

#[tauri::command]
#[specta::specta]
pub async fn get_transcription_model_status(
    transcription_manager: State<'_, Arc<TranscriptionManager>>,
) -> Result<Option<String>, String> {
    Ok(transcription_manager.get_current_model())
}

#[tauri::command]
#[specta::specta]
pub async fn is_model_loading(
    transcription_manager: State<'_, Arc<TranscriptionManager>>,
) -> Result<bool, String> {
    // Check if transcription manager has a loaded model
    let current_model = transcription_manager.get_current_model();
    Ok(current_model.is_none())
}

#[tauri::command]
#[specta::specta]
pub async fn has_any_models_available(
    model_manager: State<'_, Arc<ModelManager>>,
) -> Result<bool, String> {
    let models = model_manager.get_available_models();
    Ok(models
        .iter()
        .any(|m| m.is_downloaded && !is_cloud_model_id(&m.id)))
}

#[tauri::command]
#[specta::specta]
pub async fn has_any_models_or_downloads(
    model_manager: State<'_, Arc<ModelManager>>,
) -> Result<bool, String> {
    let models = model_manager.get_available_models();
    // Return true if any models are downloaded OR if any downloads are in progress
    Ok(models
        .iter()
        .any(|m| m.is_downloaded && !is_cloud_model_id(&m.id)))
}

#[tauri::command]
#[specta::specta]
pub async fn cancel_download(
    model_manager: State<'_, Arc<ModelManager>>,
    model_id: String,
) -> Result<(), String> {
    model_manager
        .cancel_download(&model_id)
        .map_err(|e| e.to_string())
}
