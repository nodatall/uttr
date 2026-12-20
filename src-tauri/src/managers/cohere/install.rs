//! Pinned Apple Silicon runtime and weights. No system Python, package index,
//! credentials or developer tools are used during installation.
use super::DIRECTORY;
use anyhow::{bail, ensure, Context, Result};
use flate2::read::GzDecoder;
use once_cell::sync::Lazy;
use ring::digest;
use serde::Deserialize;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

pub(crate) const MANAGED: &str = "cohere-transcribe-2.0-8bit-mlx";
const PYTHON: &str = "python/bin/python3.11";
const LEGACY_RUNTIME: &str = "runtimes/cohere-mlx-0.6.12";
const MLX_MODULE: &str = "lib/python3.11/site-packages/mlx_audio/stt/__init__.py";

#[derive(Deserialize)]
struct Asset {
    sha256: String,
    size: u64,
    // Weights have a relative name under the pinned Hugging Face revision.
    #[serde(alias = "name")]
    url: String,
}

#[derive(Deserialize)]
struct Manifest {
    python: Asset,
    wheels: Vec<Asset>,
    #[serde(flatten)]
    full: Weights,
    nano: Weights,
}

#[derive(Deserialize)]
struct Weights {
    revision: String,
    weights: Vec<Asset>,
}

static ASSETS: Lazy<Manifest> = Lazy::new(|| {
    serde_json::from_str(include_str!("assets.json")).expect("invalid Cohere asset manifest")
});

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Variant {
    Full,
    Nano,
}

impl Variant {
    pub(crate) fn for_id(id: &str) -> Option<Self> {
        use crate::managers::model::{COHERE_MODEL_ID, COHERE_NANO_MODEL_ID};
        match id {
            COHERE_MODEL_ID => Some(Self::Full),
            COHERE_NANO_MODEL_ID => Some(Self::Nano),
            _ => None,
        }
    }

    pub(crate) fn managed(self) -> &'static str {
        match self {
            Self::Full => MANAGED,
            Self::Nano => "cohere-transcribe-2.0-nano-8bit-mlx",
        }
    }

    fn assets(self) -> &'static Weights {
        match self {
            Self::Full => &ASSETS.full,
            Self::Nano => &ASSETS.nano,
        }
    }
}

pub(crate) fn size_bytes(variant: Variant) -> u64 {
    ASSETS.python.size
        + ASSETS
            .wheels
            .iter()
            .chain(&variant.assets().weights)
            .map(|a| a.size)
            .sum::<u64>()
}

pub(crate) fn weights_url(variant: Variant) -> String {
    format!(
        "https://huggingface.co/mlx-community/{}/resolve/{}/",
        variant.managed().trim_end_matches("-mlx"),
        variant.assets().revision
    )
}

fn complete_weights(variant: Variant, dir: &Path) -> bool {
    variant.assets().weights.iter().all(|a| {
        dir.join(&a.url)
            .metadata()
            .is_ok_and(|m| m.is_file() && m.len() == a.size)
    })
}

// Keep the original setup script's files separate. A managed uninstall must
// never remove a user's virtual environment or manually installed weights.
pub(crate) struct Installation {
    pub directory: &'static str,
    pub python: PathBuf,
    pub weights: PathBuf,
}

pub(crate) fn paths(variant: Variant, app: &Path) -> Option<Installation> {
    let models = app.join("models");
    let managed = models.join(variant.managed());
    if managed.join(PYTHON).is_file()
        && managed.join("python").join(MLX_MODULE).is_file()
        && complete_weights(variant, &managed.join("weights"))
    {
        return Some(Installation {
            directory: variant.managed(),
            python: managed.join(PYTHON),
            weights: managed.join("weights"),
        });
    }
    if variant != Variant::Full {
        return None;
    }
    let legacy = app.join(LEGACY_RUNTIME);
    if legacy.join("bin/python").is_file()
        && legacy.join(MLX_MODULE).is_file()
        && complete_weights(variant, &models.join(DIRECTORY))
    {
        return Some(Installation {
            directory: DIRECTORY,
            python: legacy.join("bin/python"),
            weights: models.join(DIRECTORY),
        });
    }
    None
}

fn verify(path: &Path, expected: &Asset) -> Result<()> {
    // Hardware-accelerated SHA-256 keeps verification of the 2.57 GB
    // safetensors file short, including in unoptimized desktop builds.
    let mut hash = digest::Context::new(&digest::SHA256);
    let mut file = File::open(path)?;
    let mut buffer = vec![0; 256 * 1024];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hash.update(&buffer[..read]);
    }
    let checksum: String = hash
        .finish()
        .as_ref()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    if file.metadata()?.len() != expected.size || checksum != expected.sha256 {
        fs::remove_file(path)?;
        bail!(
            "Verification failed for {}. Retry the download.",
            path.file_name().unwrap().to_string_lossy()
        );
    }
    Ok(())
}

async fn download(
    client: &reqwest::Client,
    url: &str,
    path: &Path,
    asset: &Asset,
    mut progress: impl FnMut(u64),
) -> Result<()> {
    fs::create_dir_all(path.parent().unwrap())?;
    let mut bytes = path.metadata().map(|m| m.len()).unwrap_or_default();
    if bytes != asset.size {
        let mut request = client.get(url);
        if bytes > 0 && bytes < asset.size {
            request = request.header("Range", format!("bytes={bytes}-"));
        }
        let mut response = request.send().await?.error_for_status()?;
        // A server may ignore Range. Never concatenate two copies of a file.
        if response.status() != reqwest::StatusCode::PARTIAL_CONTENT {
            bytes = 0;
        }
        let mut file = File::options()
            .create(true)
            .write(true)
            .append(bytes > 0)
            .truncate(bytes == 0)
            .open(path)?;
        while let Some(chunk) = response.chunk().await? {
            bytes += chunk.len() as u64;
            ensure!(bytes <= asset.size, "Unexpected download size");
            file.write_all(&chunk)?;
            progress(bytes);
        }
    }
    progress(bytes);
    Ok(())
}

fn wheel_path(staging: &Path, asset: &Asset) -> PathBuf {
    staging
        .join("wheels")
        .join(asset.url.rsplit('/').next().unwrap())
}

async fn fetch(variant: Variant, staging: &Path, mut progress: impl FnMut(u64)) -> Result<()> {
    let client = reqwest::Client::builder()
        .https_only(true)
        .connect_timeout(Duration::from_secs(20))
        .read_timeout(Duration::from_secs(45))
        .build()?;
    let mut completed = 0;
    let mut last = Instant::now();
    let assets = std::iter::once((
        &ASSETS.python,
        staging.join("python.tar.gz"),
        ASSETS.python.url.clone(),
    ))
    .chain(
        ASSETS
            .wheels
            .iter()
            .map(|a| (a, wheel_path(staging, a), a.url.clone())),
    )
    .chain(variant.assets().weights.iter().map(|a| {
        (
            a,
            staging.join("weights").join(&a.url),
            format!("{}{}", weights_url(variant), a.url),
        )
    }));
    for (asset, path, url) in assets {
        download(&client, &url, &path, asset, |bytes| {
            if last.elapsed() >= Duration::from_millis(100) {
                progress(completed + bytes);
                last = Instant::now();
            }
        })
        .await
        .map_err(|e| {
            // Redirect URLs can contain temporary signatures.
            let detail = if let Some(http) = e.downcast_ref::<reqwest::Error>() {
                http.status()
                    .map(|s| s.to_string())
                    .unwrap_or_else(|| "connection failed".into())
            } else {
                e.to_string()
            };
            anyhow::anyhow!(
                "Could not download {} ({detail}). Retry to resume.",
                path.file_name().unwrap().to_string_lossy()
            )
        })?;
        completed += asset.size;
    }
    progress(completed);
    Ok(())
}

fn unpack(variant: Variant, staging: &Path, target: &Path) -> Result<()> {
    // Extract only after every file has passed its pinned SHA-256 check.
    verify(&staging.join("python.tar.gz"), &ASSETS.python)?;
    for wheel in &ASSETS.wheels {
        verify(&wheel_path(staging, wheel), wheel)?;
    }
    for weight in &variant.assets().weights {
        verify(&staging.join("weights").join(&weight.url), weight)?;
    }
    let temp = tempfile::tempdir_in(staging)?;
    let archive = File::open(staging.join("python.tar.gz"))?;
    tar::Archive::new(GzDecoder::new(archive)).unpack(temp.path())?;
    let output = Command::new(temp.path().join(PYTHON))
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", temp.path())
        .env("TMPDIR", temp.path())
        .args([
            "-I",
            "-B",
            "-m",
            "pip",
            "--isolated",
            "--disable-pip-version-check",
            "install",
            "--no-index",
            "--no-deps",
            "--no-cache-dir",
            "--no-compile",
            "--only-binary=:all:",
        ])
        .args(ASSETS.wheels.iter().map(|a| wheel_path(staging, a)))
        .output()
        .context("Cannot start the bundled Cohere installer")?;
    if !output.status.success() {
        log::warn!(
            "Cohere runtime setup failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        bail!("Could not install the Cohere runtime. Check free space and retry.");
    }
    fs::rename(staging.join("weights"), temp.path().join("weights"))?;
    // Only the app-owned bundle can be replaced when repairing a partial install.
    if target.exists() {
        fs::remove_dir_all(target)?;
    }
    fs::rename(temp.path(), target)?;
    if let Err(e) = fs::remove_dir_all(staging) {
        log::warn!("Could not clear Cohere downloads: {e}");
    }
    Ok(())
}

pub(crate) async fn install(
    variant: Variant,
    models: &Path,
    cancel: &AtomicBool,
    progress: impl FnMut(u64),
    extracting: impl FnOnce(),
) -> Result<()> {
    ensure!(!cancel.load(Ordering::Relaxed), "Download cancelled");
    let staging = models.join(format!("{}.installing", variant.managed()));
    let target = models.join(variant.managed());
    tokio::select! {
        result = fetch(variant, &staging, progress) => result?,
        _ = async {
            while !cancel.load(Ordering::Relaxed) {
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        } => bail!("Download cancelled"),
    }
    ensure!(!cancel.load(Ordering::Relaxed), "Download cancelled");
    extracting();
    tauri::async_runtime::spawn_blocking(move || unpack(variant, &staging, &target)).await?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cohere_cancel_does_not_publish_or_discard_an_interrupted_download() {
        let app = tempfile::tempdir().unwrap();
        let models = app.path().join("models");
        let partial = models
            .join(format!("{MANAGED}.installing"))
            .join("python.tar.gz");
        fs::create_dir_all(partial.parent().unwrap()).unwrap();
        fs::write(&partial, b"partial").unwrap();
        let error = tauri::async_runtime::block_on(install(
            Variant::Full,
            &models,
            &AtomicBool::new(true),
            |_| panic!("should not download"),
            || panic!("should not install"),
        ))
        .unwrap_err();
        assert_eq!(error.to_string(), "Download cancelled");
        assert_eq!(fs::read(partial).unwrap(), b"partial");
        assert!(!models.join(MANAGED).exists());
    }

    #[test]
    fn cohere_rejects_corrupt_assets_and_incomplete_installs() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("models").join(MANAGED);
        let file = root.join(PYTHON);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        File::create(&file)
            .unwrap()
            .set_len(ASSETS.python.size)
            .unwrap();
        assert!(verify(&file, &ASSETS.python).is_err());
        assert!(!file.exists());
        File::create(&file).unwrap();
        assert!(paths(Variant::Full, dir.path()).is_none());
        for a in &ASSETS.full.weights {
            let file = root.join("weights").join(&a.url);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            File::create(file).unwrap().set_len(a.size).unwrap();
        }
        assert!(paths(Variant::Full, dir.path()).is_none());
        let module = root.join("python").join(MLX_MODULE);
        fs::create_dir_all(module.parent().unwrap()).unwrap();
        File::create(module).unwrap();
        assert!(paths(Variant::Nano, dir.path()).is_none());
        assert_eq!(
            paths(Variant::Full, dir.path()).unwrap().python,
            root.join(PYTHON)
        );
        fs::remove_file(root.join("weights/alignment_tokenizer/tokenizer.json")).unwrap();
        assert!(paths(Variant::Full, dir.path()).is_none());
    }

    #[test]
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    #[ignore = "downloads the pinned Cohere runtime and model into an isolated test directory"]
    fn cohere_download_and_load() {
        download_and_load(Variant::Full);
    }

    #[test]
    #[ignore = "downloads the pinned Nano runtime and model into an isolated test directory"]
    fn cohere_nano_download_and_load() {
        download_and_load(Variant::Nano);
    }

    fn download_and_load(variant: Variant) {
        let app = PathBuf::from(std::env::var_os("UTTR_COHERE_TEST_DIR").unwrap());
        assert!(super::super::supported());
        assert!(!app.join("models").join(variant.managed()).exists());
        let mut last = 0;
        tauri::async_runtime::block_on(install(
            variant,
            &app.join("models"),
            &AtomicBool::new(false),
            |bytes| {
                assert!(bytes >= last);
                if bytes / 100_000_000 > last / 100_000_000 {
                    eprintln!("{} MB", bytes / 1_000_000);
                }
                last = bytes;
            },
            || eprintln!("Verifying and installing"),
        ))
        .unwrap();
        eprintln!("Installed");
        assert_eq!(last, size_bytes(variant));
        assert_eq!(paths(variant, &app).unwrap().directory, variant.managed());
        super::super::CohereEngine::load(app, variant)
            .unwrap()
            .warm_up()
            .unwrap();
    }
}
