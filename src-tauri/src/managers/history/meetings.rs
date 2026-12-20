//! Stop journals only qualified meetings. Moving the draft into History is
//! one transaction, so a restart never treats a published or deleted row as
//! a new meeting. Provider requests are never reconstructed from the journal.
use super::*;
use crate::actions::MeetingWav;
use crate::meeting_title::{Recap, RecapRequest, CODEX_PROMPT, RECAP_PROMPT};
use std::sync::Arc;
use tokio::sync::watch;

pub(crate) struct MeetingText {
    pub transcript: String,
    pub summary: Option<String>,
    pub prompt: Option<String>,
}

// Every writer holds a reference through its last filesystem or database
// operation. Deletion signals cancellation, then waits for the final drop.
pub(crate) struct MeetingJob {
    pub id: i64,
    file_name: String,
    initial_title: String,
    history: Arc<HistoryManager>,
    cancelled: watch::Receiver<bool>,
}

impl Drop for MeetingJob {
    fn drop(&mut self) {
        self.history.meetings.lock().unwrap().remove(&self.id);
    }
}

impl MeetingJob {
    pub fn cancelled(&self) -> bool {
        *self.cancelled.borrow()
    }

    fn update(&self, sql: &str, values: impl rusqlite::Params) -> Result<bool> {
        if self.cancelled() {
            return Ok(false);
        }
        let changed = self.history.get_connection()?.execute(sql, values)? == 1;
        if changed {
            self.history.notify_meeting(self.id);
        }
        Ok(changed)
    }

    fn finish_recap(&self, recap: Option<Recap>) -> Result<bool> {
        // Keep manual titles (including a cleared title) even when the summary arrives late.
        let (title, summary) = recap.map(|value| (value.title, value.summary)).unzip();
        self.update(
            "UPDATE transcription_history SET
                title=CASE WHEN title=?3 THEN coalesce(?4, title) ELSE title END,
                post_processed_text=?5,
                meeting_status=json_set(meeting_status, '$.summary',
                    CASE WHEN ?5 IS NULL THEN 'failed' ELSE 'ready' END)
             WHERE id=?1 AND file_name=?2 AND recording_source='full_system_audio'
                AND post_process_prompt IN (?6, ?7) AND json_extract(meeting_status, '$.summary')='pending'",
            params![
                self.id,
                self.file_name,
                self.initial_title,
                title,
                summary,
                RECAP_PROMPT,
                CODEX_PROMPT
            ],
        )
    }

    pub async fn generate_recap(&self, request: RecapRequest, transcript: &str) {
        let mut cancelled = self.cancelled.clone();
        tokio::select! {
            biased;
            _ = cancelled.wait_for(|stop| *stop) => {}
            result = request.generate(transcript) => {
                if result.is_none() {
                    log::warn!("No usable recording recap returned");
                }
                if let Err(error) = self.finish_recap(result) {
                    log::warn!("Could not store recording recap: {error}");
                }
            }
        }
    }

    pub fn finish_speech(
        &self,
        text: &MeetingText,
        transcript: MeetingPart,
        summary: MeetingPart,
    ) -> Result<bool> {
        let result = self.update(
            "UPDATE transcription_history SET transcription_text=?3, post_processed_text=?4,
                post_process_prompt=?5, meeting_status=json_set(meeting_status, '$.transcript', json(?6), '$.summary', json(?7))
             WHERE id=?1 AND file_name=?2 AND recording_source='full_system_audio'",
            params![self.id, self.file_name, text.transcript, text.summary, text.prompt,
                serde_json::to_string(&transcript)?, serde_json::to_string(&summary)?],
        );
        if result.is_err() {
            // A status-only update can still succeed when a large text write
            // fails. Retain the early transcript and any completed summary.
            if let Err(error) = self.update(
                "UPDATE transcription_history SET meeting_status=json_set(meeting_status,
                    '$.transcript', 'failed', '$.summary',
                    CASE json_extract(meeting_status, '$.summary') WHEN 'pending' THEN 'interrupted'
                        ELSE json_extract(meeting_status, '$.summary') END)
                 WHERE id=?1 AND file_name=?2 AND recording_source='full_system_audio'",
                params![self.id, self.file_name],
            ) {
                log::warn!("Could not mark final transcript save failure: {error}");
            }
        }
        result
    }

    pub fn finish_summary(&self, text: &MeetingText, status: MeetingPart) -> Result<bool> {
        self.update(
            "UPDATE transcription_history SET post_processed_text=?3, post_process_prompt=?4,
                meeting_status=json_set(meeting_status, '$.summary', json(?5))
             WHERE id=?1 AND file_name=?2 AND recording_source='full_system_audio'",
            params![
                self.id,
                self.file_name,
                text.summary,
                text.prompt,
                serde_json::to_string(&status)?
            ],
        )
    }

    pub fn export(&self) -> Result<()> {
        self.export_with(|folder, audio, cancel| {
            #[cfg(target_os = "macos")]
            return crate::meeting_feed::mux(folder, audio, cancel);
            #[cfg(not(target_os = "macos"))]
            {
                let _ = (folder, audio, cancel);
                false
            }
        })
    }

    fn export_with(
        &self,
        mux: impl FnOnce(&Path, &Path, &watch::Receiver<bool>) -> bool,
    ) -> Result<()> {
        let root = &self.history.recordings_dir;
        let Some(folder) = meeting_folder(root, &self.file_name) else {
            bail!("invalid meeting identity")
        };
        let capture = folder.join("screen.mov");
        let audio = root.join(&self.file_name);
        let ok = !self.cancelled()
            && root.symlink_metadata().is_ok_and(|m| m.is_dir())
            && folder.symlink_metadata().is_ok_and(|m| m.is_dir())
            && capture.symlink_metadata().is_ok_and(|m| m.is_file())
            && audio.symlink_metadata().is_ok_and(|m| m.is_file())
            && mux(&folder, &audio, &self.cancelled)
            && saved_video(&folder).is_some();
        let committed = self.update(
            "UPDATE transcription_history SET meeting_status=json_set(meeting_status, '$.video', ?3)
             WHERE id=?1 AND file_name=?2 AND recording_source='full_system_audio'",
            params![self.id, self.file_name, if ok { "ready" } else { "failed" }],
        )?;
        if committed && ok {
            remove_if_present(fs::remove_file(capture))?;
        }
        Ok(())
    }
}

impl HistoryManager {
    fn notify_meeting(&self, id: i64) {
        if let Some(app) = &self.app_handle {
            let _ = app.emit("history-updated", id);
        }
    }

    pub fn rename_meeting(&self, id: i64, title: &str) -> Result<()> {
        let changed = self.get_connection()?.execute(
            "UPDATE transcription_history SET title = ?2 WHERE id = ?1 AND recording_source = 'full_system_audio'",
            params![id, title.trim()],
        )?;
        anyhow::ensure!(changed == 1, "Meeting no longer available");
        self.notify_meeting(id);
        Ok(())
    }

    pub(crate) fn publish_meeting(
        self: &Arc<Self>,
        audio: &MeetingWav,
        text: &MeetingText,
        status: MeetingStatus,
        cancel: &watch::Sender<bool>,
    ) -> Result<Arc<MeetingJob>> {
        let file_name = format!("meeting-{}.wav", audio.id());
        let destination = self.recordings_dir.join(&file_name);
        anyhow::ensure!(
            matches!(destination.symlink_metadata(), Err(e) if e.kind() == std::io::ErrorKind::NotFound),
            "meeting destination unavailable"
        );
        let mut conn = self.get_connection()?;
        let initial_title = self.stage_meeting(&conn, &file_name, text, status)?;
        audio.publish(&destination)?;
        // Guard registration across the commit, including for a reader
        // querying the new row directly before our event arrives.
        let mut writers = self.meetings.lock().unwrap();
        let id = commit_draft(&mut conn, &file_name)?;
        let job = Arc::new(MeetingJob {
            id,
            file_name,
            initial_title,
            history: self.clone(),
            cancelled: cancel.subscribe(),
        });
        writers.insert(id, cancel.clone());
        drop(writers);
        audio.discard();
        self.notify_meeting(id);
        if self.app_handle.is_some() {
            let history = self.clone();
            tauri::async_runtime::spawn_blocking(move || {
                if let Err(error) = history.cleanup_old_entries() {
                    log::warn!("History cleanup after meeting save failed: {error}");
                }
            });
        }
        Ok(job)
    }

    fn stage_meeting(
        &self,
        conn: &Connection,
        file_name: &str,
        text: &MeetingText,
        status: MeetingStatus,
    ) -> Result<String> {
        anyhow::ensure!(self.recordings_dir.symlink_metadata()?.is_dir());
        let timestamp = Utc::now().timestamp();
        let title = self.format_timestamp_title(timestamp);
        conn.execute(
            "INSERT INTO meeting_drafts (file_name, timestamp, title, transcript, summary, prompt, status)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![file_name, timestamp, title,
                text.transcript, text.summary, text.prompt, serde_json::to_string(&status)?],
        )?;
        Ok(title)
    }

    // A crash before the retention decision leaves private media with no
    // journal. Never infer consent to publish or delete from the files alone.
    pub(super) fn interrupted_stages(&self) -> Result<Vec<PathBuf>> {
        let mut stages = Vec::new();
        for entry in fs::read_dir(self.db_path.parent().unwrap())? {
            let entry = entry?;
            let name = entry.file_name();
            let Some(id) = name.to_str().and_then(|s| s.strip_prefix("meeting-stage-")) else {
                continue;
            };
            if Uuid::parse_str(id).is_ok_and(|uuid| uuid.to_string() == id)
                && entry.file_type()?.is_dir()
                && entry
                    .path()
                    .join("mixed.f32le")
                    .symlink_metadata()
                    .is_ok_and(|m| m.is_file())
            {
                stages.push(entry.path());
            }
        }
        Ok(stages)
    }

    pub(super) fn recover_meetings(&self, conn: &mut Connection) -> Result<()> {
        let root = self.db_path.parent().unwrap();
        anyhow::ensure!(self.recordings_dir.symlink_metadata()?.is_dir());
        let drafts = conn
            .prepare("SELECT file_name FROM meeting_drafts")?
            .query_map([], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for name in drafts {
            let Some(uuid) = meeting_uuid(&name) else {
                continue;
            };
            let target = self.recordings_dir.join(&name);
            if MeetingWav::recover(root, uuid, &target).is_err()
                || commit_draft(conn, &name).is_err()
            {
                log::warn!(
                    "An interrupted meeting could not be published. Kept its original media."
                );
            }
        }

        let unfinished = conn
            .prepare(
                "SELECT id, file_name, meeting_status FROM transcription_history
             WHERE instr(meeting_status, 'pending') > 0 AND recording_source='full_system_audio'",
            )?
            .query_map([], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for (id, name, json) in unfinished {
            let Some(uuid) = meeting_uuid(&name) else {
                continue;
            };
            let Ok(mut status) = serde_json::from_str::<MeetingStatus>(&json) else {
                continue;
            };
            let (audio, video) = meeting_media(&self.recordings_dir, &name);
            if let Some(path) = audio {
                MeetingWav::cleanup_recovered(root, uuid, &path);
            }
            if video.is_some() {
                status.video = MeetingPart::Ready;
            }
            for part in [
                &mut status.transcript,
                &mut status.summary,
                &mut status.video,
            ] {
                if *part == MeetingPart::Pending {
                    *part = MeetingPart::Interrupted;
                }
            }
            conn.execute("UPDATE transcription_history SET meeting_status=?3 WHERE id=?1 AND file_name=?2 AND recording_source='full_system_audio'",
                params![id, name, serde_json::to_string(&status)?])?;
        }
        Ok(())
    }
}

fn commit_draft(conn: &mut Connection, name: &str) -> Result<i64> {
    let tx = conn.transaction()?;
    let inserted = tx.execute(
        "INSERT INTO transcription_history
            (file_name, timestamp, title, transcription_text, post_processed_text, post_process_prompt, recording_source, meeting_status)
         SELECT file_name, timestamp, title, transcript, summary, prompt, 'full_system_audio', status
         FROM meeting_drafts WHERE file_name=?1",
        [name],
    )?;
    anyhow::ensure!(inserted == 1, "meeting draft missing");
    let id = tx.last_insert_rowid();
    tx.execute("DELETE FROM meeting_drafts WHERE file_name=?1", [name])?;
    tx.commit()?;
    Ok(id)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(transcript: &str) -> MeetingText {
        MeetingText {
            transcript: transcript.into(),
            summary: None,
            prompt: None,
        }
    }

    #[tokio::test]
    async fn recap_preserves_raw_speech_manual_titles_and_cancellation() {
        let root = tempfile::tempdir().unwrap();
        let history = Arc::new(HistoryManager::new_for_test(root.path()).unwrap());
        let summary = "We reviewed the plan. We chose Monday. Lee will send invites.";
        for edit in [
            None,
            Some("Manual"),
            Some(""),
            Some("cancel"),
            Some("failure"),
        ] {
            let audio = MeetingWav::test_audio(root.path(), Uuid::new_v4(), &[0.1; 1600]);
            let (cancel, _) = watch::channel(false);
            let job = history
                .publish_meeting(&audio, &text("Hello"), pending(), &cancel)
                .unwrap();
            let mut speech = text("Me: Monday works.");
            let prompt = if edit.is_some() {
                CODEX_PROMPT
            } else {
                RECAP_PROMPT
            };
            speech.prompt = Some(prompt.into());
            job.finish_speech(&speech, MeetingPart::Ready, MeetingPart::Pending)
                .unwrap();
            if edit == Some("failure") {
                assert!(job.finish_recap(None).unwrap());
                let row = history.get_entry_by_id(job.id).await.unwrap().unwrap();
                assert_eq!(row.meeting.unwrap().summary, MeetingPart::Failed);
                assert!(row.post_processed_text.is_none());
                assert_eq!(row.transcription_text, speech.transcript);
                continue;
            }
            if edit == Some("cancel") {
                cancel.send(true).unwrap();
            } else if let Some(title) = edit {
                history.rename_meeting(job.id, title).unwrap();
            }
            let changed = job
                .finish_recap(Some(Recap {
                    title: "Planning review".into(),
                    summary: summary.into(),
                }))
                .unwrap();
            assert_eq!(changed, edit != Some("cancel"));
            let row = history.get_entry_by_id(job.id).await.unwrap().unwrap();
            assert_eq!(row.transcription_text, speech.transcript);
            let page = history.get_meeting_history(None).unwrap();
            let preview = page.entries.iter().find(|e| e.id == job.id).unwrap();
            if !changed {
                assert_eq!(preview.display_text, speech.transcript);
                continue;
            }
            assert_eq!(row.meeting.unwrap().summary, MeetingPart::Ready);
            assert_eq!(row.title, edit.unwrap_or("Planning review"));
            assert_eq!(row.post_processed_text.as_deref(), Some(summary));
            assert_eq!(preview.display_text, summary);
            assert_eq!(
                preview.meeting_title.as_deref(),
                (!row.title.is_empty()).then_some(row.title.as_str())
            );
            assert!(!job.finish_recap(None).unwrap());
        }
    }

    fn pending() -> MeetingStatus {
        MeetingStatus {
            audio: MeetingPart::Ready,
            transcript: MeetingPart::Pending,
            summary: MeetingPart::Pending,
            video: MeetingPart::Pending,
        }
    }

    #[tokio::test]
    async fn meeting_restart_before_and_after_publication_is_idempotent_and_never_resurrects() {
        for interrupted_at in ["private", "draft", "linked", "committed", "exported"] {
            let root = tempfile::tempdir().unwrap();
            let history = HistoryManager::new_for_test(root.path()).unwrap();
            let id = Uuid::new_v4();
            let audio = MeetingWav::test_audio(root.path(), id, &[0.1; 1600]);
            let stage = audio.path().parent().unwrap().to_owned();
            let name = format!("meeting-{id}.wav");
            let wav = history.get_audio_file_path(&name);
            let mut conn = history.get_connection().unwrap();
            if interrupted_at != "private" {
                history
                    .stage_meeting(&conn, &name, &text("Me: hello"), pending())
                    .unwrap();
            }
            if matches!(interrupted_at, "linked" | "committed" | "exported") {
                audio.publish(&wav).unwrap();
            }
            if matches!(interrupted_at, "committed" | "exported") {
                let row = commit_draft(&mut conn, &name).unwrap();
                history.toggle_saved_status(row).await.unwrap();
            }
            if interrupted_at == "exported" {
                let folder = wav.with_extension("");
                fs::create_dir(&folder).unwrap();
                fs::write(folder.join("recording.mp4"), b"movie").unwrap();
            }
            drop((audio, history, conn));

            let history = HistoryManager::new_for_test(root.path()).unwrap();
            if interrupted_at == "private" {
                assert_eq!(history.interrupted_stages().unwrap(), vec![stage.clone()]);
                assert!(stage.join("audio.wav").exists() && !wav.exists());
                assert!(history.get_history_entries().await.unwrap().is_empty());
                continue;
            }
            assert!(!stage.exists());
            let rows = history.get_history_entries().await.unwrap();
            assert_eq!(rows.len(), 1);
            let row = &rows[0];
            assert_eq!(row.transcription_text, "Me: hello");
            assert!(history.get_meeting_history(None).unwrap().entries[0]
                .meeting_title
                .is_none());
            assert_eq!(
                row.saved,
                matches!(interrupted_at, "committed" | "exported")
            );
            assert_eq!(hound::WavReader::open(&wav).unwrap().duration(), 1600);
            let status = row.meeting.as_ref().unwrap();
            assert_eq!(status.audio, MeetingPart::Ready);
            assert_eq!(status.transcript, MeetingPart::Interrupted);
            assert_eq!(status.summary, MeetingPart::Interrupted);
            assert_eq!(
                status.video,
                if interrupted_at == "exported" {
                    MeetingPart::Ready
                } else {
                    MeetingPart::Interrupted
                }
            );
            let history = HistoryManager::new_for_test(root.path()).unwrap();
            let rows = history.get_history_entries().await.unwrap();
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].id, row.id);
            history.delete_entry(row.id).await.unwrap();
            let history = HistoryManager::new_for_test(root.path()).unwrap();
            assert!(history.get_history_entries().await.unwrap().is_empty());
            assert!(!wav.exists());
        }
    }

    #[tokio::test]
    async fn meeting_recovery_rejects_unrelated_destination_and_keeps_both_files() {
        let root = tempfile::tempdir().unwrap();
        let history = HistoryManager::new_for_test(root.path()).unwrap();
        let id = Uuid::new_v4();
        let audio = MeetingWav::test_audio(root.path(), id, &[0.1; 10]);
        let name = format!("meeting-{id}.wav");
        let wav = history.get_audio_file_path(&name);
        history
            .stage_meeting(
                &history.get_connection().unwrap(),
                &name,
                &text("Me: hello"),
                pending(),
            )
            .unwrap();
        fs::write(&wav, b"unrelated").unwrap();
        let history = HistoryManager::new_for_test(root.path()).unwrap();
        assert!(history.get_history_entries().await.unwrap().is_empty());
        assert_eq!(fs::read(&wav).unwrap(), b"unrelated");
        assert_eq!(hound::WavReader::open(audio.path()).unwrap().duration(), 10);
    }

    #[tokio::test]
    async fn meeting_failed_export_keeps_originals_and_rejects_updates_to_a_changed_identity() {
        let root = tempfile::tempdir().unwrap();
        let history = Arc::new(HistoryManager::new_for_test(root.path()).unwrap());
        let audio = MeetingWav::test_audio(root.path(), Uuid::new_v4(), &[0.1; 1600]);
        let job = history
            .publish_meeting(&audio, &text("first"), pending(), &watch::channel(false).0)
            .unwrap();
        let wav = history.get_audio_file_path(&job.file_name);
        let folder = wav.with_extension("");
        fs::create_dir(&folder).unwrap();
        fs::write(folder.join("screen.mov"), b"original").unwrap();
        job.export_with(|_, _, _| false).unwrap();
        assert_eq!(fs::read(folder.join("screen.mov")).unwrap(), b"original");
        assert!(wav.exists());
        let row = history.get_entry_by_id(job.id).await.unwrap().unwrap();
        assert_eq!(row.meeting.unwrap().video, MeetingPart::Failed);
        // A late write failure must leave the early text and playback intact.
        let conn = history.get_connection().unwrap();
        conn.execute_batch(
            "CREATE TRIGGER fail_speech BEFORE UPDATE OF transcription_text ON transcription_history
             BEGIN SELECT RAISE(ABORT, 'synthetic failure'); END;",
        ).unwrap();
        assert!(job
            .finish_speech(
                &text("first + tail"),
                MeetingPart::Ready,
                MeetingPart::Pending
            )
            .is_err());
        let row = history.get_entry_by_id(job.id).await.unwrap().unwrap();
        assert_eq!(row.transcription_text, "first");
        let status = row.meeting.unwrap();
        assert_eq!(status.transcript, MeetingPart::Failed);
        assert_eq!(status.summary, MeetingPart::Interrupted);
        assert_eq!(status.video, MeetingPart::Failed);
        assert!(history.get_meeting_playback(job.id).await.is_some());
        conn.execute_batch("DROP TRIGGER fail_speech;").unwrap();
        history
            .get_connection()
            .unwrap()
            .execute(
                "UPDATE transcription_history SET file_name='changed.wav' WHERE id=?1",
                [job.id],
            )
            .unwrap();
        assert!(!job
            .finish_speech(&text("stale"), MeetingPart::Ready, MeetingPart::Pending)
            .unwrap());
        assert!(!job
            .finish_summary(&text("stale"), MeetingPart::Failed)
            .unwrap());
        let row = history.get_entry_by_id(job.id).await.unwrap().unwrap();
        assert_eq!(row.transcription_text, "first");
        assert_eq!(row.meeting.unwrap().summary, MeetingPart::Interrupted);
    }

    #[tokio::test]
    async fn meeting_delete_fences_export_and_second_meeting_keeps_its_own_state() {
        for delete in [true, false] {
            let root = tempfile::tempdir().unwrap();
            let history = Arc::new(HistoryManager::new_for_test(root.path()).unwrap());
            let first = MeetingWav::test_audio(root.path(), Uuid::new_v4(), &[0.1; 1600]);
            let signal = watch::channel(false).0;
            let job = history
                .publish_meeting(&first, &text("first"), pending(), &signal)
                .unwrap();
            let id = job.id;
            let wav = history.get_audio_file_path(&job.file_name);
            let folder = wav.with_extension("");
            fs::create_dir(&folder).unwrap();
            fs::write(folder.join("screen.mov"), b"original").unwrap();
            history.toggle_saved_status(id).await.unwrap();
            let (started, wait_started) = tokio::sync::oneshot::channel();
            let (release, held) = std::sync::mpsc::channel();
            let writer = job.clone();
            let worker = tokio::task::spawn_blocking(move || {
                writer
                    .export_with(|folder, _, cancelled| {
                        started.send(()).unwrap();
                        held.recv_timeout(std::time::Duration::from_secs(3))
                            .unwrap();
                        assert_eq!(*cancelled.borrow(), delete);
                        // Model the race after the last native cancellation check.
                        fs::write(folder.join("recording.mp4"), b"movie").unwrap();
                        true
                    })
                    .unwrap();
            });
            wait_started.await.unwrap();
            assert!(job
                .finish_speech(
                    &text("first plus tail"),
                    MeetingPart::Ready,
                    MeetingPart::Pending
                )
                .unwrap());
            let second = MeetingWav::test_audio(root.path(), Uuid::new_v4(), &[0.2; 3200]);
            let other = history
                .publish_meeting(
                    &second,
                    &text("second"),
                    pending(),
                    &watch::channel(false).0,
                )
                .unwrap();
            if delete {
                let deleting = history.clone();
                let task = tokio::spawn(async move { deleting.delete_entry(id).await.unwrap() });
                let mut cancelled = signal.subscribe();
                tokio::time::timeout(
                    std::time::Duration::from_secs(2),
                    cancelled.wait_for(|v| *v),
                )
                .await
                .unwrap()
                .unwrap();
                drop(cancelled);
                assert!(!task.is_finished() && wav.exists() && folder.exists());
                assert!(!job
                    .finish_summary(&text("ignored"), MeetingPart::Failed)
                    .unwrap());
                drop(job);
                release.send(()).unwrap();
                task.await.unwrap();
                assert!(!wav.exists() && !folder.exists());
                assert!(history.get_entry_by_id(id).await.unwrap().is_none());
            } else {
                release.send(()).unwrap();
                let mut update = text("stale");
                update.summary = Some("first summary".into());
                job.finish_summary(&update, MeetingPart::Ready).unwrap();
            }
            worker.await.unwrap();
            if !delete {
                let row = history.get_entry_by_id(id).await.unwrap().unwrap();
                assert_eq!(row.transcription_text, "first plus tail");
                assert_eq!(row.post_processed_text.as_deref(), Some("first summary"));
                assert!(row.saved);
                assert_eq!(row.meeting.unwrap().video, MeetingPart::Ready);
                assert!(wav.exists() && !folder.join("screen.mov").exists());
            }
            let row = history.get_entry_by_id(other.id).await.unwrap().unwrap();
            assert_eq!(row.transcription_text, "second");
            assert!(!other.cancelled() && !row.saved);
            assert_eq!(row.meeting.unwrap(), pending());
        }
    }
}
