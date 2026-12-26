use anyhow::Result;
use hound::{WavSpec, WavWriter};
use log::debug;
use std::path::{Path, PathBuf};

use crate::audio_toolkit::constants::WHISPER_SAMPLE_RATE;

/// Save audio samples as a WAV file
pub async fn save_wav_file<P: AsRef<Path>>(file_path: P, samples: &[f32]) -> Result<()> {
    save_wav_file_owned(file_path.as_ref().to_path_buf(), samples.to_vec()).await
}

pub(crate) async fn save_wav_file_owned(file_path: PathBuf, samples: Vec<f32>) -> Result<()> {
    tokio::task::spawn_blocking(move || write_wav_file(file_path, samples)).await?
}

fn write_wav_file(file_path: PathBuf, samples: Vec<f32>) -> Result<()> {
    let spec = WavSpec {
        channels: 1,
        sample_rate: 16000,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };

    // Meeting IDs are visible to feed readers before Stop. Never overwrite a
    // pre-existing file or follow a symlink at the eventual WAV destination.
    let file = std::fs::File::create_new(&file_path)?;
    let mut writer = WavWriter::new(std::io::BufWriter::new(file), spec)?;

    // Convert f32 samples to i16 for WAV
    for sample in samples {
        let sample_i16 = (sample * i16::MAX as f32) as i16;
        writer.write_sample(sample_i16)?;
    }

    writer.finalize()?;
    debug!("Saved WAV file: {:?}", file_path);
    Ok(())
}

const PROXY_TRIM_WINDOW_SAMPLES: usize = (WHISPER_SAMPLE_RATE as usize) / 100;
const PROXY_TRIM_GUARD_SAMPLES: usize = PROXY_TRIM_WINDOW_SAMPLES / 2;
const PROXY_TRIM_SILENT_RMS: f32 = 0.0025;
const PROXY_TRIM_SILENT_PEAK: f32 = 0.015;

fn is_quiet_audio_window(samples: &[f32]) -> bool {
    if samples.is_empty() {
        return true;
    }

    let mut sum_squares = 0.0f64;
    let mut peak = 0.0f32;

    for &sample in samples {
        let abs = sample.abs();
        peak = peak.max(abs);
        sum_squares += f64::from(sample) * f64::from(sample);
    }

    let rms = (sum_squares / samples.len() as f64).sqrt() as f32;
    rms <= PROXY_TRIM_SILENT_RMS && peak <= PROXY_TRIM_SILENT_PEAK
}

pub fn trim_proxy_upload_audio(samples: &[f32]) -> Vec<f32> {
    if samples.is_empty() {
        return Vec::new();
    }

    let mut trimmed_end = samples.len();

    while trimmed_end > 0 {
        let window_start = trimmed_end.saturating_sub(PROXY_TRIM_WINDOW_SAMPLES);
        if is_quiet_audio_window(&samples[window_start..trimmed_end]) {
            trimmed_end = window_start;
            continue;
        }

        trimmed_end = (trimmed_end + PROXY_TRIM_GUARD_SAMPLES).min(samples.len());
        break;
    }

    if trimmed_end == 0 {
        Vec::new()
    } else {
        samples[..trimmed_end].to_vec()
    }
}

#[cfg(test)]
mod tests {
    use super::{save_wav_file, save_wav_file_owned, trim_proxy_upload_audio};

    #[tokio::test]
    async fn owned_wav_matches_borrowed_audio_and_rejects_overwrites() {
        let dir = tempfile::tempdir().unwrap();
        let borrowed = dir.path().join("borrowed.wav");
        let owned = dir.path().join("owned.wav");
        let samples = vec![-1.0, -0.5, 0.0, 0.5, 1.0];
        save_wav_file(&borrowed, &samples).await.unwrap();
        save_wav_file_owned(owned.clone(), samples).await.unwrap();

        let error = save_wav_file_owned(owned.clone(), vec![0.0])
            .await
            .unwrap_err();
        assert_eq!(
            error.downcast_ref::<std::io::Error>().unwrap().kind(),
            std::io::ErrorKind::AlreadyExists
        );
        assert_eq!(
            std::fs::read(owned).unwrap(),
            std::fs::read(borrowed).unwrap()
        );
    }

    #[test]
    fn trims_short_clip_padding_from_proxy_audio() {
        let mut samples = vec![0.12f32; 180];
        samples.resize(20_000, 0.0);

        let trimmed = trim_proxy_upload_audio(&samples);

        assert!(trimmed.len() < samples.len());
        assert!(trimmed.len() >= 180);
        assert!(trimmed.iter().take(180).all(|sample| *sample > 0.0));
    }

    #[test]
    fn removes_all_silence_when_proxy_audio_is_quiet() {
        let samples = vec![0.0f32; 2_400];

        let trimmed = trim_proxy_upload_audio(&samples);

        assert!(trimmed.is_empty());
    }
}
