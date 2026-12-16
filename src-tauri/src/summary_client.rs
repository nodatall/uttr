use crate::access::backend_base_url;
use crate::settings::{AccessState, EntitlementState, PostProcessProvider, TrialState};
use log::{debug, warn};
use once_cell::sync::Lazy;
use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::{oneshot, watch};

const CODEX_SUMMARY_TIMEOUT: Duration = Duration::from_secs(25);
const BACKEND_SUMMARY_TIMEOUT: Duration = Duration::from_secs(45);
const CODEX_SUMMARY_MODEL_FALLBACK: &str = "gpt-5.4-mini";

static BACKEND_SUMMARY_CLIENT: Lazy<Client> = Lazy::new(|| {
    Client::builder()
        .timeout(BACKEND_SUMMARY_TIMEOUT)
        .build()
        .expect("Failed to build backend summary HTTP client")
});

#[derive(Debug, Deserialize)]
struct BackendSummaryResponse {
    summary: String,
    trial_state: TrialState,
    access_state: AccessState,
    entitlement_state: EntitlementState,
}

#[derive(Debug, Clone)]
pub struct BackendSummaryResult {
    pub summary: String,
    pub trial_state: TrialState,
    pub access_state: AccessState,
    pub entitlement_state: EntitlementState,
}

#[derive(Debug, Serialize)]
struct BackendSummaryRequest<'a> {
    transcript_text: &'a str,
    previous_summary: Option<&'a str>,
    chunk_count: u64,
}

fn codex_binary_candidates() -> Vec<String> {
    let mut candidates = Vec::new();
    if let Ok(binary) = std::env::var("UTTR_CODEX_BINARY") {
        let trimmed = binary.trim();
        if !trimmed.is_empty() {
            candidates.push(trimmed.to_string());
        }
    }

    candidates.extend([
        "codex".to_string(),
        "/Applications/Codex.app/Contents/Resources/codex".to_string(),
        "/usr/local/bin/codex".to_string(),
        "/opt/homebrew/bin/codex".to_string(),
    ]);
    if let Ok(home) = std::env::var("HOME") {
        candidates.push(format!(
            "{}/Applications/Codex.app/Contents/Resources/codex",
            home.trim_end_matches('/')
        ));
    }

    candidates
}

fn codex_summary_model() -> String {
    std::env::var("UTTR_CODEX_SUMMARY_MODEL")
        .ok()
        .map(|model| model.trim().to_string())
        .filter(|model| !model.is_empty())
        .unwrap_or_else(|| CODEX_SUMMARY_MODEL_FALLBACK.to_string())
}

fn write_json_line(stdin: &mut std::process::ChildStdin, value: Value) -> Result<(), String> {
    write_request(stdin, value, None)
}

fn write_request(
    stdin: &mut std::process::ChildStdin,
    value: Value,
    process: Option<&CodexProcess>,
) -> Result<(), String> {
    let line = serde_json::to_string(&value)
        .map_err(|error| format!("Failed to encode Codex app-server request: {}", error))?;
    // Serializing a long transcript can race with cancellation.
    if let Some(process) = process {
        process.check_cancelled()?;
    }
    stdin
        .write_all(line.as_bytes())
        .and_then(|_| stdin.write_all(b"\n"))
        .map_err(|error| format!("Failed to write to Codex app-server: {}", error))
}

fn codex_request(id: u64, method: &str, params: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": method,
        "params": params,
    })
}

fn codex_notification(method: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "method": method,
    })
}

fn spawn_codex_summary_reader(
    stdout: std::process::ChildStdout,
) -> mpsc::Receiver<Result<Value, String>> {
    let (tx, rx) = mpsc::channel();

    std::thread::spawn(move || {
        let reader = BufReader::new(stdout);
        for line in reader.lines() {
            match line {
                Ok(line) if !line.trim().is_empty() => {
                    let parsed = serde_json::from_str::<Value>(&line).map_err(|error| {
                        format!("Failed to parse Codex app-server response: {}", error)
                    });
                    if tx.send(parsed).is_err() {
                        break;
                    }
                }
                Ok(_) => {}
                Err(error) => {
                    let _ = tx.send(Err(format!(
                        "Failed to read from Codex app-server: {}",
                        error
                    )));
                    break;
                }
            }
        }
    });

    rx
}

fn choose_codex_model(model_list_response: &Value) -> String {
    let fallback = codex_summary_model();
    let Some(models) = model_list_response
        .get("result")
        .and_then(|result| result.get("data"))
        .and_then(Value::as_array)
    else {
        return fallback;
    };

    models
        .iter()
        .filter_map(|model| model.get("id").and_then(Value::as_str))
        .find(|id| id.contains("mini"))
        .or_else(|| {
            models.iter().find_map(|model| {
                let is_default = model
                    .get("isDefault")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                is_default
                    .then(|| model.get("id").and_then(Value::as_str))
                    .flatten()
            })
        })
        .or_else(|| {
            models
                .first()
                .and_then(|model| model.get("id").and_then(Value::as_str))
        })
        .unwrap_or(&fallback)
        .to_string()
}

fn spawn_codex_app_server() -> Result<Child, String> {
    let mut errors = Vec::new();

    for binary in codex_binary_candidates() {
        match Command::new(&binary)
            .args([
                "app-server",
                "--listen",
                "stdio://",
                "-c",
                "mcp_servers={}",
                "-c",
                "tools.web_search=false",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
        {
            Ok(child) => return Ok(child),
            Err(error) => errors.push(format!("{}: {}", binary, error)),
        }
    }

    Err(format!(
        "Codex app-server is not available. Tried: {}",
        errors.join("; ")
    ))
}

// The worker owns both pipes. Keep the child accessible independently so
// cancellation can interrupt a blocked read or write without locking a pipe.
#[derive(Default)]
struct CodexProcess {
    child: Mutex<Option<Child>>,
    stopping: AtomicBool,
    cancel: Option<watch::Receiver<bool>>,
}

impl CodexProcess {
    fn check_cancelled(&self) -> Result<(), String> {
        if self.stopping.load(Ordering::Acquire)
            || self.cancel.as_ref().is_some_and(|rx| *rx.borrow())
        {
            return Err("Meeting summary cancelled.".into());
        }
        Ok(())
    }

    fn stop(&self) {
        self.stopping.store(true, Ordering::Release);
        if let Some(mut child) = self.child.lock().unwrap().take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl Drop for CodexProcess {
    fn drop(&mut self) {
        self.stop();
    }
}

// A dropped future (including a timeout) must not detach work holding a
// transcript. Join a dedicated OS thread, never a task scheduled on Tokio.
struct SummaryWorker {
    process: Arc<CodexProcess>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Drop for SummaryWorker {
    fn drop(&mut self) {
        self.process.stop();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn run_codex_app_text_task(
    process: &CodexProcess,
    spawn: impl FnOnce() -> Result<Child, String>,
    prompt: String,
    system_prompt: String,
    developer_instructions: &'static str,
    service_name: &'static str,
    empty_error: Option<&'static str>,
    failure_label: &'static str,
) -> Result<String, String> {
    let started = Instant::now();
    process.check_cancelled()?;
    let mut child = spawn()?;
    let stdin = child.stdin.take();
    let stdout = child.stdout.take();
    *process.child.lock().unwrap() = Some(child);
    // If cancellation won during spawn, the process guard now owns cleanup.
    process.check_cancelled()?;
    let mut stdin = stdin.ok_or_else(|| "Codex app-server stdin was not available.".to_string())?;
    let stdout = stdout.ok_or_else(|| "Codex app-server stdout was not available.".to_string())?;
    let rx = spawn_codex_summary_reader(stdout);

    write_json_line(
        &mut stdin,
        codex_request(
            1,
            "initialize",
            json!({
                "clientInfo": {
                    "name": "uttr",
                    "version": env!("CARGO_PKG_VERSION"),
                },
                "capabilities": {
                    "experimentalApi": true,
                    "optOutNotificationMethods": [
                        "mcpServer/startupStatus/updated",
                        "skills/changed"
                    ],
                },
            }),
        ),
    )?;
    write_json_line(&mut stdin, codex_notification("initialized"))?;
    write_json_line(
        &mut stdin,
        codex_request(2, "account/read", json!({ "refreshToken": false })),
    )?;
    write_json_line(
        &mut stdin,
        codex_request(
            3,
            "model/list",
            json!({ "limit": 50, "includeHidden": false }),
        ),
    )?;

    let mut thread_id: Option<String> = None;
    let mut selected_model: Option<String> = None;
    let mut agent_text = String::new();

    loop {
        let elapsed = started.elapsed();
        if elapsed >= CODEX_SUMMARY_TIMEOUT {
            return Err("Codex summary timed out.".to_string());
        }

        // A descendant can inherit stdout, so killing the direct child
        // doesn't guarantee EOF. Bound cancellation latency for summaries.
        let remaining = CODEX_SUMMARY_TIMEOUT - elapsed;
        let wait = if process.cancel.is_some() {
            process.check_cancelled()?;
            remaining.min(Duration::from_millis(50))
        } else {
            remaining
        };
        let message = match rx.recv_timeout(wait) {
            Ok(Ok(message)) => message,
            Ok(Err(error)) => {
                return Err(error);
            }
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                return Err("Codex app-server exited before returning a summary.".to_string());
            }
        };

        if let Some(error) = message.get("error") {
            return Err(format!("Codex app-server request failed: {}", error));
        }

        match message.get("id").and_then(Value::as_u64) {
            Some(2) => {
                let has_account = !message
                    .get("result")
                    .and_then(|result| result.get("account"))
                    .unwrap_or(&Value::Null)
                    .is_null();
                if !has_account {
                    return Err("Codex is installed but not authenticated.".to_string());
                }
            }
            Some(3) => {
                let model = choose_codex_model(&message);
                selected_model = Some(model.clone());
                write_json_line(
                    &mut stdin,
                    codex_request(
                        4,
                        "thread/start",
                        json!({
                            "cwd": std::env::temp_dir().to_string_lossy(),
                            "approvalPolicy": "never",
                            "sandbox": "read-only",
                            "ephemeral": true,
                            "baseInstructions": system_prompt,
                            "developerInstructions": developer_instructions,
                            "serviceName": service_name,
                            "model": model,
                            "config": {
                                "mcp_servers": {},
                                "tools": { "web_search": false }
                            }
                        }),
                    ),
                )?;
            }
            Some(4) => {
                let Some(id) = message
                    .get("result")
                    .and_then(|result| result.get("thread"))
                    .and_then(|thread| thread.get("id"))
                    .and_then(Value::as_str)
                else {
                    return Err("Codex app-server did not return a thread id.".to_string());
                };
                thread_id = Some(id.to_string());

                write_request(
                    &mut stdin,
                    codex_request(
                        5,
                        "turn/start",
                        json!({
                            "threadId": id,
                            "input": [{
                                "type": "text",
                                "text": prompt,
                                "text_elements": []
                            }],
                            "approvalPolicy": "never",
                            "model": selected_model.as_deref(),
                            "effort": "low"
                        }),
                    ),
                    Some(process),
                )?;
            }
            Some(_) | None => {}
        }

        if message
            .get("method")
            .and_then(Value::as_str)
            .is_some_and(|method| method == "item/agentMessage/delta")
        {
            if let Some(delta) = message
                .get("params")
                .and_then(|params| params.get("delta"))
                .and_then(Value::as_str)
            {
                agent_text.push_str(delta);
            }
        }

        if message
            .get("method")
            .and_then(Value::as_str)
            .is_some_and(|method| method == "item/completed")
        {
            if let Some(text) = message
                .get("params")
                .and_then(|params| params.get("item"))
                .and_then(|item| {
                    (item.get("type").and_then(Value::as_str) == Some("agentMessage"))
                        .then_some(item)
                })
                .and_then(|item| item.get("text"))
                .and_then(Value::as_str)
            {
                agent_text = text.to_string();
            }
        }

        if message
            .get("method")
            .and_then(Value::as_str)
            .is_some_and(|method| method == "turn/completed")
        {
            let turn = message
                .get("params")
                .and_then(|params| params.get("turn"))
                .ok_or_else(|| "Codex app-server turn completed without a turn.".to_string())?;
            let status = turn.get("status").and_then(Value::as_str).unwrap_or("");
            if status == "completed" {
                let output = agent_text.trim();
                if output.is_empty() {
                    if let Some(error) = empty_error {
                        return Err(error.to_string());
                    }
                }
                debug!(
                    "Codex app-server {} completed in {}ms for thread {:?}",
                    service_name,
                    started.elapsed().as_millis(),
                    thread_id
                );
                return Ok(output.to_string());
            }

            return Err(format!(
                "{} failed: {}",
                failure_label,
                turn.get("error")
                    .map(Value::to_string)
                    .unwrap_or_else(|| "unknown error".to_string())
            ));
        }
    }
}

fn run_codex_app_transform(prompt: String, system_prompt: String) -> Result<String, String> {
    run_codex_app_text_task(
        &CodexProcess::default(),
        spawn_codex_app_server,
        prompt,
        system_prompt,
        "Do not use tools. Return only the replacement text. Do not explain.",
        "uttr-edit-mode",
        Some("Codex returned an empty edit."),
        "Codex edit transform",
    )
}

pub async fn summarize_with_codex_app(
    prompt: String,
    system_prompt: String,
    cancel: watch::Receiver<bool>,
) -> Result<String, String> {
    run_codex_summary(prompt, system_prompt, cancel, spawn_codex_app_server).await
}

async fn run_codex_summary(
    prompt: String,
    system_prompt: String,
    cancel: watch::Receiver<bool>,
    spawn: impl FnOnce() -> Result<Child, String> + Send + 'static,
) -> Result<String, String> {
    let process = Arc::new(CodexProcess {
        cancel: Some(cancel),
        stopping: AtomicBool::new(false),
        child: Mutex::new(None),
    });
    let (send, receive) = oneshot::channel();
    let worker = process.clone();
    let thread = std::thread::Builder::new()
        .name("meeting-summary".into())
        .spawn(move || {
            let result = run_codex_app_text_task(
                &worker,
                spawn,
                prompt,
                system_prompt,
                "Do not use tools. Return only the requested live session summary.",
                "uttr-summary",
                None, // Validate completed replies, including empty ones, without provider fallback.
                "Codex summary",
            );
            let _ = send.send(result);
        })
        .map_err(|err| format!("Could not start summary worker: {err}"))?;
    let _guard = SummaryWorker {
        process,
        thread: Some(thread),
    };
    tokio::time::timeout(CODEX_SUMMARY_TIMEOUT, receive)
        .await
        .map_err(|_| "Codex summary timed out.".to_string())?
        .map_err(|error| format!("Codex summary task failed: {error}"))?
}

pub async fn transform_with_codex_app(
    prompt: String,
    system_prompt: String,
) -> Result<String, String> {
    tokio::task::spawn_blocking(move || run_codex_app_transform(prompt, system_prompt))
        .await
        .map_err(|error| format!("Codex edit transform task failed: {}", error))?
}

pub async fn summarize_with_provider(
    provider: &PostProcessProvider,
    api_key: String,
    model: &str,
    prompt: String,
    system_prompt: &str,
) -> Result<String, String> {
    crate::llm_client::send_chat_completion(provider, api_key, model, prompt, Some(system_prompt))
        .await?
        .map(|summary| summary.trim().to_string())
        .filter(|summary| !summary.is_empty())
        .ok_or_else(|| "OpenAI returned an empty summary.".to_string())
}

// Match the proxy's JavaScript string lengths and Content-Length check.
// Return the exact bytes to send, so escaping is accounted for only once.
pub fn backend_summary_body(
    transcript_text: &str,
    previous_summary: Option<&str>,
    chunk_count: u64,
) -> Result<Vec<u8>, String> {
    if transcript_text.encode_utf16().count() > 80_000 {
        return Err("Transcript is too long to summarize in one request.".into());
    }
    if previous_summary.is_some_and(|text| text.encode_utf16().count() > 12_000) {
        return Err("Previous summary is too long.".into());
    }
    let body = serde_json::to_vec(&BackendSummaryRequest {
        transcript_text,
        previous_summary,
        chunk_count,
    })
    .map_err(|error| format!("Failed to encode backend summary request: {error}"))?;
    if body.len() > 512 * 1024 {
        return Err("Summary request exceeds the 512 KB limit.".into());
    }
    Ok(body)
}

pub async fn summarize_with_backend(
    install_token: &str,
    body: Vec<u8>,
) -> Result<BackendSummaryResult, String> {
    if install_token.trim().is_empty() {
        return Err("Install token is required for backend summaries.".to_string());
    }

    let response = BACKEND_SUMMARY_CLIENT
        .post(format!("{}/api/session/summary", backend_base_url()))
        .header("install-token", install_token.trim())
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(body)
        .send()
        .await
        .map_err(|error| format!("Backend summary request failed: {}", error))?;

    let status = response.status();
    if !status.is_success() {
        let body = response
            .text()
            .await
            .unwrap_or_else(|_| "Unable to read backend summary error response body".to_string());
        return Err(format!("Backend summary failed ({}): {}", status, body));
    }

    let parsed = response
        .json::<BackendSummaryResponse>()
        .await
        .map_err(|error| format!("Failed to parse backend summary response: {}", error))?;

    Ok(BackendSummaryResult {
        summary: parsed.summary,
        trial_state: parsed.trial_state,
        access_state: parsed.access_state,
        entitlement_state: parsed.entitlement_state,
    })
}

pub fn summarize_codex_unavailable(error: &str) {
    warn!("Codex summary route unavailable: {}", error);
}

#[cfg(test)]
mod tests {
    use super::backend_summary_body;

    #[test]
    fn backend_summary_limits_count_utf16_and_exact_escaped_json_bytes() {
        let transcript = "🦊".repeat(40_000);
        let previous = "🦊".repeat(6_000);
        for (text, summary, valid) in [
            (transcript.clone(), previous.clone(), true),
            (format!("{transcript}a"), previous.clone(), false),
            (transcript, format!("{previous}a"), false),
        ] {
            let body = backend_summary_body(&text, Some(&summary), 12);
            assert_eq!(body.is_ok(), valid);
            if let Ok(bytes) = body {
                let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
                assert_eq!(value["transcript_text"], text);
                assert_eq!(value["previous_summary"], summary);
            }
        }

        // Each control character uses six JSON bytes. Fill the remaining
        // bytes with ASCII so both fields stay under their UTF-16 limits.
        let text = "\0".repeat(80_000);
        let mut summary = "\0".repeat(7_000);
        let length = backend_summary_body(&text, Some(&summary), 1)
            .unwrap()
            .len();
        summary.push_str(&"a".repeat(512 * 1024 - length));
        assert!(summary.len() < 12_000);
        assert_eq!(
            backend_summary_body(&text, Some(&summary), 1)
                .unwrap()
                .len(),
            512 * 1024
        );
        summary.push('a');
        assert!(backend_summary_body(&text, Some(&summary), 1).is_err());
    }
}

#[cfg(all(test, unix))]
mod summary_process_tests {
    use super::*;
    use crate::actions::MeetingWav;
    use crate::managers::history::{HistoryManager, MeetingPart, MeetingStatus, MeetingText};
    use std::{fs, path::Path};
    use tokio::time::{sleep, timeout};

    // A private stdio peer. It acknowledges thread/start only when released,
    // and records whether turn/start arrived, never the prompt itself.
    fn stub(dir: &Path) -> Result<Child, String> {
        Command::new("/bin/sh")
            .current_dir(dir)
            .arg("-c")
            .arg(r#"
                while IFS= read -r line; do
                    case "$line" in
                        *model/list*) echo '{"id":3,"result":{"data":[{"id":"test-mini"}]}}' ;;
                        *thread/start*)
                            if test -f inherit; then sleep 2 </dev/null & fi
                            echo "$$" > pid
                            touch ready
                            until test -f release; do sleep .01 </dev/null >/dev/null; done
                            echo '{"id":4,"result":{"thread":{"id":"fixture"}}}' ;;
                        *turn/start*)
                            touch sent
                            echo '{"method":"item/agentMessage/delta","params":{"delta":"reply"}}'
                            echo '{"method":"turn/completed","params":{"turn":{"status":"completed"}}}' ;;
                    esac
                done
                touch closed
            "#)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .map_err(|error| error.to_string())
    }

    async fn wait_for(path: &Path) {
        timeout(Duration::from_secs(3), async {
            while !path.exists() {
                sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("stub did not reach the expected phase");
    }

    #[tokio::test]
    async fn summary_delete_waits_for_worker_and_never_submits_a_late_turn() {
        for case in ["delete", "cancel-before-write", "drop", "success"] {
            let root = tempfile::tempdir().unwrap();
            let dir = root.path();
            let history = Arc::new(HistoryManager::new_for_test(dir).unwrap());
            let wav = MeetingWav::test_audio(dir, uuid::Uuid::new_v4(), &[0.1; 160]);
            let signal = watch::channel(false).0;
            let job = history
                .publish_meeting(
                    &wav,
                    &MeetingText {
                        transcript: "fixture".into(),
                        summary: None,
                        prompt: None,
                    },
                    MeetingStatus {
                        audio: MeetingPart::Ready,
                        transcript: MeetingPart::Ready,
                        summary: MeetingPart::Pending,
                        video: MeetingPart::Unavailable,
                    },
                    &signal,
                )
                .unwrap();
            let id = job.id;
            if case == "drop" {
                fs::write(dir.join("inherit"), []).unwrap();
            }
            let stub_dir = dir.to_owned();
            let mut request = Box::pin(run_codex_summary(
                "fixture".into(),
                "fixture".into(),
                signal.subscribe(),
                move || stub(&stub_dir),
            ));
            let ready = dir.join("ready");
            tokio::select! {
                _ = wait_for(&ready) => (),
                result = &mut request => panic!("unexpected early completion: {result:?}"),
            }
            let pid: i32 = fs::read_to_string(dir.join("pid"))
                .unwrap()
                .trim()
                .parse()
                .unwrap();
            let mut deletion = Box::pin(history.delete_entry(id));
            if case == "delete" || case == "cancel-before-write" {
                assert!(futures_util::poll!(&mut deletion).is_pending());
                assert!(*signal.borrow());
                assert!(history.get_entry_by_id(id).await.unwrap().is_some());
            }
            if case == "cancel-before-write" || case == "success" {
                fs::write(dir.join("release"), []).unwrap();
                if case == "cancel-before-write" {
                    // The worker must check the signal without waiting for the
                    // async select to be polled again.
                    wait_for(&dir.join("closed")).await;
                    assert!(request.as_mut().await.is_err());
                } else {
                    assert_eq!(request.as_mut().await.unwrap(), "reply");
                }
            }
            // Dropping the future here models either losing side of the
            // cancellation select or expiration of the outer timeout.
            let start = Instant::now();
            drop(request);
            assert!(start.elapsed() < Duration::from_secs(1));
            // SAFETY: pid belongs to our own stub. A reaped child has no
            // remaining wait status, even if it previously exited on EOF.
            assert_eq!(
                unsafe { libc::waitpid(pid, std::ptr::null_mut(), libc::WNOHANG) },
                -1
            );
            assert_eq!(
                std::io::Error::last_os_error().raw_os_error(),
                Some(libc::ECHILD)
            );
            assert_eq!(dir.join("sent").exists(), case == "success");
            assert_eq!(signal.receiver_count(), 1);
            drop(job);
            timeout(Duration::from_secs(2), deletion)
                .await
                .unwrap()
                .unwrap();
            assert!(history.get_entry_by_id(id).await.unwrap().is_none());
        }
    }
}
