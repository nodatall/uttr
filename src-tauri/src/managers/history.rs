use anyhow::{bail, Result};
use chrono::{DateTime, Local, Utc};
use log::{debug, error, info};
use rusqlite::{params, Connection, OptionalExtension};
use rusqlite_migration::{Migrations, M};
use serde::{Deserialize, Serialize};
use specta::Type;
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use tauri::{AppHandle, Emitter, Manager};
use uuid::Uuid;

use crate::audio_toolkit::save_wav_file;
use crate::meeting_feed::MeetingRecording;

/// Database migrations for transcription history.
/// Each migration is applied in order. The library tracks which migrations
/// have been applied using SQLite's user_version pragma.
///
/// Note: For users upgrading from tauri-plugin-sql, migrate_from_tauri_plugin_sql()
/// converts the old _sqlx_migrations table tracking to the user_version pragma,
/// ensuring migrations don't re-run on existing databases.
static MIGRATIONS: &[M] = &[
    M::up(
        "CREATE TABLE IF NOT EXISTS transcription_history (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            file_name TEXT NOT NULL,
            timestamp INTEGER NOT NULL,
            saved BOOLEAN NOT NULL DEFAULT 0,
            title TEXT NOT NULL,
            transcription_text TEXT NOT NULL
        );",
    ),
    M::up("ALTER TABLE transcription_history ADD COLUMN post_processed_text TEXT;"),
    M::up("ALTER TABLE transcription_history ADD COLUMN post_process_prompt TEXT;"),
    M::up(
        "ALTER TABLE transcription_history ADD COLUMN recording_source TEXT NOT NULL DEFAULT 'dictation';",
    ),
    M::up(
        "CREATE INDEX IF NOT EXISTS transcription_history_timestamp_idx
            ON transcription_history (timestamp DESC);",
    ),
    M::up(
        "CREATE INDEX IF NOT EXISTS transcription_history_unsaved_dictation_timestamp_idx
            ON transcription_history (timestamp DESC)
            WHERE saved = 0 AND recording_source != 'full_system_audio';",
    ),
];

#[derive(Clone, Debug, Serialize, Deserialize, Type)]
pub struct HistoryEntry {
    pub id: i64,
    pub file_name: String,
    pub timestamp: i64,
    pub saved: bool,
    pub title: String,
    pub transcription_text: String,
    pub post_processed_text: Option<String>,
    pub post_process_prompt: Option<String>,
    pub recording_source: String,
}

pub struct HistoryManager {
    app_handle: Option<AppHandle>,
    recordings_dir: PathBuf,
    db_path: PathBuf,
}

impl HistoryManager {
    pub fn new(app_handle: &AppHandle) -> Result<Self> {
        // Create recordings directory in app data dir
        let app_data_dir = app_handle.path().app_data_dir()?;
        let recordings_dir = app_data_dir.join("recordings");
        let db_path = app_data_dir.join("history.db");

        // Ensure recordings directory exists
        if !recordings_dir.exists() {
            fs::create_dir_all(&recordings_dir)?;
            debug!("Created recordings directory: {:?}", recordings_dir);
        }

        let manager = Self {
            app_handle: Some(app_handle.clone()),
            recordings_dir,
            db_path,
        };

        // Initialize database and run migrations synchronously
        manager.init_database()?;

        Ok(manager)
    }

    #[cfg(test)]
    pub(crate) fn new_for_test(root: &Path) -> Result<Self> {
        let recordings_dir = root.join("recordings");
        let db_path = root.join("history.db");
        fs::create_dir_all(&recordings_dir)?;

        let manager = Self {
            app_handle: None,
            recordings_dir,
            db_path,
        };
        manager.init_database()?;
        Ok(manager)
    }

    fn init_database(&self) -> Result<()> {
        info!("Initializing database at {:?}", self.db_path);

        let mut conn = Connection::open(&self.db_path)?;

        // Handle migration from tauri-plugin-sql to rusqlite_migration
        // tauri-plugin-sql used _sqlx_migrations table, rusqlite_migration uses user_version pragma
        self.migrate_from_tauri_plugin_sql(&conn)?;

        // Create migrations object and run to latest version
        let migrations = Migrations::new(MIGRATIONS.to_vec());

        // Validate migrations in debug builds
        #[cfg(debug_assertions)]
        migrations.validate().expect("Invalid migrations");

        // Get current version before migration
        let version_before: i32 =
            conn.pragma_query_value(None, "user_version", |row| row.get(0))?;
        debug!("Database version before migration: {}", version_before);

        // Apply any pending migrations
        migrations.to_latest(&mut conn)?;

        // Get version after migration
        let version_after: i32 = conn.pragma_query_value(None, "user_version", |row| row.get(0))?;

        if version_after > version_before {
            info!(
                "Database migrated from version {} to {}",
                version_before, version_after
            );
        } else {
            debug!("Database already at latest version {}", version_after);
        }

        Ok(())
    }

    /// Migrate from tauri-plugin-sql's migration tracking to rusqlite_migration's.
    /// tauri-plugin-sql used a _sqlx_migrations table, while rusqlite_migration uses
    /// SQLite's user_version pragma. This function checks if the old system was in use
    /// and sets the user_version accordingly so migrations don't re-run.
    fn migrate_from_tauri_plugin_sql(&self, conn: &Connection) -> Result<()> {
        // Check if the old _sqlx_migrations table exists
        let has_sqlx_migrations: bool = conn
            .query_row(
                "SELECT COUNT(*) > 0 FROM sqlite_master WHERE type='table' AND name='_sqlx_migrations'",
                [],
                |row| row.get(0),
            )
            .unwrap_or(false);

        if !has_sqlx_migrations {
            return Ok(());
        }

        // Check current user_version
        let current_version: i32 =
            conn.pragma_query_value(None, "user_version", |row| row.get(0))?;

        if current_version > 0 {
            // Already migrated to rusqlite_migration system
            return Ok(());
        }

        // Get the highest version from the old migrations table
        let old_version: i32 = conn
            .query_row(
                "SELECT COALESCE(MAX(version), 0) FROM _sqlx_migrations WHERE success = 1",
                [],
                |row| row.get(0),
            )
            .unwrap_or(0);

        if old_version > 0 {
            info!(
                "Migrating from tauri-plugin-sql (version {}) to rusqlite_migration",
                old_version
            );

            // Set user_version to match the old migration state
            conn.pragma_update(None, "user_version", old_version)?;

            // Optionally drop the old migrations table (keeping it doesn't hurt)
            // conn.execute("DROP TABLE IF EXISTS _sqlx_migrations", [])?;

            info!(
                "Migration tracking converted: user_version set to {}",
                old_version
            );
        }

        Ok(())
    }

    fn get_connection(&self) -> Result<Connection> {
        Ok(Connection::open(&self.db_path)?)
    }

    /// Save a transcription to history (both database and WAV file)
    pub async fn save_transcription(
        &self,
        audio_samples: Vec<f32>,
        transcription_text: String,
        post_processed_text: Option<String>,
        post_process_prompt: Option<String>,
        recording_source: &str,
    ) -> Result<i64> {
        self.save_recording(
            None,
            &audio_samples,
            transcription_text,
            post_processed_text,
            post_process_prompt,
            recording_source,
        )
        .await
    }

    pub(crate) async fn save_meeting(
        &self,
        recording: Option<MeetingRecording>,
        audio_samples: &[f32],
        transcription_text: String,
        summary: Option<String>,
        prompt: Option<String>,
    ) -> Result<i64> {
        self.save_recording(
            recording,
            audio_samples,
            transcription_text,
            summary,
            prompt,
            "full_system_audio",
        )
        .await
    }

    async fn save_recording(
        &self,
        recording: Option<MeetingRecording>,
        audio_samples: &[f32],
        transcription_text: String,
        post_processed_text: Option<String>,
        post_process_prompt: Option<String>,
        recording_source: &str,
    ) -> Result<i64> {
        let timestamp = Utc::now().timestamp();
        let file_name = match recording {
            Some(recording) => format!("meeting-{}.wav", recording.id),
            None => recording_file_name(timestamp),
        };
        let title = self.format_timestamp_title(timestamp);
        if !self.recordings_dir.symlink_metadata()?.is_dir() {
            bail!("invalid recordings directory");
        }
        let file_path = self.recordings_dir.join(&file_name);
        save_wav_file(file_path.clone(), audio_samples).await?;

        #[cfg(target_os = "macos")]
        if recording.is_some_and(|recording| recording.has_video) {
            let folder = file_path.with_extension("");
            let audio = file_path.clone();
            let muxed = tokio::task::spawn_blocking(move || {
                folder.symlink_metadata().is_ok_and(|m| m.is_dir())
                    && folder
                        .join("screen.mov")
                        .symlink_metadata()
                        .is_ok_and(|m| m.is_file())
                    && audio.symlink_metadata().is_ok_and(|m| m.is_file())
                    && crate::meeting_feed::mux(&folder, &audio)
            })
            .await;
            if !matches!(muxed, Ok(true)) {
                log::warn!("Could not combine meeting tracks. Keeping original media.");
            }
        }

        // Save to database
        let entry_id = match self.save_to_database(
            file_name,
            timestamp,
            title,
            transcription_text,
            post_processed_text,
            post_process_prompt,
            recording_source.to_string(),
        ) {
            Ok(entry_id) => entry_id,
            // Leave the WAV, video and feed recoverable together on DB failure.
            Err(save_error) if recording_source == "full_system_audio" => return Err(save_error),
            Err(save_error) => {
                if let Err(remove_error) = fs::remove_file(&file_path) {
                    error!(
                        "Failed to remove orphaned recording {:?} after history insert failed: {}",
                        file_path, remove_error
                    );
                }
                return Err(save_error);
            }
        };

        // The row and WAV are committed at this point. Retention cleanup is
        // maintenance and must not hide the rollback identity from callers.
        if let Err(cleanup_error) = self.cleanup_old_entries() {
            error!(
                "Failed to clean up old history entries after saving entry {}: {}",
                entry_id, cleanup_error
            );
        }

        // Emit history updated event
        if let Some(app_handle) = &self.app_handle {
            if let Err(e) = app_handle.emit("history-updated", ()) {
                error!("Failed to emit history-updated event: {}", e);
            }
        }

        Ok(entry_id)
    }

    fn save_to_database(
        &self,
        file_name: String,
        timestamp: i64,
        title: String,
        transcription_text: String,
        post_processed_text: Option<String>,
        post_process_prompt: Option<String>,
        recording_source: String,
    ) -> Result<i64> {
        let conn = self.get_connection()?;
        conn.execute(
            "INSERT INTO transcription_history (file_name, timestamp, saved, title, transcription_text, post_processed_text, post_process_prompt, recording_source) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![file_name, timestamp, false, title, transcription_text, post_processed_text, post_process_prompt, recording_source],
        )?;

        debug!("Saved transcription to database");
        Ok(conn.last_insert_rowid())
    }

    pub fn cleanup_old_entries(&self) -> Result<()> {
        let Some(app_handle) = &self.app_handle else {
            return Ok(());
        };
        let retention_period = crate::settings::get_recording_retention_period(app_handle);

        match retention_period {
            crate::settings::RecordingRetentionPeriod::Never => {
                // Don't delete anything
                return Ok(());
            }
            crate::settings::RecordingRetentionPeriod::PreserveLimit => {
                // Use the old count-based logic with history_limit
                let limit = crate::settings::get_history_limit(app_handle);
                return self.cleanup_by_count(limit);
            }
            _ => {
                // Use time-based logic
                return self.cleanup_by_time(retention_period);
            }
        }
    }

    fn delete_entries_and_files(&self, entries: &[(i64, String)]) -> Result<usize> {
        if entries.is_empty() {
            return Ok(0);
        }

        let conn = self.get_connection()?;
        let mut deleted_count = 0;

        for (id, file_name) in entries {
            // Delete database entry
            conn.execute(
                "DELETE FROM transcription_history WHERE id = ?1",
                params![id],
            )?;

            // Delete WAV file
            let file_path = self.recordings_dir.join(file_name);
            if file_path.exists() {
                if let Err(e) = fs::remove_file(&file_path) {
                    error!("Failed to delete WAV file {}: {}", file_name, e);
                } else {
                    debug!("Deleted old WAV file: {}", file_name);
                    deleted_count += 1;
                }
            }
        }

        Ok(deleted_count)
    }

    fn count_cleanup_candidates(conn: &Connection, limit: usize) -> Result<Vec<(i64, String)>> {
        // Count-based history retention applies only to normal dictations.
        // Meeting sessions are intentionally unbounded unless manually deleted.
        let mut stmt = conn.prepare(
            "SELECT id, file_name FROM transcription_history WHERE saved = 0 AND recording_source != 'full_system_audio' ORDER BY timestamp DESC"
        )?;

        let rows = stmt.query_map([], |row| {
            Ok((row.get::<_, i64>("id")?, row.get::<_, String>("file_name")?))
        })?;

        let mut entries: Vec<(i64, String)> = Vec::new();
        for row in rows {
            entries.push(row?);
        }

        Ok(if entries.len() > limit {
            entries[limit..].to_vec()
        } else {
            Vec::new()
        })
    }

    fn cleanup_by_count(&self, limit: usize) -> Result<()> {
        let conn = self.get_connection()?;
        let entries_to_delete = Self::count_cleanup_candidates(&conn, limit)?;

        if !entries_to_delete.is_empty() {
            let deleted_count = self.delete_entries_and_files(&entries_to_delete)?;

            if deleted_count > 0 {
                debug!("Cleaned up {} old history entries by count", deleted_count);
            }
        }

        Ok(())
    }

    fn time_cleanup_candidates(
        conn: &Connection,
        cutoff_timestamp: i64,
    ) -> Result<Vec<(i64, String)>> {
        // Time-based history retention applies only to normal dictations.
        // Meeting sessions are intentionally unbounded unless manually deleted.
        let mut stmt = conn.prepare(
            "SELECT id, file_name FROM transcription_history WHERE saved = 0 AND timestamp < ?1 AND recording_source != 'full_system_audio'",
        )?;

        let rows = stmt.query_map(params![cutoff_timestamp], |row| {
            Ok((row.get::<_, i64>("id")?, row.get::<_, String>("file_name")?))
        })?;

        let mut entries_to_delete: Vec<(i64, String)> = Vec::new();
        for row in rows {
            entries_to_delete.push(row?);
        }

        Ok(entries_to_delete)
    }

    fn cleanup_by_time(
        &self,
        retention_period: crate::settings::RecordingRetentionPeriod,
    ) -> Result<()> {
        let conn = self.get_connection()?;

        // Calculate cutoff timestamp (current time minus retention period)
        let now = Utc::now().timestamp();
        let cutoff_timestamp = match retention_period {
            crate::settings::RecordingRetentionPeriod::Days3 => now - (3 * 24 * 60 * 60), // 3 days in seconds
            crate::settings::RecordingRetentionPeriod::Weeks2 => now - (2 * 7 * 24 * 60 * 60), // 2 weeks in seconds
            crate::settings::RecordingRetentionPeriod::Months3 => now - (3 * 30 * 24 * 60 * 60), // 3 months in seconds (approximate)
            _ => unreachable!("Should not reach here"),
        };

        let entries_to_delete = Self::time_cleanup_candidates(&conn, cutoff_timestamp)?;

        let deleted_count = self.delete_entries_and_files(&entries_to_delete)?;

        if deleted_count > 0 {
            debug!(
                "Cleaned up {} old history entries based on retention period",
                deleted_count
            );
        }

        Ok(())
    }

    pub async fn get_history_entries(&self) -> Result<Vec<HistoryEntry>> {
        let conn = self.get_connection()?;
        let mut stmt = conn.prepare(
            "SELECT id, file_name, timestamp, saved, title, transcription_text, post_processed_text, post_process_prompt, recording_source FROM transcription_history ORDER BY timestamp DESC"
        )?;

        let rows = stmt.query_map([], |row| {
            Ok(HistoryEntry {
                id: row.get("id")?,
                file_name: row.get("file_name")?,
                timestamp: row.get("timestamp")?,
                saved: row.get("saved")?,
                title: row.get("title")?,
                transcription_text: row.get("transcription_text")?,
                post_processed_text: row.get("post_processed_text")?,
                post_process_prompt: row.get("post_process_prompt")?,
                recording_source: row.get("recording_source")?,
            })
        })?;

        let mut entries = Vec::new();
        for row in rows {
            entries.push(row?);
        }

        Ok(entries)
    }

    pub fn get_latest_entry(&self) -> Result<Option<HistoryEntry>> {
        let conn = self.get_connection()?;
        Self::get_latest_entry_with_conn(&conn)
    }

    fn get_latest_entry_with_conn(conn: &Connection) -> Result<Option<HistoryEntry>> {
        let mut stmt = conn.prepare(
            "SELECT id, file_name, timestamp, saved, title, transcription_text, post_processed_text, post_process_prompt, recording_source
             FROM transcription_history
             ORDER BY timestamp DESC
             LIMIT 1",
        )?;

        let entry = stmt
            .query_row([], |row| {
                Ok(HistoryEntry {
                    id: row.get("id")?,
                    file_name: row.get("file_name")?,
                    timestamp: row.get("timestamp")?,
                    saved: row.get("saved")?,
                    title: row.get("title")?,
                    transcription_text: row.get("transcription_text")?,
                    post_processed_text: row.get("post_processed_text")?,
                    post_process_prompt: row.get("post_process_prompt")?,
                    recording_source: row.get("recording_source")?,
                })
            })
            .optional()?;

        Ok(entry)
    }

    pub async fn toggle_saved_status(&self, id: i64) -> Result<()> {
        let conn = self.get_connection()?;

        // Get current saved status
        let current_saved: bool = conn.query_row(
            "SELECT saved FROM transcription_history WHERE id = ?1",
            params![id],
            |row| row.get("saved"),
        )?;

        let new_saved = !current_saved;

        conn.execute(
            "UPDATE transcription_history SET saved = ?1 WHERE id = ?2",
            params![new_saved, id],
        )?;

        debug!("Toggled saved status for entry {}: {}", id, new_saved);

        // Emit history updated event
        if let Some(app_handle) = &self.app_handle {
            if let Err(e) = app_handle.emit("history-updated", ()) {
                error!("Failed to emit history-updated event: {}", e);
            }
        }

        Ok(())
    }

    pub fn get_audio_file_path(&self, file_name: &str) -> PathBuf {
        self.recordings_dir.join(file_name)
    }

    pub async fn get_entry_by_id(&self, id: i64) -> Result<Option<HistoryEntry>> {
        let conn = self.get_connection()?;
        let mut stmt = conn.prepare(
            "SELECT id, file_name, timestamp, saved, title, transcription_text, post_processed_text, post_process_prompt, recording_source
             FROM transcription_history WHERE id = ?1",
        )?;

        let entry = stmt
            .query_row([id], |row| {
                Ok(HistoryEntry {
                    id: row.get("id")?,
                    file_name: row.get("file_name")?,
                    timestamp: row.get("timestamp")?,
                    saved: row.get("saved")?,
                    title: row.get("title")?,
                    transcription_text: row.get("transcription_text")?,
                    post_processed_text: row.get("post_processed_text")?,
                    post_process_prompt: row.get("post_process_prompt")?,
                    recording_source: row.get("recording_source")?,
                })
            })
            .optional()?;

        Ok(entry)
    }

    pub async fn get_meeting_playback(&self, id: i64) -> Option<MeetingPlayback> {
        let entry = self.get_entry_by_id(id).await.ok()??;
        if entry.recording_source != "full_system_audio" {
            return None;
        }
        let root = self.recordings_dir.clone();
        tokio::task::spawn_blocking(move || meeting_playback(&root, &entry.file_name))
            .await
            .ok()?
    }

    pub async fn delete_entry(&self, id: i64) -> Result<()> {
        self.delete_entry_and_audio(id, false)
    }

    /// Roll back a dictation save that lost a race with operation cancellation.
    /// Meeting entries are deliberately rejected so a dictation cancellation can
    /// never remove durable meeting history.
    pub fn rollback_dictation_entry(&self, id: i64) -> Result<()> {
        self.delete_entry_and_audio(id, true)
    }

    fn delete_entry_and_audio(&self, id: i64, require_dictation: bool) -> Result<()> {
        let conn = self.get_connection()?;
        delete_entry_and_audio_with_connection(&conn, &self.recordings_dir, id, require_dictation)?;

        debug!("Deleted history entry with id: {}", id);

        // Emit history updated event
        if let Some(app_handle) = &self.app_handle {
            if let Err(e) = app_handle.emit("history-updated", ()) {
                error!("Failed to emit history-updated event: {}", e);
            }
        }

        Ok(())
    }

    fn format_timestamp_title(&self, timestamp: i64) -> String {
        if let Some(utc_datetime) = DateTime::from_timestamp(timestamp, 0) {
            // Convert UTC to local timezone
            let local_datetime = utc_datetime.with_timezone(&Local);
            local_datetime.format("%B %e, %Y - %l:%M%p").to_string()
        } else {
            format!("Recording {}", timestamp)
        }
    }
}

fn delete_entry_and_audio_with_connection(
    conn: &Connection,
    recordings_dir: &Path,
    id: i64,
    require_dictation: bool,
) -> Result<()> {
    let entry: Option<(String, String)> = conn
        .query_row(
            "SELECT file_name, recording_source FROM transcription_history WHERE id = ?1",
            params![id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;

    if let Some((file_name, recording_source)) = entry {
        if require_dictation && recording_source == "full_system_audio" {
            bail!("refusing to roll back meeting history entry {id}");
        }

        if !recordings_dir.symlink_metadata()?.is_dir()
            || Path::new(&file_name)
                .file_name()
                .and_then(|name| name.to_str())
                != Some(&file_name)
            || !file_name.ends_with(".wav")
        {
            bail!("invalid recording file name");
        }
        if let Some(folder) = meeting_folder(recordings_dir, &file_name) {
            if recording_source != "full_system_audio" {
                bail!("refusing to remove meeting files for another source");
            }
            // remove_dir_all does not follow symlinks. Keep the row on I/O
            // errors so the user can retry, including after a partial delete.
            remove_if_present(fs::remove_dir_all(folder))?;
        } else if file_name.starts_with("meeting-") {
            bail!("invalid meeting recording name");
        }
        remove_if_present(fs::remove_file(recordings_dir.join(&file_name)))?;
    }

    conn.execute(
        "DELETE FROM transcription_history WHERE id = ?1",
        params![id],
    )?;
    Ok(())
}

fn remove_if_present(result: std::io::Result<()>) -> std::io::Result<()> {
    match result {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        other => other,
    }
}

#[derive(Serialize, Type)]
pub struct MeetingPlayback {
    video_path: Option<String>,
    audio_path: Option<String>,
    turns: Vec<MeetingTurn>,
}

#[derive(Serialize, Deserialize, Type)]
struct MeetingTurn {
    source: String,
    start_ms: u32,
    end_ms: u32,
    approximate: bool,
    text: String,
}

fn meeting_playback(root: &Path, file_name: &str) -> Option<MeetingPlayback> {
    let folder = meeting_folder(root, file_name)?;
    if !root.symlink_metadata().ok()?.is_dir() {
        return None;
    }
    let audio = root.join(file_name);
    let video = folder.join("recording.mp4");
    let events = folder.join("events.jsonl");
    let has_folder = folder.symlink_metadata().is_ok_and(|m| m.is_dir());
    let has_video = has_folder && video.symlink_metadata().is_ok_and(|m| m.is_file());
    let has_audio = audio.symlink_metadata().is_ok_and(|m| m.is_file());
    if !has_video && !has_audio {
        return None;
    }
    let turns = if has_folder && events.symlink_metadata().is_ok_and(|m| m.is_file()) {
        File::open(events)
            .map(read_meeting_turns)
            .unwrap_or_default()
    } else {
        Vec::new()
    };
    Some(MeetingPlayback {
        video_path: has_video.then(|| video.to_string_lossy().into_owned()),
        audio_path: has_audio.then(|| audio.to_string_lossy().into_owned()),
        turns,
    })
}

fn read_meeting_turns(file: File) -> Vec<MeetingTurn> {
    // Stream the feed, bounding even a damaged line. Only complete, final
    // speech events can supply timing. Media paths never come from the feed.
    let mut reader = BufReader::new(file);
    let mut line = Vec::new();
    let mut turns = Vec::new();
    loop {
        line.clear();
        if reader
            .by_ref()
            .take(256 * 1024)
            .read_until(b'\n', &mut line)
            .is_err()
            || !line.ends_with(b"\n")
        {
            break;
        }
        let Ok(event) = serde_json::from_slice::<serde_json::Value>(&line) else {
            continue;
        };
        if event["type"] != "transcript" || event["final"] != true {
            continue;
        }
        let Ok(turn) = serde_json::from_value::<MeetingTurn>(event) else {
            continue;
        };
        if matches!(turn.source.as_str(), "microphone" | "system_audio")
            && turn.start_ms < turn.end_ms
            && !turn.text.trim().is_empty()
        {
            turns.push(turn);
        }
    }
    turns.sort_by_key(|turn| turn.start_ms);
    turns
}

pub(crate) fn meeting_folder(recordings_dir: &Path, file_name: &str) -> Option<PathBuf> {
    let stem = file_name.strip_suffix(".wav")?;
    let id = stem.strip_prefix("meeting-")?;
    (Uuid::parse_str(id).ok()?.to_string() == id).then(|| recordings_dir.join(stem))
}

fn recording_file_name(timestamp: i64) -> String {
    format!("uttr-{}-{}.wav", timestamp, Uuid::new_v4())
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::{params, Connection};

    fn setup_conn() -> Connection {
        let conn = Connection::open_in_memory().expect("open in-memory db");
        conn.execute_batch(
            "CREATE TABLE transcription_history (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                file_name TEXT NOT NULL,
                timestamp INTEGER NOT NULL,
                saved BOOLEAN NOT NULL DEFAULT 0,
                title TEXT NOT NULL,
                transcription_text TEXT NOT NULL,
                post_processed_text TEXT,
                post_process_prompt TEXT,
                recording_source TEXT NOT NULL DEFAULT 'dictation'
            );",
        )
        .expect("create transcription_history table");
        conn
    }

    fn insert_entry(conn: &Connection, timestamp: i64, text: &str, post_processed: Option<&str>) {
        insert_entry_with_source(conn, timestamp, text, post_processed, false, "dictation");
    }

    fn insert_entry_with_source(
        conn: &Connection,
        timestamp: i64,
        text: &str,
        post_processed: Option<&str>,
        saved: bool,
        recording_source: &str,
    ) {
        conn.execute(
            "INSERT INTO transcription_history (file_name, timestamp, saved, title, transcription_text, post_processed_text, post_process_prompt, recording_source)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                format!("uttr-{}.wav", timestamp),
                timestamp,
                saved,
                format!("Recording {}", timestamp),
                text,
                post_processed,
                Option::<String>::None,
                recording_source
            ],
        )
        .expect("insert history entry");
    }

    #[tokio::test]
    async fn database_insert_failure_removes_newly_written_audio() {
        let root = tempfile::tempdir().expect("create history root");
        let manager = HistoryManager::new_for_test(root.path()).expect("create history manager");
        manager
            .get_connection()
            .expect("open history database")
            .execute("DROP TABLE transcription_history", [])
            .expect("remove history table");

        assert!(manager
            .save_transcription(
                vec![0.05; 1_600],
                "must not leave an orphaned wav".to_string(),
                None,
                None,
                "dictation",
            )
            .await
            .is_err());
        assert_eq!(
            fs::read_dir(root.path().join("recordings"))
                .expect("read recordings directory")
                .count(),
            0
        );
    }

    #[tokio::test]
    async fn meeting_playback_uses_only_the_saved_meetings_final_speech_and_media() {
        let root = tempfile::tempdir().unwrap();
        let manager = HistoryManager::new_for_test(root.path()).unwrap();
        let file = format!("meeting-{}.wav", Uuid::new_v4());
        let audio = manager.get_audio_file_path(&file);
        let folder = audio.with_extension("");
        fs::create_dir(&folder).unwrap();
        fs::write(&audio, b"audio").unwrap();
        fs::write(folder.join("recording.mp4"), b"video").unwrap();
        let row = |name: &str, source: &str| {
            manager
                .save_to_database(
                    name.into(),
                    1,
                    String::new(),
                    String::new(),
                    None,
                    None,
                    source.into(),
                )
                .unwrap()
        };
        for id in [
            0,
            row(&file, "dictation"),
            row(&format!("../{file}"), "full_system_audio"),
            row("meeting-other.wav", "full_system_audio"),
        ] {
            assert!(manager.get_meeting_playback(id).await.is_none());
        }
        let id = row(&file, "full_system_audio");
        let mut events = String::from("malformed\n");
        let turn = serde_json::json!({"type":"transcript","final":true,"source":"microphone","text":"first","start_ms":10,"end_ms":200,"approximate":false});
        for fields in [
            serde_json::json!({"source":"system_audio","text":"second","start_ms":1250,"end_ms":1800,"approximate":true}),
            serde_json::json!({"type":"image","path":"../../other"}),
            serde_json::json!({"final":false}),
            serde_json::json!({"source":"other"}),
            serde_json::json!({"start_ms":-1}),
            serde_json::json!({"start_ms":201}),
            serde_json::json!({"end_ms":u64::MAX}),
            serde_json::json!({}),
        ] {
            let mut event = turn.clone();
            event
                .as_object_mut()
                .unwrap()
                .extend(fields.as_object().unwrap().clone());
            events.push_str(&format!("{event}\n"));
        }
        events.push_str(&turn.to_string()); // Missing newline at an interrupted write.
        fs::write(folder.join("events.jsonl"), events).unwrap();
        let playback = manager.get_meeting_playback(id).await.unwrap();
        assert_eq!(playback.audio_path.as_deref(), audio.to_str());
        assert_eq!(
            playback.video_path.as_deref(),
            folder.join("recording.mp4").to_str()
        );
        assert_eq!(playback.turns.len(), 2);
        assert_eq!(playback.turns[0].text, "first");
        assert!(playback.turns[1].approximate);
    }

    #[cfg(unix)]
    #[test]
    fn meeting_playback_rejects_links_and_keeps_regular_wav_fallback() {
        use std::os::unix::fs::symlink;
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("recordings");
        let file = format!("meeting-{}.wav", Uuid::new_v4());
        let folder = root.join(&file).with_extension("");
        fs::create_dir_all(&folder).unwrap();
        let audio = root.join(&file);
        fs::write(&audio, b"audio").unwrap();
        let alias = temp.path().join("alias");
        symlink(&root, &alias).unwrap();
        assert!(meeting_playback(&alias, &file).is_none());
        symlink(&audio, folder.join("recording.mp4")).unwrap();
        let outside = temp.path().join("outside");
        fs::write(&outside, br#"{"type":"transcript","final":true,"source":"microphone","text":"outside","start_ms":10,"end_ms":200,"approximate":false}
"#).unwrap();
        symlink(&outside, folder.join("events.jsonl")).unwrap();
        let playback = meeting_playback(&root, &file).unwrap();
        assert!(playback.video_path.is_none() && playback.turns.is_empty());
        fs::remove_file(&audio).unwrap();
        symlink(&outside, &audio).unwrap();
        fs::rename(&folder, temp.path().join("old")).unwrap();
        fs::write(temp.path().join("recording.mp4"), b"outside").unwrap();
        symlink(temp.path(), &folder).unwrap();
        assert!(meeting_playback(&root, &file).is_none());
    }

    #[tokio::test]
    async fn meeting_insert_failure_preserves_audio_and_feed_for_recovery() {
        let root = tempfile::tempdir().unwrap();
        let manager = HistoryManager::new_for_test(root.path()).unwrap();
        let feed =
            crate::meeting_feed::MeetingFeed::start(&manager.recordings_dir, 0, None).unwrap();
        feed.finish(false);
        manager
            .get_connection()
            .unwrap()
            .execute("DROP TABLE transcription_history", [])
            .unwrap();
        assert!(manager
            .save_meeting(
                Some(feed.recording()),
                &[0.2; 1600],
                "meeting".into(),
                None,
                None
            )
            .await
            .is_err());
        let audio = feed.folder.with_extension("wav");
        assert_eq!(hound::WavReader::open(audio).unwrap().duration(), 1600);
        assert!(feed.folder.join("events.jsonl").exists());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn meeting_deletion_requires_an_exact_name_and_never_follows_links() {
        let root = tempfile::tempdir().unwrap();
        let manager = HistoryManager::new_for_test(root.path()).unwrap();
        let feed =
            crate::meeting_feed::MeetingFeed::start(&manager.recordings_dir, 0, None).unwrap();
        feed.finish(false);
        let unrelated = root.path().join("unrelated.wav");
        fs::write(&unrelated, b"keep").unwrap();
        let audio = feed.folder.with_extension("wav");
        std::os::unix::fs::symlink(&unrelated, &audio).unwrap();
        assert!(manager
            .save_meeting(Some(feed.recording()), &[0.2], "meeting".into(), None, None)
            .await
            .is_err());
        fs::remove_file(&audio).unwrap();

        let id = manager
            .save_meeting(Some(feed.recording()), &[0.2], "meeting".into(), None, None)
            .await
            .unwrap();
        let conn = manager.get_connection().unwrap();
        for invalid in ["../unrelated.wav", "meeting-unknown.wav"] {
            conn.execute(
                "UPDATE transcription_history SET file_name=?1 WHERE id=?2",
                params![invalid, id],
            )
            .unwrap();
            assert!(manager.delete_entry(id).await.is_err());
            assert!(feed.folder.exists() && audio.exists());
        }
        conn.execute(
            "UPDATE transcription_history SET file_name=?1 WHERE id=?2",
            params![audio.file_name().unwrap().to_str().unwrap(), id],
        )
        .unwrap();
        std::os::unix::fs::symlink(root.path(), feed.folder.join("redirect")).unwrap();
        manager.delete_entry(id).await.unwrap();
        assert!(!feed.folder.exists() && !audio.exists());
        assert_eq!(fs::read(&unrelated).unwrap(), b"keep");
    }

    #[test]
    fn dictation_rollback_deletes_exact_row_and_audio_but_refuses_meeting_history() {
        let conn = setup_conn();
        let recordings = tempfile::TempDir::new().expect("create recordings dir");

        insert_entry(&conn, 100, "cancelled dictation", None);
        let dictation_id = conn.last_insert_rowid();
        let dictation_audio = recordings.path().join("uttr-100.wav");
        fs::write(&dictation_audio, b"wav").expect("write dictation audio");

        delete_entry_and_audio_with_connection(&conn, recordings.path(), dictation_id, true)
            .expect("roll back dictation");

        let dictation_count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM transcription_history WHERE id = ?1",
                params![dictation_id],
                |row| row.get(0),
            )
            .expect("count dictation row");
        assert_eq!(dictation_count, 0);
        assert!(!dictation_audio.exists());

        insert_entry_with_source(
            &conn,
            200,
            "meeting transcript",
            Some("meeting summary"),
            false,
            "full_system_audio",
        );
        let meeting_id = conn.last_insert_rowid();
        let meeting_audio = recordings.path().join("uttr-200.wav");
        fs::write(&meeting_audio, b"wav").expect("write meeting audio");

        assert!(
            delete_entry_and_audio_with_connection(&conn, recordings.path(), meeting_id, true,)
                .is_err()
        );
        let meeting_count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM transcription_history WHERE id = ?1",
                params![meeting_id],
                |row| row.get(0),
            )
            .expect("count meeting row");
        assert_eq!(meeting_count, 1);
        assert!(meeting_audio.exists());
    }

    #[test]
    fn get_latest_entry_returns_newest_entry() {
        let conn = setup_conn();
        insert_entry(&conn, 100, "first", None);
        insert_entry(&conn, 200, "second", Some("processed"));

        let entry = HistoryManager::get_latest_entry_with_conn(&conn)
            .expect("fetch latest entry")
            .expect("entry exists");

        assert_eq!(entry.timestamp, 200);
        assert_eq!(entry.transcription_text, "second");
        assert_eq!(entry.post_processed_text.as_deref(), Some("processed"));
        assert_eq!(entry.recording_source, "dictation");
    }

    #[test]
    fn count_cleanup_candidates_ignore_meeting_sessions() {
        let conn = setup_conn();
        insert_entry_with_source(&conn, 100, "old dictation", None, false, "dictation");
        insert_entry_with_source(&conn, 200, "new dictation", None, false, "dictation");
        insert_entry_with_source(
            &conn,
            50,
            "old meeting",
            Some("old meeting summary"),
            false,
            "full_system_audio",
        );
        insert_entry_with_source(&conn, 25, "saved old dictation", None, true, "dictation");

        let entries_to_delete =
            HistoryManager::count_cleanup_candidates(&conn, 1).expect("fetch cleanup candidates");

        assert_eq!(entries_to_delete.len(), 1);
        assert_eq!(entries_to_delete[0].1, "uttr-100.wav");
    }

    #[test]
    fn time_cleanup_candidates_ignore_meeting_sessions() {
        let conn = setup_conn();
        insert_entry_with_source(&conn, 100, "old dictation", None, false, "dictation");
        insert_entry_with_source(
            &conn,
            90,
            "old meeting",
            Some("old meeting summary"),
            false,
            "full_system_audio",
        );
        insert_entry_with_source(&conn, 300, "new dictation", None, false, "dictation");

        let entries_to_delete =
            HistoryManager::time_cleanup_candidates(&conn, 200).expect("fetch cleanup candidates");

        assert_eq!(entries_to_delete.len(), 1);
        assert_eq!(entries_to_delete[0].1, "uttr-100.wav");
    }
}
