//! Optional Apple Silicon engine. The app owns one offline MLX process per loaded
//! engine. Only an embedded script runs, never code from the weights directory.
use anyhow::{anyhow, Context, Result};
use serde::Deserialize;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::Duration;

pub(super) const DIRECTORY: &str = "cohere-transcribe-2.0-8bit";
pub(super) mod install;
const LANGUAGES: [&str; 14] = [
    "ar", "de", "el", "en", "es", "fr", "it", "ja", "ko", "nl", "pl", "pt", "vi", "zh",
];

pub(super) fn languages() -> Vec<String> {
    LANGUAGES.into_iter().map(String::from).collect()
}

fn language(selected: &str) -> &'static str {
    match selected {
        "zh-Hans" | "zh-Hant" => "zh",
        _ => LANGUAGES
            .into_iter()
            .find(|&lang| lang == selected)
            .unwrap_or("auto"),
    }
}

pub(super) fn supported() -> bool {
    cfg!(all(target_os = "macos", target_arch = "aarch64"))
        && matches!(
            tauri_plugin_os::version(),
            tauri_plugin_os::Version::Semantic(14.., _, _)
        )
}

pub(super) struct CohereEngine {
    app_dir: PathBuf,
    variant: install::Variant,
    worker: Option<Worker>,
}

impl CohereEngine {
    pub(super) fn load(app_dir: PathBuf, variant: install::Variant) -> Result<Self> {
        let worker = Some(Worker::start(&app_dir, variant)?);
        Ok(Self {
            app_dir,
            worker,
            variant,
        })
    }

    pub(super) fn warm_up(&mut self) -> Result<()> {
        // A zero-length message asks for a bounded, synthetic pass. Never
        // leave a late warm-up reply on the next real request's pipe.
        if let Some(mut worker) = self.worker.take() {
            if worker.child.try_wait()?.is_none() {
                worker
                    .input
                    .send((Vec::new(), "auto"))
                    .map_err(|_| anyhow!("Local Cohere engine stopped"))?;
                anyhow::ensure!(
                    worker.reply(Duration::from_secs(12))?.ready,
                    "Invalid Cohere warm-up reply"
                );
                self.worker = Some(worker);
                return Ok(());
            }
        }
        self.worker = Some(Worker::start(&self.app_dir, self.variant)?);
        Ok(())
    }

    pub(super) fn transcribe(
        &mut self,
        samples: Vec<f32>,
        selected: &str,
    ) -> Result<transcribe_rs::TranscriptionResult> {
        // Discard a failed worker, including its pipes. The next request gets a
        // fresh process and can never consume a late reply from a prior recording.
        let worker = match self.worker.take() {
            Some(worker) => worker,
            None => Worker::start(&self.app_dir, self.variant)?,
        };
        let timeout = Duration::from_secs(15 + samples.len() as u64 / 16_000);
        worker
            .input
            .send((samples, language(selected)))
            .map_err(|_| anyhow!("Local Cohere engine stopped"))?;
        let text = worker
            .reply(timeout)?
            .text
            .context("Invalid local Cohere transcript")?;
        self.worker = Some(worker);
        log::info!("Cohere local transcription completed");
        Ok(transcribe_rs::TranscriptionResult {
            text,
            segments: None,
        })
    }
}

#[derive(Deserialize)]
struct Reply {
    #[serde(default)]
    ready: bool,
    text: Option<String>,
}

struct Worker {
    child: Child,
    input: Sender<(Vec<f32>, &'static str)>,
    output: Receiver<Reply>,
}

impl Drop for Worker {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Worker {
    fn start(app_dir: &Path, variant: install::Variant) -> Result<Self> {
        let installation = install::paths(variant, app_dir)
            .context("Download Cohere Transcribe 2 in Models first")?;
        let mut child = Command::new(installation.python)
            .args(["-I", "-u", "-B", "-c", include_str!("cohere_worker.py")])
            .arg(installation.weights)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env(
                "HOME",
                std::env::var_os("HOME").context("Missing home directory")?,
            )
            .env("TMPDIR", std::env::temp_dir())
            .env("HF_HUB_OFFLINE", "1")
            .env("TRANSFORMERS_OFFLINE", "1")
            .env("HF_HUB_DISABLE_TELEMETRY", "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .context("Cannot start local Cohere. Reinstall it in Models.")?;
        let mut stdin = child.stdin.take().unwrap();
        let mut stdout = BufReader::new(child.stdout.take().unwrap());
        let (input, requests) = mpsc::channel();
        let (responses, output) = mpsc::channel();
        let worker = Self {
            child,
            input,
            output,
        };
        // Time out both reads and writes, including a stalled Metal initialization.
        std::thread::Builder::new()
            .name("cohere-io".into())
            .spawn(move || -> Result<()> {
                loop {
                    let mut line = String::new();
                    (&mut stdout).take(1024 * 1024).read_line(&mut line)?;
                    let reply = serde_json::from_str(&line)?;
                    if responses.send(reply).is_err() {
                        return Ok(());
                    }
                    let Ok((samples, language)) = requests.recv() else {
                        return Ok(());
                    };
                    writeln!(
                        stdin,
                        r#"{{"samples":{},"language":"{}"}}"#,
                        samples.len(),
                        language
                    )?;
                    for chunk in samples.chunks(4096) {
                        let bytes: Vec<_> = chunk.iter().flat_map(|s| s.to_le_bytes()).collect();
                        stdin.write_all(&bytes)?;
                    }
                }
            })?;
        anyhow::ensure!(
            worker.reply(Duration::from_secs(45))?.ready,
            "Cohere failed to initialize"
        );
        Ok(worker)
    }

    fn reply(&self, timeout: Duration) -> Result<Reply> {
        self.output.recv_timeout(timeout).map_err(|err| match err {
            mpsc::RecvTimeoutError::Timeout => anyhow!("Local Cohere timed out"),
            mpsc::RecvTimeoutError::Disconnected => {
                anyhow!("Local Cohere stopped unexpectedly. Check the MLX installation.")
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cohere_handles_language_settings_from_other_models() {
        assert_eq!(language("zh-Hant"), "zh");
        assert_eq!(language("fr"), "fr");
        assert_eq!(language("auto"), "auto");
        assert_eq!(language("uk"), "auto");
    }

    #[test]
    #[ignore = "requires local MLX installation and UTTR_COHERE_TEST_WAV (16 kHz mono PCM speech)"]
    fn cohere_reuses_worker_and_recovers_after_it_exits() {
        let app = PathBuf::from(std::env::var_os("HOME").unwrap())
            .join("Library/Application Support/com.pais.uttr");
        check_worker(app, install::Variant::Full);
    }

    #[test]
    #[ignore = "requires Nano in UTTR_COHERE_TEST_DIR and generated UTTR_COHERE_TEST_WAV"]
    fn cohere_nano_worker_recovery() {
        check_worker(
            PathBuf::from(std::env::var_os("UTTR_COHERE_TEST_DIR").unwrap()),
            install::Variant::Nano,
        );
    }

    fn check_worker(app: PathBuf, variant: install::Variant) {
        assert!(install::paths(variant, &app).is_some());
        let mut wav =
            hound::WavReader::open(std::env::var_os("UTTR_COHERE_TEST_WAV").unwrap()).unwrap();
        assert_eq!(wav.spec().sample_rate, 16000);
        assert_eq!(wav.spec().channels, 1);
        let pcm: Vec<_> = wav
            .samples::<i16>()
            .map(|s| s.unwrap() as f32 / 32768.)
            .collect();
        let mut engine = CohereEngine::load(app, variant).unwrap();
        let pid = engine.worker.as_ref().unwrap().child.id();
        engine.warm_up().unwrap();
        let first = engine.transcribe(pcm.clone(), "auto").unwrap().text;
        assert!(!first.is_empty());
        engine.warm_up().unwrap();
        assert_eq!(engine.transcribe(pcm.clone(), "auto").unwrap().text, first);
        let child = &mut engine.worker.as_mut().unwrap().child;
        assert_eq!(child.id(), pid);
        child.kill().unwrap();
        child.wait().unwrap();
        assert!(engine.transcribe(pcm.clone(), "auto").is_err());
        assert_eq!(engine.transcribe(pcm, "auto").unwrap().text, first);
    }

    #[test]
    fn cohere_requires_runtime_and_weights() {
        let dir = tempfile::tempdir().unwrap();
        assert!(install::paths(install::Variant::Full, dir.path()).is_none());
        assert!(CohereEngine::load(dir.path().to_owned(), install::Variant::Full).is_err());
    }
}
