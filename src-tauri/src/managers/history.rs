use anyhow::{bail, Result};
use chrono::{DateTime, Local, Utc};
use log::{debug, error, info};
use rusqlite::{params, Connection, OptionalExtension};
use rusqlite_migration::{Migrations, M};
use serde::{Deserialize, Serialize};
use specta::Type;
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read};
use std::path::{Component, Path, PathBuf};
use tauri::{AppHandle, Emitter, Manager};
use uuid::Uuid;

use crate::audio_toolkit::audio::save_wav_file_owned;

mod meetings;
pub(crate) use meetings::{MeetingJob, MeetingText};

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
    M::up(
        "CREATE INDEX IF NOT EXISTS transcription_history_dictation_timestamp_idx
            ON transcription_history (timestamp DESC, id ASC)
            WHERE recording_source != 'full_system_audio';",
    ),
    M::up(
        "ALTER TABLE transcription_history ADD COLUMN meeting_status TEXT;
         CREATE TABLE meeting_drafts (
             file_name TEXT PRIMARY KEY, timestamp INTEGER NOT NULL, title TEXT NOT NULL,
             transcript TEXT NOT NULL, summary TEXT, prompt TEXT, status TEXT NOT NULL
         );
         CREATE INDEX unfinished_meetings ON transcription_history(id)
            WHERE instr(meeting_status, 'pending') > 0;",
    ),
];

const MEETING_HISTORY: &str = "SELECT id, file_name, timestamp, saved, title,
            substr(CASE WHEN post_process_prompt IN (?4, ?5) AND post_processed_text != ''
                        THEN post_processed_text ELSE transcription_text END, 1, 400) AS display_text,
            transcription_text != '' AS has_transcript,
            coalesce(post_processed_text, '') != '' AS has_summary, meeting_status
     FROM transcription_history
     WHERE recording_source = 'full_system_audio' AND timestamp <= ?1
       AND (timestamp < ?1 OR id > ?2)
     ORDER BY timestamp DESC, id ASC LIMIT ?3";

// Without statistics SQLite can prefer the all-sources timestamp index,
// walking every newer meeting before reaching the first dictation.
const DICTATION_HISTORY: &str = "SELECT id, file_name, timestamp, saved,
            coalesce(nullif(post_processed_text, ''), transcription_text) AS display_text
     FROM transcription_history INDEXED BY transcription_history_dictation_timestamp_idx
     WHERE recording_source != 'full_system_audio'
     ORDER BY timestamp DESC, id ASC LIMIT 20";

// Copy Last needs the highest id on ties. Restricting the timestamp lets
// SQLite read those ids backwards from the existing timestamp index.
const LATEST_ENTRY: &str = "SELECT id, file_name, timestamp, saved, title, transcription_text,
            post_processed_text, post_process_prompt, recording_source, meeting_status
     FROM transcription_history
     WHERE timestamp = (SELECT MAX(timestamp) FROM transcription_history)
     ORDER BY id DESC LIMIT 1";

#[derive(Clone, Copy, Debug, Serialize, Deserialize, Type, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum MeetingPart {
    Ready,
    Unavailable,
    Pending,
    Failed,
    Interrupted,
}

#[derive(Clone, Debug, Serialize, Deserialize, Type, PartialEq, Eq)]
pub struct MeetingStatus {
    pub audio: MeetingPart,
    pub transcript: MeetingPart,
    pub summary: MeetingPart,
    pub video: MeetingPart,
}

#[derive(Serialize, Type)]
pub struct HistoryPreview {
    id: i64,
    file_name: String,
    timestamp: i64,
    saved: bool,
    meeting_title: Option<String>,
    display_text: String,
    meeting: Option<MeetingStatus>,
}

#[derive(Serialize, Deserialize, Type, Clone, Copy)]
pub struct HistoryCursor {
    timestamp: i64,
    id: i64,
}

#[derive(Serialize, Type)]
pub struct MeetingPage {
    entries: Vec<HistoryPreview>,
    next: Option<HistoryCursor>,
}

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
    pub meeting: Option<MeetingStatus>,
    pub video_path: Option<String>,
}

pub struct HistoryManager {
    app_handle: Option<AppHandle>,
    recordings_dir: PathBuf,
    db_path: PathBuf,
    meetings: std::sync::Mutex<std::collections::HashMap<i64, tokio::sync::watch::Sender<bool>>>,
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
            meetings: Default::default(),
        };

        // Initialize database and run migrations synchronously
        manager.init_database()?;
        match manager.interrupted_stages() {
            Ok(paths) if !paths.is_empty() => {
                use tauri_plugin_dialog::{DialogExt, MessageDialogKind};
                let paths = paths
                    .iter()
                    .map(|path| path.display().to_string())
                    .collect::<Vec<_>>()
                    .join("\n");
                let message = format!(
                    "Uttr found unfinished meeting audio. Check these folders for audio.wav or the raw 16 kHz mono recording in mixed.f32le.\n\n{paths}"
                );
                app_handle
                    .dialog()
                    .message(message)
                    .title("Meeting interrupted")
                    .kind(MessageDialogKind::Warning)
                    .show(|_| {});
            }
            Err(error) => log::warn!("Could not check for interrupted meeting audio: {error}"),
            _ => {}
        }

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
            meetings: Default::default(),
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

        // Keep this optional index outside user_version so older builds can still open History.
        // Without it, sparse meeting pages walk every intervening dictation.
        if let Err(err) = conn.execute_batch(
            "CREATE INDEX IF NOT EXISTS transcription_history_meeting_timestamp_idx
                ON transcription_history (timestamp DESC, id ASC)
                WHERE recording_source = 'full_system_audio';",
        ) {
            log::warn!("Could not index meeting history: {err}");
        }

        if let Err(err) = self.recover_meetings(&mut conn) {
            log::warn!("Could not finish interrupted meetings: {err}");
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
        let timestamp = Utc::now().timestamp();
        let file_name = recording_file_name(timestamp);
        let title = self.format_timestamp_title(timestamp);
        if !self.recordings_dir.symlink_metadata()?.is_dir() {
            bail!("invalid recordings directory");
        }
        let file_path = self.recordings_dir.join(&file_name);
        save_wav_file_owned(file_path.clone(), audio_samples).await?;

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
            if let Err(e) = app_handle.emit("history-updated", entry_id) {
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
        // Count in the partial index, then read filenames only for the excess.
        // Keep both operations in one SQLite snapshot.
        let mut stmt = conn.prepare(
            "WITH unsaved AS (
                 SELECT id, file_name, timestamp FROM transcription_history
                 WHERE saved = 0 AND recording_source != 'full_system_audio'
             )
             SELECT id, file_name FROM unsaved ORDER BY timestamp ASC, id ASC
             LIMIT (SELECT max(count(*) - ?1, 0) FROM unsaved)",
        )?;

        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        let rows = stmt.query_map([limit], |row| {
            Ok((row.get::<_, i64>("id")?, row.get::<_, String>("file_name")?))
        })?;
        let mut entries = rows.collect::<rusqlite::Result<Vec<_>>>()?;
        // Preserve newest-first deletion order, including timestamp ties.
        entries.reverse();
        Ok(entries)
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

    pub fn get_dictation_history(&self) -> Result<Vec<HistoryPreview>> {
        let conn = self.get_connection()?;
        let mut stmt = conn.prepare(DICTATION_HISTORY)?;
        let rows = stmt.query_map([], |row| history_preview(row, None))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn get_meeting_history(&self, cursor: Option<HistoryCursor>) -> Result<MeetingPage> {
        const PAGE_SIZE: usize = 20;
        let conn = self.get_connection()?;
        // Read one extra row for navigation, without probing its media.
        let mut stmt = conn.prepare(MEETING_HISTORY)?;
        let after = cursor.unwrap_or(HistoryCursor {
            timestamp: i64::MAX,
            id: i64::MIN,
        });
        let mut rows = stmt.query(params![
            after.timestamp,
            after.id,
            PAGE_SIZE + 1,
            crate::meeting_title::RECAP_PROMPT,
            crate::meeting_title::CODEX_PROMPT,
        ])?;
        let mut entries = Vec::new();
        let mut next = None;
        while let Some(row) = rows.next()? {
            if entries.len() == PAGE_SIZE {
                next = entries.last().map(|entry: &HistoryPreview| HistoryCursor {
                    timestamp: entry.timestamp,
                    id: entry.id,
                });
                break;
            }
            let (status, _) = meeting_status(
                &self.recordings_dir,
                &row.get::<_, String>("file_name")?,
                row.get("has_transcript")?,
                row.get("has_summary")?,
                row.get("meeting_status")?,
            );
            entries.push(history_preview(row, Some(status))?);
        }
        Ok(MeetingPage { entries, next })
    }

    #[cfg(test)]
    pub async fn get_history_entries(&self) -> Result<Vec<HistoryEntry>> {
        let conn = self.get_connection()?;
        let mut stmt = conn.prepare(
            "SELECT id, file_name, timestamp, saved, title, transcription_text, post_processed_text, post_process_prompt, recording_source, meeting_status FROM transcription_history ORDER BY timestamp DESC"
        )?;

        let rows = stmt.query_map([], |row| history_entry(row, &self.recordings_dir))?;

        let mut entries = Vec::new();
        for row in rows {
            entries.push(row?);
        }

        Ok(entries)
    }

    pub fn get_latest_entry(&self) -> Result<Option<HistoryEntry>> {
        let conn = self.get_connection()?;
        self.get_latest_entry_with_conn(&conn)
    }

    fn get_latest_entry_with_conn(&self, conn: &Connection) -> Result<Option<HistoryEntry>> {
        let mut stmt = conn.prepare(LATEST_ENTRY)?;

        let entry = stmt
            .query_row([], |row| history_entry(row, &self.recordings_dir))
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
            if let Err(e) = app_handle.emit("history-updated", id) {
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
            "SELECT id, file_name, timestamp, saved, title, transcription_text, post_processed_text, post_process_prompt, recording_source, meeting_status
             FROM transcription_history WHERE id = ?1",
        )?;

        let entry = stmt
            .query_row([id], |row| history_entry(row, &self.recordings_dir))
            .optional()?;

        Ok(entry)
    }

    pub async fn get_meeting_playback(&self, id: i64) -> Option<MeetingPlayback> {
        let file_name: String = self.get_connection().ok()?.query_row(
            "SELECT file_name FROM transcription_history WHERE id = ?1 AND recording_source = 'full_system_audio'",
            [id], |row| row.get(0),
        ).ok()?;
        let root = self.recordings_dir.clone();
        tokio::task::spawn_blocking(move || meeting_playback(&root, &file_name))
            .await
            .ok()?
    }

    pub async fn delete_entry(&self, id: i64) -> Result<()> {
        let writer = self.meetings.lock().unwrap().get(&id).cloned();
        if let Some(cancel) = writer {
            cancel.send_replace(true);
            // Includes the feed fence, live summary and blocking native export.
            cancel.closed().await;
        }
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
            if let Err(e) = app_handle.emit("history-updated", id) {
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

fn history_preview(
    row: &rusqlite::Row<'_>,
    meeting: Option<MeetingStatus>,
) -> rusqlite::Result<HistoryPreview> {
    Ok(HistoryPreview {
        id: row.get("id")?,
        file_name: row.get("file_name")?,
        timestamp: row.get("timestamp")?,
        saved: row.get("saved")?,
        meeting_title: if meeting.is_some() {
            let title: String = row.get("title")?;
            // Unnamed meetings historically store a local timestamp as their title.
            // Recognize it even after a time zone change.
            (!title.is_empty()
                && chrono::NaiveDateTime::parse_from_str(&title, "%B %e, %Y - %l:%M%p").is_err())
            .then_some(title)
        } else {
            None
        },
        display_text: row.get("display_text")?,
        meeting,
    })
}

fn history_entry(row: &rusqlite::Row<'_>, root: &Path) -> rusqlite::Result<HistoryEntry> {
    let file_name: String = row.get("file_name")?;
    let recording_source: String = row.get("recording_source")?;
    let transcription_text: String = row.get("transcription_text")?;
    let post_processed_text: Option<String> = row.get("post_processed_text")?;
    let status = row.get("meeting_status")?;
    let (meeting, video) = if recording_source == "full_system_audio" {
        let (status, video) = meeting_status(
            root,
            &file_name,
            !transcription_text.is_empty(),
            post_processed_text
                .as_ref()
                .is_some_and(|text| !text.is_empty()),
            status,
        );
        (Some(status), video)
    } else {
        (None, None)
    };
    Ok(HistoryEntry {
        id: row.get("id")?,
        file_name,
        timestamp: row.get("timestamp")?,
        saved: row.get("saved")?,
        title: row.get("title")?,
        transcription_text,
        post_processed_text,
        post_process_prompt: row.get("post_process_prompt")?,
        recording_source,
        meeting,
        video_path: video.map(|path| path.to_string_lossy().into_owned()),
    })
}

pub(crate) fn is_safe_recording_file_name(file_name: &str) -> bool {
    let path = Path::new(file_name);
    let mut components = path.components();
    let is_single_normal_component =
        matches!(components.next(), Some(Component::Normal(_))) && components.next().is_none();

    !file_name.trim().is_empty()
        && is_single_normal_component
        && path.file_name().and_then(|name| name.to_str()) == Some(file_name)
        && path.extension().and_then(|extension| extension.to_str()) == Some("wav")
}

fn saved_video(folder: &Path) -> Option<PathBuf> {
    let video = folder.join("recording.mp4");
    (folder.symlink_metadata().is_ok_and(|m| m.is_dir())
        && video.symlink_metadata().is_ok_and(|m| m.is_file()))
    .then_some(video)
}

// The feed may have been unavailable at capture time. A saved WAV can
// stand alone, but only a canonical meeting folder can supply video or turns.
fn meeting_media(root: &Path, file_name: &str) -> (Option<PathBuf>, Option<PathBuf>) {
    if !root.symlink_metadata().is_ok_and(|m| m.is_dir()) || !is_safe_recording_file_name(file_name)
    {
        return (None, None);
    }
    let folder = meeting_folder(root, file_name);
    if file_name.starts_with("meeting-") && folder.is_none() {
        return (None, None);
    }
    let audio = root.join(file_name);
    let has_audio = audio.symlink_metadata().is_ok_and(|m| m.is_file());
    (
        has_audio.then_some(audio),
        folder.as_deref().and_then(saved_video),
    )
}

fn meeting_status(
    root: &Path,
    file_name: &str,
    has_transcript: bool,
    has_summary: bool,
    persisted: Option<String>,
) -> (MeetingStatus, Option<PathBuf>) {
    let (audio, video) = meeting_media(root, file_name);
    let part = |ready: bool| {
        if ready {
            MeetingPart::Ready
        } else {
            MeetingPart::Unavailable
        }
    };
    if let Some(mut status) =
        persisted.and_then(|json| serde_json::from_str::<MeetingStatus>(&json).ok())
    {
        status.audio = part(audio.is_some());
        if video.is_some() || status.video == MeetingPart::Ready {
            status.video = part(video.is_some());
        }
        return (status, video);
    }
    let status = MeetingStatus {
        audio: part(audio.is_some()),
        video: part(video.is_some()),
        transcript: part(has_transcript),
        summary: part(has_summary),
    };
    (status, video)
}

fn meeting_playback(root: &Path, file_name: &str) -> Option<MeetingPlayback> {
    let (audio, video) = meeting_media(root, file_name);
    if video.is_none() && audio.is_none() {
        return None;
    }
    let turns = meeting_folder(root, file_name)
        .filter(|folder| folder.symlink_metadata().is_ok_and(|m| m.is_dir()))
        .map(|folder| folder.join("events.jsonl"))
        .filter(|events| events.symlink_metadata().is_ok_and(|m| m.is_file()))
        .and_then(|events| File::open(events).ok())
        .map(read_meeting_turns)
        .unwrap_or_default();
    Some(MeetingPlayback {
        video_path: video.map(|path| path.to_string_lossy().into_owned()),
        audio_path: audio.map(|path| path.to_string_lossy().into_owned()),
        turns,
    })
}

fn read_meeting_turns(file: File) -> Vec<MeetingTurn> {
    // Stream the feed, bounding even a damaged line. Only complete, final
    // speech events can supply timing. Media paths never come from the feed.
    const MAX_LINE_BYTES: usize = 256 * 1024;
    let mut reader = BufReader::with_capacity(MAX_LINE_BYTES / 4, file);
    let mut line = Vec::new();
    let mut turns = Vec::new();
    loop {
        // "transcript" needs an 'n' or a JSON escape. Ignore 'n' in null
        // cursor coordinates. Skip only complete rows in this smaller buffer
        // so split and oversized rows still go through the bounded read.
        let buffered = reader.buffer();
        let candidate = memchr::memchr2_iter(b'n', b'\\', buffered)
            .find(|&i| !buffered[i..].starts_with(b"null"))
            .unwrap_or(buffered.len());
        if let Some(newline) = memchr::memrchr(b'\n', &buffered[..candidate]) {
            reader.consume(newline + 1);
        }
        line.clear();
        if reader
            .by_ref()
            .take(MAX_LINE_BYTES as u64)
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
    meeting_uuid(file_name)?;
    Some(recordings_dir.join(file_name.strip_suffix(".wav")?))
}

fn meeting_uuid(file_name: &str) -> Option<Uuid> {
    let stem = file_name.strip_suffix(".wav")?;
    let id = stem.strip_prefix("meeting-")?;
    let uuid = Uuid::parse_str(id).ok()?;
    (uuid.to_string() == id).then_some(uuid)
}

fn recording_file_name(timestamp: i64) -> String {
    format!("uttr-{}-{}.wav", timestamp, Uuid::new_v4())
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::{params, Connection};

    fn save_meeting(
        manager: &std::sync::Arc<HistoryManager>,
        audio: &crate::actions::MeetingWav,
        transcript: &str,
    ) -> Result<i64> {
        let text = MeetingText {
            transcript: transcript.into(),
            summary: None,
            prompt: None,
        };
        let status = MeetingStatus {
            audio: MeetingPart::Ready,
            transcript: MeetingPart::Pending,
            summary: MeetingPart::Unavailable,
            video: MeetingPart::Unavailable,
        };
        let job =
            manager.publish_meeting(audio, &text, status, &tokio::sync::watch::channel(false).0)?;
        job.finish_speech(&text, MeetingPart::Unavailable, MeetingPart::Unavailable)?;
        Ok(job.id)
    }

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
                recording_source TEXT NOT NULL DEFAULT 'dictation',
                meeting_status TEXT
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

    #[test]
    fn newest_dictations_use_index_after_fresh_install_and_upgrade() {
        for upgrade in [false, true] {
            let root = tempfile::tempdir().unwrap();
            let mut conn = Connection::open(root.path().join("history.db")).unwrap();
            if upgrade {
                Migrations::new(MIGRATIONS[..6].to_vec())
                    .to_latest(&mut conn)
                    .unwrap();
                insert_entry(&conn, 1, "legacy", None);
            }
            let manager = HistoryManager::new_for_test(root.path()).unwrap();
            let plan: String = conn
                .query_row(
                    &format!("EXPLAIN QUERY PLAN {DICTATION_HISTORY}"),
                    [],
                    |row| row.get(3),
                )
                .unwrap();
            assert!(
                plan.contains("transcription_history_dictation_timestamp_idx"),
                "{plan}"
            );
            let text = "full text ".repeat(100);
            for i in 1..=25 {
                insert_entry_with_source(
                    &conn,
                    100,
                    &text,
                    Some(if i == 2 { "processed" } else { "" }),
                    i == 1,
                    "dictation",
                );
            }
            insert_entry_with_source(&conn, 101, "meeting", None, false, "full_system_audio");
            let entries = manager.get_dictation_history().unwrap();
            assert_eq!(entries.len(), 20);
            assert!(entries[0].saved);
            assert_eq!(entries[0].display_text, text);
            assert_eq!(entries[1].display_text, "processed");
            for (i, entry) in entries.iter().enumerate() {
                assert_eq!(entry.id, i as i64 + 1 + i64::from(upgrade));
                assert!(entry.meeting.is_none());
            }
        }
    }

    #[test]
    fn meeting_pages_use_index_after_fresh_install_and_upgrade() {
        for upgrade in [false, true] {
            let root = tempfile::tempdir().unwrap();
            let mut conn = Connection::open(root.path().join("history.db")).unwrap();
            let previous = Migrations::new(MIGRATIONS[..8].to_vec());
            if upgrade {
                previous.to_latest(&mut conn).unwrap();
                insert_entry_with_source(&conn, 1, "legacy", None, false, "full_system_audio");
            }
            let manager = HistoryManager::new_for_test(root.path()).unwrap();
            previous.to_latest(&mut conn).unwrap();
            insert_entry_with_source(&conn, 1, "new", None, true, "full_system_audio");
            insert_entry(&conn, 2, "dictation", None);
            let plan: String = conn
                .query_row(
                    &format!("EXPLAIN QUERY PLAN {MEETING_HISTORY}"),
                    params![i64::MAX, i64::MIN, 21, "recap", "codex"],
                    |row| row.get(3),
                )
                .unwrap();
            assert!(
                plan.contains("transcription_history_meeting_timestamp_idx"),
                "{plan}"
            );
            let page = manager.get_meeting_history(None).unwrap();
            assert_eq!(page.entries.len(), 1 + usize::from(upgrade));
            assert_eq!(
                page.entries[0].display_text,
                if upgrade { "legacy" } else { "new" }
            );
        }
    }

    #[tokio::test]
    async fn meeting_pages_continue_across_ties_and_deleted_cursors() {
        let root = tempfile::tempdir().unwrap();
        let manager = HistoryManager::new_for_test(root.path()).unwrap();
        let conn = manager.get_connection().unwrap();
        let text = "🌏".repeat(800);
        for i in 0..41 {
            insert_entry_with_source(
                &conn,
                if i == 40 { 4 } else { 5 },
                &text,
                Some("Legacy summary"),
                false,
                "full_system_audio",
            );
        }
        let page = manager.get_meeting_history(None).unwrap();
        assert_eq!(page.entries.len(), 20);
        assert_eq!(page.entries[0].display_text.chars().count(), 400);
        assert_eq!(
            manager
                .get_entry_by_id(1)
                .await
                .unwrap()
                .unwrap()
                .transcription_text,
            text
        );
        let cursor = page.next.unwrap();
        assert_eq!(cursor.id, 20);
        manager.delete_entry(cursor.id).await.unwrap();
        let page = manager.get_meeting_history(Some(cursor)).unwrap();
        assert_eq!(page.entries[0].id, 21);
        assert_eq!(page.next.unwrap().id, 40);
        let last = manager.get_meeting_history(page.next).unwrap();
        assert_eq!(last.entries.len(), 1);
        assert_eq!(last.entries[0].id, 41);
        assert!(last.next.is_none());
    }

    #[test]
    fn rename_only_changes_meeting_titles() {
        let root = tempfile::tempdir().unwrap();
        let manager = HistoryManager::new_for_test(root.path()).unwrap();
        let conn = manager.get_connection().unwrap();
        insert_entry_with_source(&conn, 1, "Raw transcript", None, false, "full_system_audio");
        insert_entry_with_source(&conn, 2, "Private dictation", None, false, "dictation");
        assert!(manager.rename_meeting(2, "Wrong row").is_err());
        assert!(manager.rename_meeting(3, "Missing").is_err());
        manager.rename_meeting(1, "  Monday's review  ").unwrap();
        let page = manager.get_meeting_history(None).unwrap();
        assert_eq!(
            page.entries[0].meeting_title.as_deref(),
            Some("Monday's review")
        );
        assert_eq!(page.entries[0].display_text, "Raw transcript");
        assert_eq!(page.entries[0].timestamp, 1);
        manager.rename_meeting(1, "  ").unwrap();
        assert!(manager.get_meeting_history(None).unwrap().entries[0]
            .meeting_title
            .is_none());
    }

    #[tokio::test]
    async fn meeting_without_feed_uses_local_audio_independently_of_star_and_text() {
        let root = tempfile::tempdir().unwrap();
        let manager = std::sync::Arc::new(HistoryManager::new_for_test(root.path()).unwrap());
        let wav = crate::actions::MeetingWav::test_audio(root.path(), Uuid::new_v4(), &[0.1; 1600]);
        let id = save_meeting(&manager, &wav, "").unwrap();
        assert!(manager.get_meeting_history(None).unwrap().entries[0]
            .meeting_title
            .is_none());
        let status = MeetingStatus {
            audio: MeetingPart::Ready,
            transcript: MeetingPart::Unavailable,
            summary: MeetingPart::Unavailable,
            video: MeetingPart::Unavailable,
        };
        assert_eq!(
            manager.get_meeting_history(None).unwrap().entries[0]
                .meeting
                .as_ref(),
            Some(&status)
        );
        manager.toggle_saved_status(id).await.unwrap();
        let entry = manager.get_entry_by_id(id).await.unwrap().unwrap();
        assert!(entry.saved);
        assert_eq!(entry.meeting, Some(status));
        assert!(entry.video_path.is_none());
        let playback = manager.get_meeting_playback(id).await.unwrap();
        let audio = manager.get_audio_file_path(&entry.file_name);
        assert_eq!(playback.audio_path.as_deref(), audio.to_str());
        assert!(playback.video_path.is_none() && playback.turns.is_empty());
        fs::remove_file(audio).unwrap();
        assert!(manager.get_meeting_playback(id).await.is_none());
        assert_eq!(
            manager.get_meeting_history(None).unwrap().entries[0]
                .meeting
                .as_ref()
                .unwrap()
                .audio,
            MeetingPart::Unavailable
        );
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
        let entries = manager.get_history_entries().await.unwrap();
        for entry in &entries {
            let expected = (entry.id == id).then(|| folder.join("recording.mp4"));
            assert_eq!(
                entry.video_path.as_deref().map(Path::new),
                expected.as_deref()
            );
        }
        assert_eq!(
            entries
                .iter()
                .filter(|entry| entry
                    .meeting
                    .as_ref()
                    .is_some_and(|status| status.video == MeetingPart::Ready))
                .map(|entry| entry.id)
                .collect::<Vec<_>>(),
            vec![id]
        );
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

        #[cfg(unix)]
        {
            let video = folder.join("recording.mp4");
            fs::remove_file(&video).unwrap();
            std::os::unix::fs::symlink(&audio, video).unwrap();
            let entry = manager.get_entry_by_id(id).await.unwrap().unwrap();
            assert!(entry.video_path.is_none());
        }
    }

    #[test]
    fn meeting_playback_keeps_escaped_and_split_transcripts() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("events.jsonl");
        let cursor = r#"{"type":"cursor","x":null,"y":null}"#;
        let turn = r#"{"type":"transcript","final":true,"source":"microphone","text":"split","start_ms":1,"end_ms":2,"approximate":false}"#;
        let escaped = turn.replace('n', r"\u006e").replace("split", "escaped");
        let split = turn.replacen('{', r#"{"x":null,"#, 1);
        let prefix = format!("{cursor}\n{cursor}\n{escaped}\n{cursor}\n");
        // End the first buffer just before the 'n' in "transcript".
        let padding = " ".repeat(64 * 1024 - prefix.len() - split.find("nscript").unwrap());
        fs::write(&path, format!("{prefix}{padding}{split}\n")).unwrap();
        let turns = read_meeting_turns(File::open(&path).unwrap());
        assert_eq!(turns.len(), 2);
        assert_eq!(turns[0].text, "escaped");
        assert_eq!(turns[1].text, "split");
    }

    #[test]
    fn meeting_playback_stops_at_oversized_non_speech_rows() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("events.jsonl");
        let turn = r#"{"type":"transcript","final":true,"source":"microphone","text":"ok","start_ms":1,"end_ms":2,"approximate":false}"#;
        for (bytes, expected) in [(256 * 1024, 2), (256 * 1024 + 1, 1)] {
            let damaged = "x".repeat(bytes - 1);
            fs::write(&path, format!("{turn}\n{damaged}\n{turn}\n")).unwrap();
            assert_eq!(
                read_meeting_turns(File::open(&path).unwrap()).len(),
                expected
            );
        }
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
        let manager = std::sync::Arc::new(HistoryManager::new_for_test(root.path()).unwrap());
        let feed =
            crate::meeting_feed::MeetingFeed::start(&manager.recordings_dir, 0, None).unwrap();
        feed.finish(false);
        manager
            .get_connection()
            .unwrap()
            .execute("DROP TABLE transcription_history", [])
            .unwrap();
        let wav =
            crate::actions::MeetingWav::test_audio(root.path(), feed.recording().id, &[0.2; 1600]);
        assert!(save_meeting(&manager, &wav, "meeting").is_err());
        let audio = feed.folder.with_extension("wav");
        assert_eq!(hound::WavReader::open(audio).unwrap().duration(), 1600);
        assert!(feed.folder.join("events.jsonl").exists());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn meeting_deletion_requires_an_exact_name_and_never_follows_links() {
        let root = tempfile::tempdir().unwrap();
        let manager = std::sync::Arc::new(HistoryManager::new_for_test(root.path()).unwrap());
        let feed =
            crate::meeting_feed::MeetingFeed::start(&manager.recordings_dir, 0, None).unwrap();
        feed.finish(false);
        let unrelated = root.path().join("unrelated.wav");
        fs::write(&unrelated, b"keep").unwrap();
        let audio = feed.folder.with_extension("wav");
        std::os::unix::fs::symlink(&unrelated, &audio).unwrap();
        let wav = crate::actions::MeetingWav::test_audio(root.path(), feed.recording().id, &[0.2]);
        assert!(save_meeting(&manager, &wav, "meeting").is_err());
        fs::remove_file(&audio).unwrap();

        let id = save_meeting(&manager, &wav, "meeting").unwrap();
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
        let root = tempfile::tempdir().unwrap();
        let manager = HistoryManager::new_for_test(root.path()).unwrap();
        let conn = manager.get_connection().unwrap();
        assert!(manager.get_latest_entry_with_conn(&conn).unwrap().is_none());

        insert_entry(&conn, 100, "first", None);
        insert_entry(&conn, 200, "second", Some("processed"));
        let entry = manager
            .get_latest_entry_with_conn(&conn)
            .expect("fetch latest entry")
            .expect("entry exists");

        assert_eq!(entry.timestamp, 200);
        assert_eq!(entry.transcription_text, "second");
        assert_eq!(entry.post_processed_text.as_deref(), Some("processed"));
        assert_eq!(entry.recording_source, "dictation");

        // A failed dictation in the same second must block Copy Last and
        // survive a one-entry retention limit.
        insert_entry(&conn, 200, "", None);
        let latest = manager.get_latest_entry_with_conn(&conn).unwrap().unwrap();
        assert_eq!(latest.id, 3);
        assert!(latest.transcription_text.is_empty());
        let expired = HistoryManager::count_cleanup_candidates(&conn, 1).unwrap();
        assert_eq!(
            expired.iter().map(|(id, _)| *id).collect::<Vec<_>>(),
            [2, 1]
        );

        insert_entry_with_source(&conn, 200, "meeting", None, false, "full_system_audio");
        insert_entry(&conn, 100, "backdated", None);
        let mut stmt = conn.prepare(LATEST_ENTRY).unwrap();
        let id: i64 = stmt.query_row([], |row| row.get("id")).unwrap();
        assert_eq!(id, 4);
        assert_eq!(stmt.get_status(rusqlite::StatementStatus::FullscanStep), 0);
        assert_eq!(stmt.get_status(rusqlite::StatementStatus::Sort), 0);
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
    fn count_cleanup_preserves_order_and_only_counts_unsaved_dictations() {
        let mut conn = Connection::open_in_memory().unwrap();
        Migrations::new(MIGRATIONS.to_vec())
            .to_latest(&mut conn)
            .unwrap();
        insert_entry(&conn, 200, "first", None);
        insert_entry(&conn, 100, "backdated", None);
        insert_entry_with_source(&conn, 300, "meeting", None, false, "full_system_audio");
        insert_entry_with_source(&conn, 300, "saved", None, true, "dictation");
        insert_entry(&conn, 200, "second", None);
        insert_entry(&conn, 200, "third", None);

        let ids = |limit| {
            HistoryManager::count_cleanup_candidates(&conn, limit)
                .unwrap()
                .into_iter()
                .map(|(id, _)| id)
                .collect::<Vec<_>>()
        };
        assert_eq!(ids(0), [6, 5, 1, 2]);
        assert_eq!(ids(1), [5, 1, 2]);
        assert!(ids(4).is_empty());
        assert!(ids(usize::MAX).is_empty());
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
