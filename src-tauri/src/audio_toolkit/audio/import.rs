use anyhow::{anyhow, ensure, Result};
use rubato::{FftFixedIn, Resampler};
use std::fs::File;
use std::io::{BufWriter, Read, Seek, SeekFrom, Write};
use std::ops::Range;
use std::path::{Path, PathBuf};
use symphonia::core::audio::{AudioBufferRef, SampleBuffer};
use symphonia::core::codecs::DecoderOptions;
use symphonia::core::errors::Error as SymphoniaError;
use symphonia::core::formats::FormatOptions;
use symphonia::core::io::{MediaSource, MediaSourceStream, MediaSourceStreamOptions};
use symphonia::core::meta::MetadataOptions;
use symphonia::core::probe::Hint;
use symphonia::default::{get_codecs, get_probe};

const TARGET_SAMPLE_RATE: u32 = 16_000;
const RESAMPLER_CHUNK_SIZE: usize = 1024;
const SUPPORTED_EXTENSIONS: &[&str] = &["wav", "mp3", "m4a", "aac", "ogg"];
const MAX_AUDIO_IMPORT_BYTES: u64 = 512 * 1024 * 1024;
const MAX_AUDIO_IMPORT_SECONDS: usize = 2 * 60 * 60;

#[derive(Debug, Clone)]
pub struct ImportedAudioFile {
    pub path: PathBuf,
    pub sample_rate: u32,
    pub samples: Vec<f32>,
}

/// Only microphone smoke fixtures need the whole recording in memory.
pub fn import_audio_file(path: impl AsRef<Path>) -> Result<ImportedAudioFile> {
    let path = path.as_ref();
    let mut staged = stage_audio_file(path, || false)?;
    Ok(ImportedAudioFile {
        path: path.to_path_buf(),
        sample_rate: TARGET_SAMPLE_RATE,
        samples: staged.read_samples(0..staged.sample_count(), || false)?,
    })
}

#[derive(Debug)]
pub struct StagedAudioFile {
    file: File,
    sample_count: usize,
}

impl StagedAudioFile {
    pub fn sample_count(&self) -> usize {
        self.sample_count
    }

    pub fn read_samples(
        &mut self,
        range: Range<usize>,
        mut cancelled: impl FnMut() -> bool,
    ) -> Result<Vec<f32>> {
        ensure!(
            range.start <= range.end && range.end <= self.sample_count,
            "Invalid audio range"
        );
        ensure!(!cancelled(), "Transcription cancelled");
        self.file.seek(SeekFrom::Start(range.start as u64 * 4))?;
        let mut samples = Vec::with_capacity(range.len());
        let mut buffer = [0u8; 64 * 1024];
        while samples.len() < range.len() {
            ensure!(!cancelled(), "Transcription cancelled");
            let bytes = buffer.len().min((range.len() - samples.len()) * 4);
            self.file.read_exact(&mut buffer[..bytes])?;
            samples.extend(
                buffer[..bytes]
                    .chunks_exact(4)
                    .map(|b| f32::from_le_bytes(b.try_into().unwrap())),
            );
        }
        Ok(samples)
    }
}

fn open_audio_file(path: &Path) -> Result<(File, u64)> {
    if !path.exists() {
        return Err(anyhow!("The selected audio file could not be found."));
    }

    if !path.is_file() {
        return Err(anyhow!("The selected path is not a file."));
    }

    let file = File::open(path)?;
    let size = file.metadata()?.len();
    if size > MAX_AUDIO_IMPORT_BYTES {
        return Err(anyhow!(
            "The selected audio file is too large. Choose a file under 512 MB."
        ));
    }

    let extension =
        normalized_extension(path).ok_or_else(|| anyhow!(unsupported_format_message(None)))?;

    if !SUPPORTED_EXTENSIONS.contains(&extension.as_str()) {
        return Err(anyhow!(unsupported_format_message(Some(&extension))));
    }

    Ok((file, size))
}

fn max_decoded_samples_for_rate(sample_rate: u32) -> usize {
    sample_rate as usize * MAX_AUDIO_IMPORT_SECONDS
}

fn normalized_extension(path: &Path) -> Option<String> {
    path.extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| ext.to_ascii_lowercase())
}

fn unsupported_format_message(extension: Option<&str>) -> String {
    let supported = SUPPORTED_EXTENSIONS.join(", ");
    match extension {
        Some(extension) => format!(
            "Unsupported audio format '.{}'. Supported formats: {}.",
            extension, supported
        ),
        None => format!(
            "Unsupported audio format. Supported formats: {}.",
            supported
        ),
    }
}

pub fn stage_audio_file(
    path: impl AsRef<Path>,
    mut cancelled: impl FnMut() -> bool,
) -> Result<StagedAudioFile> {
    let path = path.as_ref();
    ensure!(!cancelled(), "Transcription cancelled");
    let (file, size) = open_audio_file(path)?;
    let mss = MediaSourceStream::new(Box::new(file), MediaSourceStreamOptions::default());

    let mut hint = Hint::new();
    if let Some(extension) = normalized_extension(path) {
        hint.with_extension(&extension);
    }

    let probed = get_probe().format(
        &hint,
        mss,
        &FormatOptions::default(),
        &MetadataOptions::default(),
    )?;

    let mut format = probed.format;
    let track = format.default_track().ok_or_else(|| {
        anyhow!("The selected audio file does not contain a supported audio track.")
    })?;

    let track_id = track.id;
    let mut decoder = get_codecs().make(&track.codec_params, &DecoderOptions::default())?;
    // WAV data length is exact. Compressed tracks may only report an estimate.
    let wav_frames = track
        .codec_params
        .n_frames
        .filter(|_| normalized_extension(path).as_deref() == Some("wav"));
    let mut writer = None;
    let mut mono = Vec::new();
    let mut interleaved = None;
    loop {
        ensure!(!cancelled(), "Transcription cancelled");
        let packet = match format.next_packet() {
            Ok(packet) => packet,
            Err(SymphoniaError::ResetRequired) => {
                return Err(anyhow!(
                    "The selected audio file requires decoder reset, which is not supported."
                ));
            }
            Err(SymphoniaError::IoError(err))
                if err.kind() == std::io::ErrorKind::UnexpectedEof =>
            {
                break;
            }
            Err(err) => return Err(err.into()),
        };

        if packet.track_id() != track_id {
            continue;
        }

        let decoded = match decoder.decode(&packet) {
            Ok(decoded) => decoded,
            Err(SymphoniaError::IoError(err))
                if err.kind() == std::io::ErrorKind::UnexpectedEof =>
            {
                break;
            }
            Err(SymphoniaError::DecodeError(_)) => continue,
            Err(SymphoniaError::ResetRequired) => {
                return Err(anyhow!(
                    "The selected audio file requires decoder reset, which is not supported."
                ));
            }
            Err(err) => return Err(err.into()),
        };

        // The decoded rate can come from codec-specific configuration rather
        // than the container. Keep it fixed across packets.
        let rate = decoded.spec().rate;
        let writer = match &mut writer {
            Some(writer) => writer,
            None => writer.insert(AudioWriter::new(rate)?),
        };
        ensure!(
            rate == writer.input_rate,
            "The selected audio file changed sample rate."
        );
        mono.clear();
        append_mono_samples(decoded, &mut mono, &mut interleaved);
        writer.push(&mono)?;
    }
    ensure!(!cancelled(), "Transcription cancelled");
    ensure!(
        format.into_inner().byte_len() == Some(size),
        "The selected audio file changed during import."
    );
    let writer = writer
        .ok_or_else(|| anyhow!("The selected audio file did not contain any audio samples."))?;
    ensure!(
        wav_frames.is_none_or(|frames| writer.input_count as u64 == frames),
        "The selected WAV file is incomplete."
    );
    writer.finish()
}

fn append_mono_samples(
    decoded: AudioBufferRef<'_>,
    output: &mut Vec<f32>,
    interleaved: &mut Option<SampleBuffer<f32>>,
) {
    let spec = *decoded.spec();
    let channel_count = spec.channels.count();
    let allocate = || SampleBuffer::new(decoded.capacity() as u64, spec);
    let sample_buffer = interleaved.get_or_insert_with(allocate);
    if sample_buffer.capacity() < decoded.capacity() * channel_count {
        *sample_buffer = allocate();
    }
    sample_buffer.copy_interleaved_ref(decoded);

    if channel_count <= 1 {
        output.extend_from_slice(sample_buffer.samples());
        return;
    }

    for frame in sample_buffer.samples().chunks(channel_count) {
        let sum: f32 = frame.iter().copied().sum();
        output.push(sum / channel_count as f32);
    }
}

struct AudioWriter {
    file: BufWriter<File>,
    input_rate: u32,
    input_count: usize,
    output_count: usize,
    resampler: Option<FftFixedIn<f32>>,
    resampled: Vec<Vec<f32>>,
    pending: Vec<f32>,
    bytes: Vec<u8>,
}

impl AudioWriter {
    fn new(input_rate: u32) -> Result<Self> {
        let resampler = if input_rate == TARGET_SAMPLE_RATE {
            None
        } else {
            Some(FftFixedIn::new(
                input_rate as usize,
                TARGET_SAMPLE_RATE as usize,
                RESAMPLER_CHUNK_SIZE,
                1,
                1,
            )?)
        };
        // Linux O_TMPFILE can inherit broader permissions than the named-file fallback.
        // Restrict the anonymous file before writing any audio to it.
        let file = tempfile::tempfile()?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
        }
        Ok(Self {
            file: BufWriter::new(file),
            input_rate,
            input_count: 0,
            output_count: 0,
            resampled: resampler
                .as_ref()
                .map(|r| r.output_buffer_allocate(true))
                .unwrap_or_default(),
            resampler,
            pending: Vec::with_capacity(RESAMPLER_CHUNK_SIZE),
            bytes: Vec::new(),
        })
    }

    fn push(&mut self, mut samples: &[f32]) -> Result<()> {
        ensure!(
            samples.len() <= max_decoded_samples_for_rate(self.input_rate) - self.input_count,
            "The selected audio file is too long. Choose a file under 2 hours."
        );
        self.input_count += samples.len();
        if self.resampler.is_none() {
            return self.write_samples(samples);
        }
        while !samples.is_empty() {
            let take = (RESAMPLER_CHUNK_SIZE - self.pending.len()).min(samples.len());
            self.pending.extend_from_slice(&samples[..take]);
            samples = &samples[take..];
            if self.pending.len() == RESAMPLER_CHUNK_SIZE {
                self.process_block(usize::MAX)?;
            }
        }
        Ok(())
    }

    fn process_block(&mut self, limit: usize) -> Result<()> {
        let mut output = std::mem::take(&mut self.resampled);
        let (_, written) = self.resampler.as_mut().unwrap().process_into_buffer(
            &[&self.pending],
            &mut output,
            None,
        )?;
        self.pending.clear();
        let result = self.write_samples(&output[0][..written.min(limit)]);
        self.resampled = output;
        result
    }

    fn write_samples(&mut self, samples: &[f32]) -> Result<()> {
        self.bytes.clear();
        self.bytes
            .extend(samples.iter().flat_map(|s| s.to_le_bytes()));
        self.file.write_all(&self.bytes)?;
        self.output_count += samples.len();
        Ok(())
    }

    fn finish(mut self) -> Result<StagedAudioFile> {
        ensure!(
            self.input_count > 0,
            "The selected audio file did not contain any audio samples."
        );
        let expected = (self.input_count as f64 * TARGET_SAMPLE_RATE as f64
            / self.input_rate as f64)
            .round() as usize;
        ensure!(
            expected > 0,
            "The selected audio file did not contain any usable audio."
        );
        // The FFT can retain frames even after an exact 1024-sample block.
        // Only pad at EOF, draining until the original duration is covered.
        while self.output_count < expected {
            self.pending.resize(RESAMPLER_CHUNK_SIZE, 0.0);
            self.process_block(expected - self.output_count)?;
        }
        let file = self.file.into_inner()?;
        ensure!(
            file.metadata()?.len() == expected as u64 * 4,
            "Incomplete staged audio"
        );
        Ok(StagedAudioFile {
            file,
            sample_count: expected,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_unsupported_extensions() {
        let fixture = tempfile::NamedTempFile::with_suffix(".invalid").expect("fixture");
        let result = import_audio_file(fixture.path());
        let err = result.expect_err("unsupported extension should fail");
        assert!(err.to_string().contains("Unsupported audio format"));
    }

    #[test]
    fn reused_buffer_handles_more_channels_and_a_short_final_packet() {
        use symphonia::core::audio::{AsAudioBufferRef, AudioBuffer, Layout, Signal, SignalSpec};

        let mut mono = Vec::new();
        let mut interleaved = None;
        for (layout, frames) in [(Layout::Mono, 3), (Layout::Stereo, 3), (Layout::Mono, 1)] {
            let spec = SignalSpec::new_with_layout(16_000, layout);
            let mut packet = AudioBuffer::<f32>::new(3, spec);
            packet.render_reserved(Some(frames));
            for channel in 0..spec.channels.count() {
                packet.chan_mut(channel).fill(channel as f32);
            }
            append_mono_samples(packet.as_audio_buffer_ref(), &mut mono, &mut interleaved);
        }
        assert_eq!(mono, [0., 0., 0., 0.5, 0.5, 0.5, 0.]);
        assert_eq!(interleaved.unwrap().capacity(), 6);
    }

    #[test]
    fn rejects_files_over_import_size_limit_before_decoding() {
        let fixture = tempfile::NamedTempFile::with_suffix(".wav").expect("fixture");
        fixture.as_file().set_len(MAX_AUDIO_IMPORT_BYTES).unwrap();
        open_audio_file(fixture.path()).unwrap();
        fixture
            .as_file()
            .set_len(MAX_AUDIO_IMPORT_BYTES + 1)
            .expect("set fixture size");

        let result = import_audio_file(fixture.path());

        let err = result.expect_err("oversized file should fail");
        assert!(err.to_string().contains("too large"));
    }

    fn stereo_wav(rate: u32, frames: usize) -> (tempfile::NamedTempFile, Vec<f32>) {
        let file = tempfile::NamedTempFile::with_suffix(".wav").unwrap();
        let mut wav = hound::WavWriter::create(
            file.path(),
            hound::WavSpec {
                channels: 2,
                sample_rate: rate,
                bits_per_sample: 16,
                sample_format: hound::SampleFormat::Int,
            },
        )
        .unwrap();
        let mut mono = Vec::new();
        for i in 0..frames {
            let left = ((i % 41) as i16 - 20) * 1024;
            let right = ((i % 13) as i16 - 6) * 1024;
            wav.write_sample(left).unwrap();
            wav.write_sample(right).unwrap();
            mono.push(f32::from(left + right) / 65_536.0);
        }
        wav.finalize().unwrap();
        (file, mono)
    }

    #[test]
    fn resamples_audio_to_target_rate() {
        for (rate, frames) in [
            (44_100, 44_100),
            (44_100, 8192),
            (48_000, 16_315),
            (8000, 2011),
        ] {
            let (wav, mut mono) = stereo_wav(rate, frames);
            let mut staged = stage_audio_file(wav.path(), || false).unwrap();
            let count = (frames as f64 * 16_000.0 / rate as f64).round() as usize;
            assert_eq!(staged.sample_count(), count);

            // Reference blocks ignore packet boundaries. Both exact and partial
            // last blocks can leave input in the FFT after one zero padding.
            let mut reference = FftFixedIn::new(rate as usize, 16_000, 1024, 1, 1).unwrap();
            mono.resize(frames + 3072, 0.0);
            let expected: Vec<_> = mono
                .chunks_exact(1024)
                .flat_map(|chunk| reference.process(&[chunk], None).unwrap().remove(0))
                .take(count)
                .collect();
            assert_eq!(staged.read_samples(0..count, || false).unwrap(), expected);
        }
    }

    #[test]
    fn cancellation_stops_decode_and_range_reads_between_blocks() {
        let (wav, mono) = stereo_wav(16_000, 50_000);
        let mut polls = 0;
        let result = stage_audio_file(wav.path(), || {
            polls += 1;
            polls == 5
        });
        assert_eq!(result.unwrap_err().to_string(), "Transcription cancelled");

        let mut staged = stage_audio_file(wav.path(), || false).unwrap();
        let mut polls = 0;
        let result = staged.read_samples(0..mono.len(), || {
            polls += 1;
            polls == 3
        });
        assert_eq!(result.unwrap_err().to_string(), "Transcription cancelled");
        for range in [0..40_000, 8000..50_000] {
            assert_eq!(
                staged.read_samples(range.clone(), || false).unwrap(),
                mono[range]
            );
        }
        assert!(staged.read_samples(0..mono.len() + 1, || false).is_err());
    }

    #[test]
    fn rejects_incomplete_audio_before_a_range_can_be_read() {
        let (wav, _) = stereo_wav(16_000, 5000);
        let mut polls = 0;
        let error = stage_audio_file(wav.path(), || {
            polls += 1;
            if polls == 3 {
                wav.as_file().set_len(MAX_AUDIO_IMPORT_BYTES + 1).unwrap();
            }
            false
        })
        .unwrap_err();
        assert!(error.to_string().contains("changed during import"));

        wav.as_file().set_len(12_000).unwrap();
        let error = stage_audio_file(wav.path(), || false).unwrap_err();
        assert!(error.to_string().contains("incomplete"));

        // Simulate a late write error while flushing the final buffered block.
        let mut writer = AudioWriter::new(16_000).unwrap();
        writer.file = BufWriter::new(File::open(wav.path()).unwrap());
        writer.push(&[0.5]).unwrap();
        assert!(writer.finish().is_err());
    }

    #[test]
    fn duration_is_checked_on_input_frames_before_resampling_or_rounding() {
        for rate in [16_000, 44_100, 48_000] {
            let mut writer = AudioWriter::new(rate).unwrap();
            writer.input_count = rate as usize * 7200 - 1;
            writer.push(&[0.5]).unwrap();
            assert!(writer
                .push(&[0.5])
                .unwrap_err()
                .to_string()
                .contains("too long"));
        }
    }

    #[cfg(unix)]
    #[test]
    fn staging_has_no_directory_entry_even_before_completion_or_cancellation() {
        use std::os::unix::fs::MetadataExt;
        let mut writer = AudioWriter::new(16_000).unwrap();
        writer.push(&[0.5]).unwrap();
        let metadata = writer.file.get_ref().metadata().unwrap();
        assert_eq!(metadata.nlink(), 0);
        assert_eq!(metadata.mode() & 0o077, 0);
        let staged = writer.finish().unwrap();
        assert_eq!(staged.file.metadata().unwrap().nlink(), 0);
    }
}
