use crate::managers::history::{
    is_safe_recording_file_name, HistoryCursor, HistoryEntry, HistoryManager, HistoryPreview,
    MeetingPage, MeetingPlayback,
};
use std::sync::Arc;
use tauri::{AppHandle, Manager, State};

#[tauri::command]
#[specta::specta]
pub async fn get_dictation_history(
    history_manager: State<'_, Arc<HistoryManager>>,
) -> Result<Vec<HistoryPreview>, String> {
    history_manager
        .get_dictation_history()
        .map_err(|e| e.to_string())
}

#[tauri::command]
#[specta::specta]
pub async fn get_meeting_history(
    history_manager: State<'_, Arc<HistoryManager>>,
    cursor: Option<HistoryCursor>,
) -> Result<MeetingPage, String> {
    history_manager
        .get_meeting_history(cursor)
        .map_err(|e| e.to_string())
}

#[tauri::command]
#[specta::specta]
pub async fn get_history_entry(
    history_manager: State<'_, Arc<HistoryManager>>,
    id: i64,
) -> Result<Option<HistoryEntry>, String> {
    history_manager
        .get_entry_by_id(id)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
#[specta::specta]
pub async fn copy_latest_transcript(
    app: AppHandle,
    history_manager: State<'_, Arc<HistoryManager>>,
) -> Result<bool, String> {
    let entry = history_manager
        .get_latest_entry()
        .map_err(|e| e.to_string())?;
    let Some(text) = entry.as_ref().and_then(crate::tray::last_transcript_text) else {
        return Ok(false);
    };
    // The title bar must never simulate a paste into the focused window.
    crate::clipboard::copy_text_for_manual_paste(text, &app)?;
    Ok(true)
}

#[tauri::command]
#[specta::specta]
pub async fn toggle_history_entry_saved(
    _app: AppHandle,
    history_manager: State<'_, Arc<HistoryManager>>,
    id: i64,
) -> Result<(), String> {
    history_manager
        .toggle_saved_status(id)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
#[specta::specta]
pub async fn get_audio_file_path(
    _app: AppHandle,
    history_manager: State<'_, Arc<HistoryManager>>,
    file_name: String,
) -> Result<String, String> {
    if !is_safe_recording_file_name(&file_name) {
        return Err("Invalid recording file name".to_string());
    }

    let path = history_manager.get_audio_file_path(&file_name);
    path.to_str()
        .ok_or_else(|| "Invalid file path".to_string())
        .map(|s| s.to_string())
}

#[tauri::command]
#[specta::specta]
pub async fn get_meeting_playback(app: AppHandle, id: i64) -> Option<MeetingPlayback> {
    app.state::<Arc<HistoryManager>>()
        .get_meeting_playback(id)
        .await
}

#[tauri::command]
#[specta::specta]
pub async fn delete_history_entry(
    _app: AppHandle,
    history_manager: State<'_, Arc<HistoryManager>>,
    id: i64,
) -> Result<(), String> {
    history_manager
        .delete_entry(id)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
#[specta::specta]
pub async fn update_history_limit(
    app: AppHandle,
    history_manager: State<'_, Arc<HistoryManager>>,
    limit: usize,
) -> Result<(), String> {
    let mut settings = crate::settings::get_settings(&app);
    settings.history_limit = limit;
    crate::settings::write_settings(&app, settings);

    history_manager
        .cleanup_old_entries()
        .map_err(|e| e.to_string())?;

    Ok(())
}

#[tauri::command]
#[specta::specta]
pub async fn update_recording_retention_period(
    app: AppHandle,
    history_manager: State<'_, Arc<HistoryManager>>,
    period: String,
) -> Result<(), String> {
    use crate::settings::RecordingRetentionPeriod;

    let retention_period = match period.as_str() {
        "never" => RecordingRetentionPeriod::Never,
        "preserve_limit" => RecordingRetentionPeriod::PreserveLimit,
        "days_3" | "days3" => RecordingRetentionPeriod::Days3,
        "weeks_2" | "weeks2" => RecordingRetentionPeriod::Weeks2,
        "months_3" | "months3" => RecordingRetentionPeriod::Months3,
        _ => return Err(format!("Invalid retention period: {}", period)),
    };

    let mut settings = crate::settings::get_settings(&app);
    settings.recording_retention_period = retention_period;
    crate::settings::write_settings(&app, settings);

    history_manager
        .cleanup_old_entries()
        .map_err(|e| e.to_string())?;

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::is_safe_recording_file_name;

    #[test]
    fn recording_file_names_must_be_wav_basenames() {
        assert!(is_safe_recording_file_name("uttr-2026-06-16.wav"));
        assert!(!is_safe_recording_file_name(""));
        assert!(!is_safe_recording_file_name("../uttr.wav"));
        assert!(!is_safe_recording_file_name("nested/uttr.wav"));
        assert!(!is_safe_recording_file_name("/tmp/uttr.wav"));
        assert!(!is_safe_recording_file_name("uttr.mp3"));
    }
}
