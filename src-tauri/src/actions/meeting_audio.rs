//! Private 16 kHz mono staging. Only the meeting worker and Stop touch disk.
//! A crash leaves a headerless little-endian float timeline next to the
//! independent phrase queues. Only a finalized, synced WAV enters recordings.
use super::{
    meeting_speech::{LIMIT, SAMPLE_NS},
    FullSystemLiveChunk, FullSystemTranscriptionSource as Source,
    FullSystemTranscriptionSourceSamples as Block,
};
#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, BufWriter, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
};
use uuid::Uuid;

pub(super) const BLOCK: usize = 8192;
const MAX_SAMPLES: u64 = (u32::MAX as u64 - 44) / 2;

struct Storage {
    id: Uuid,
    folder: PathBuf,
    cleanup: AtomicBool,
    #[cfg(test)]
    temporary: Option<tempfile::TempDir>,
}

impl Storage {
    fn file(&self, name: &str) -> io::Result<File> {
        let mut options = OpenOptions::new();
        #[cfg(unix)]
        options.mode(0o600);
        options
            .create_new(true)
            .read(true)
            .write(true)
            .open(self.folder.join(name))
    }
}

impl Drop for Storage {
    fn drop(&mut self) {
        if self.cleanup.load(Ordering::Relaxed) {
            cleanup_stage(&self.folder);
        }
    }
}

fn cleanup_stage(folder: &Path) {
    if !folder.symlink_metadata().is_ok_and(|m| m.is_dir()) {
        return;
    }
    for name in [
        "mixed.f32le",
        "microphone.queue",
        "system.queue",
        "audio.wav",
    ] {
        let _ = fs::remove_file(folder.join(name));
    }
    if fs::remove_dir(&folder).is_err() {
        log::warn!("Could not remove private meeting staging directory");
    }
}

fn same_wav(folder: &Path, destination: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if folder.symlink_metadata().is_ok_and(|m| m.is_dir()) {
            if let (Ok(a), Ok(b)) = (
                folder.join("audio.wav").symlink_metadata(),
                destination.symlink_metadata(),
            ) {
                return a.is_file() && b.is_file() && a.dev() == b.dev() && a.ino() == b.ino();
            }
        }
    }
    false
}

pub(crate) struct MeetingWav {
    storage: Arc<Storage>,
    samples: u64,
}

impl MeetingWav {
    #[cfg(test)]
    pub(crate) fn test_audio(root: &Path, id: Uuid, samples: &[f32]) -> Self {
        let mut stage = AudioStage::create(root, id).unwrap();
        stage
            .mix(
                0,
                &Block {
                    source: Source::Microphone,
                    capture_ns: 0,
                    samples: samples.to_vec(),
                },
            )
            .unwrap();
        stage.close(0, None, 1., 1.).unwrap()
    }

    pub(crate) fn id(&self) -> Uuid {
        self.storage.id
    }

    // After the last speech reader settles, release the private files even
    // when a slow live summary still owns the runtime.
    pub(crate) fn cleanup(&self) {
        if self.storage.cleanup.swap(false, Ordering::AcqRel) {
            cleanup_stage(&self.storage.folder);
        }
    }

    pub(crate) fn recover(root: &Path, id: Uuid, destination: &Path) -> anyhow::Result<()> {
        let folder = root.join(format!("meeting-stage-{id}"));
        anyhow::ensure!(folder.symlink_metadata()?.is_dir());
        let source = folder.join("audio.wav");
        let meta = source.symlink_metadata()?;
        anyhow::ensure!(meta.is_file());
        let reader = hound::WavReader::open(&source)?;
        let spec = reader.spec();
        anyhow::ensure!(
            spec.channels == 1
                && spec.sample_rate == 16_000
                && spec.bits_per_sample == 16
                && meta.len() == 44 + 2 * u64::from(reader.duration())
        );
        match fs::hard_link(&source, destination) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                anyhow::ensure!(
                    same_wav(&folder, destination),
                    "meeting destination changed"
                );
            }
            Err(error) => return Err(error.into()),
        }
        #[cfg(unix)]
        File::open(destination.parent().unwrap())?.sync_all()?;
        Ok(())
    }

    pub(crate) fn cleanup_recovered(root: &Path, id: Uuid, destination: &Path) {
        let folder = root.join(format!("meeting-stage-{id}"));
        if same_wav(&folder, destination) {
            cleanup_stage(&folder);
        }
    }

    pub(crate) fn path(&self) -> PathBuf {
        self.storage.folder.join("audio.wav")
    }

    pub(super) fn is_empty(&self) -> bool {
        self.samples == 0
    }

    pub(crate) fn discard(&self) {
        self.storage.cleanup.store(true, Ordering::Relaxed);
    }

    pub(crate) fn publish(&self, destination: &Path) -> io::Result<()> {
        // Both paths live in app data. A hard link atomically exposes the
        // complete file and fails if any file or symlink already has the name.
        fs::hard_link(self.path(), destination)?;
        #[cfg(unix)]
        File::open(destination.parent().unwrap())?.sync_all()?;
        Ok(())
    }
}

pub(super) struct AudioStage {
    mix: File,
    samples: u64,
    // Keep the original mono recovery file usable after a crash. A private,
    // anonymous mic timeline lets Stop separate the two sources even in overlap.
    mic_track: File,
    mic_samples: u64,
    microphone: PhraseQueue,
    system: PhraseQueue,
    storage: Arc<Storage>,
}

impl AudioStage {
    pub(super) fn create(root: &Path, id: Uuid) -> io::Result<Self> {
        let folder = root.join(format!("meeting-stage-{id}"));
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        builder.mode(0o700);
        builder.create(&folder)?;
        let storage = Arc::new(Storage {
            id,
            folder,
            cleanup: AtomicBool::new(true),
            #[cfg(test)]
            temporary: None,
        });
        let stage = Self {
            mix: storage.file("mixed.f32le")?,
            samples: 0,
            mic_track: tempfile::tempfile_in(&storage.folder)?,
            mic_samples: 0,
            microphone: PhraseQueue::new(storage.file("microphone.queue")?),
            system: PhraseQueue::new(storage.file("system.queue")?),
            storage,
        };
        // Once capture starts, only deliberate discard or successful
        // publication allows us to remove the original audio.
        stage.storage.cleanup.store(false, Ordering::Relaxed);
        Ok(stage)
    }

    #[cfg(test)]
    pub(super) fn temporary() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let mut stage = Self::create(dir.path(), Uuid::new_v4()).unwrap();
        Arc::get_mut(&mut stage.storage).unwrap().temporary = Some(dir);
        stage
    }

    pub(super) fn mix(&mut self, origin_ns: u64, block: &Block) -> io::Result<()> {
        let skip = origin_ns
            .saturating_sub(block.capture_ns)
            .div_ceil(SAMPLE_NS) as usize;
        let mut start = block.capture_ns.saturating_sub(origin_ns) / SAMPLE_NS;
        for samples in block.samples.get(skip..).unwrap_or_default().chunks(BLOCK) {
            let end = start + samples.len() as u64;
            if end > MAX_SAMPLES {
                return Err(io::Error::other("Meeting exceeds the WAV size limit"));
            }
            Self::add_samples(&mut self.mix, self.samples, start, samples)?;
            if block.source == Source::Microphone {
                Self::add_samples(&mut self.mic_track, self.mic_samples, start, samples)?;
                self.mic_samples = self.mic_samples.max(end);
            }
            self.samples = self.samples.max(end);
            start = end;
        }
        Ok(())
    }

    fn add_samples(file: &mut File, length: u64, start: u64, samples: &[f32]) -> io::Result<()> {
        // Seeking beyond EOF leaves silence without allocating the gap.
        let offset = SeekFrom::Start(start * 4);
        file.seek(offset)?;
        let overlap = length.saturating_sub(start).min(samples.len() as u64) as usize;
        let mut bytes = vec![0; samples.len() * 4];
        if overlap != 0 {
            file.read_exact(&mut bytes[..overlap * 4])?;
            file.seek(offset)?;
        }
        for (out, sample) in bytes.chunks_exact_mut(4).zip(samples) {
            let previous = f32::from_le_bytes(out[..].try_into().unwrap());
            // Retain float headroom until the two gains have been applied.
            out.copy_from_slice(&(previous + sample).to_le_bytes());
        }
        file.write_all(&bytes)
    }

    fn queue(&mut self, source: Source) -> &mut PhraseQueue {
        match source {
            Source::Microphone => &mut self.microphone,
            Source::SystemAudio => &mut self.system,
        }
    }

    pub(super) fn enqueue(&mut self, chunk: FullSystemLiveChunk) -> io::Result<()> {
        self.queue(chunk.source_samples[0].source).push(chunk)
    }

    pub(super) fn pending_start_ns(&self) -> Option<u64> {
        self.microphone
            .pending_since
            .into_iter()
            .chain(self.system.pending_since)
            .min()
    }

    pub(super) fn pop_ready(
        &mut self,
        source: Option<Source>,
    ) -> io::Result<Option<FullSystemLiveChunk>> {
        let source = source.unwrap_or_else(|| {
            if self.microphone.pending_since.is_some() {
                Source::Microphone
            } else {
                Source::SystemAudio
            }
        });
        self.queue(source).pop(source)
    }

    pub(super) fn close(
        &mut self,
        minimum: u64,
        cutoff: Option<u64>,
        mic_gain: f32,
        system_gain: f32,
    ) -> anyhow::Result<MeetingWav> {
        let samples = self.samples.min(cutoff.unwrap_or(u64::MAX)).max(minimum);
        anyhow::ensure!(samples <= MAX_SAMPLES, "Meeting exceeds the WAV size limit");
        self.mix.set_len(samples * 4)?;
        self.mix.sync_all()?;
        self.mix.rewind()?;
        self.mic_track.set_len(samples * 4)?;
        self.mic_track.rewind()?;
        let wav = self.storage.file("audio.wav")?;
        let spec = hound::WavSpec {
            channels: 1,
            sample_rate: 16_000,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };
        let mut writer = hound::WavWriter::new(BufWriter::new(&wav), spec)?;
        let mut bytes = vec![0; BLOCK * 4];
        let mut mic_bytes = vec![0; BLOCK * 4];
        let adjusted = mic_gain != 1. || system_gain != 1.;
        let mut remaining = samples;
        while remaining > 0 {
            let count = remaining.min(BLOCK as u64);
            let block = &mut bytes[..count as usize * 4];
            let mic_block = &mut mic_bytes[..block.len()];
            self.mix.read_exact(block)?;
            self.mic_track.read_exact(mic_block)?;
            for (raw, mic) in block.chunks_exact(4).zip(mic_block.chunks_exact(4)) {
                let sum = f32::from_le_bytes(raw.try_into().unwrap());
                let mic = f32::from_le_bytes(mic.try_into().unwrap());
                let mut sample = mic * mic_gain + (sum - mic) * system_gain;
                // Smooth occasional peaks above the speech target without
                // lowering the rest of the recording for one loud transient.
                if adjusted && sample.abs() > 0.8 {
                    let over = sample.abs() - 0.8;
                    sample = sample.signum() * (0.8 + 0.2 * over / (0.2 + over));
                }
                writer.write_sample((sample.clamp(-1., 1.) * i16::MAX as f32) as i16)?;
            }
            remaining -= count;
        }
        writer.finalize()?;
        wav.sync_all()?;
        // Release scratch space even if a slow summary keeps the stage alive.
        // Closing the anonymous file also releases it if truncation fails.
        let _ = self.mic_track.set_len(0);
        #[cfg(unix)]
        File::open(&self.storage.folder)?.sync_all()?;
        Ok(MeetingWav {
            storage: self.storage.clone(),
            samples,
        })
    }

    #[cfg(test)]
    pub(super) fn read_mix(&mut self) -> Vec<f32> {
        self.mix.rewind().unwrap();
        let mut bytes = Vec::new();
        self.mix.read_to_end(&mut bytes).unwrap();
        bytes
            .chunks_exact(4)
            .map(|b| f32::from_le_bytes(b.try_into().unwrap()))
            .collect()
    }
}

// Each record is a host timestamp, sample count and unmixed float samples.
// Keep constant-size cursors and time bounds, even for hours of backlog.
struct PhraseQueue {
    ready: Option<FullSystemLiveChunk>,
    file: File,
    head: u64,
    end: u64,
    pending_since: Option<u64>,
    ordered_tail: Option<u64>,
}

impl PhraseQueue {
    fn new(file: File) -> Self {
        Self {
            ready: None,
            file,
            head: 0,
            end: 0,
            pending_since: None,
            ordered_tail: None,
        }
    }

    fn push(&mut self, chunk: FullSystemLiveChunk) -> io::Result<()> {
        let block = &chunk.source_samples[0];
        // The recovery mix is already on disk. Keep one bounded phrase per
        // source ready for transcription, only when no older phrases remain.
        if self.pending_since.is_none()
            && chunk.source_samples.len() == 1
            && (1..=LIMIT).contains(&block.samples.len())
        {
            self.pending_since = Some(block.capture_ns);
            self.ordered_tail = Some(block.capture_ns);
            self.ready = Some(chunk);
            return Ok(());
        }

        let mut bytes = Vec::with_capacity(12 + block.samples.len() * 4);
        bytes.extend(block.capture_ns.to_le_bytes());
        bytes.extend((block.samples.len() as u32).to_le_bytes());
        for sample in &block.samples {
            bytes.extend(sample.to_le_bytes());
        }
        self.file.seek(SeekFrom::Start(self.end))?;
        self.file.write_all(&bytes)?;
        if self.pending_since.is_none()
            || self
                .ordered_tail
                .is_some_and(|tail| tail <= block.capture_ns)
        {
            self.ordered_tail = Some(block.capture_ns);
        } else {
            // A clock jump invalidates FIFO timestamp order until this queue drains.
            self.ordered_tail = None;
        }
        self.pending_since = Some(self.pending_since.unwrap_or(u64::MAX).min(block.capture_ns));
        self.end += bytes.len() as u64;
        Ok(())
    }

    fn pop(&mut self, source: Source) -> io::Result<Option<FullSystemLiveChunk>> {
        if let Some(ready) = self.ready.take() {
            if self.head == self.end {
                self.pending_since = None;
                self.ordered_tail = None;
            }
            return Ok(Some(ready));
        }
        if self.head == self.end {
            return Ok(None);
        }
        self.file.seek(SeekFrom::Start(self.head))?;
        let mut header = [0; 12];
        self.file.read_exact(&mut header)?;
        let capture_ns = u64::from_le_bytes(header[..8].try_into().unwrap());
        let count = u32::from_le_bytes(header[8..].try_into().unwrap()) as usize;
        if !(1..=LIMIT).contains(&count) {
            return Err(io::Error::other("Invalid meeting phrase length"));
        }
        let mut bytes = vec![0; count * 4];
        self.file.read_exact(&mut bytes)?;
        let samples = bytes
            .chunks_exact(4)
            .map(|b| f32::from_le_bytes(b.try_into().unwrap()))
            .collect();
        self.head += 12 + bytes.len() as u64;
        if self.head == self.end {
            self.file.set_len(0)?;
            self.head = 0;
            self.end = 0;
            self.pending_since = None;
            self.ordered_tail = None;
        } else if self.ordered_tail.is_some() {
            // This phrase is now in flight ahead of the rest of its track.
            self.pending_since = Some(capture_ns);
        }
        Ok(Some(FullSystemLiveChunk {
            source_samples: vec![Block {
                source,
                capture_ns,
                samples,
            }],
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn block(index: usize, samples: Vec<f32>) -> Block {
        Block {
            capture_ns: index as u64 * SAMPLE_NS,
            samples,
            source: Source::Microphone,
        }
    }

    #[test]
    fn private_audio_preserves_overlap_clamping_gaps_cutoff_and_pcm_on_publication() {
        let root = tempfile::tempdir().unwrap();
        let mut stage = AudioStage::create(root.path(), Uuid::new_v4()).unwrap();
        let folder = stage.storage.folder.clone();
        let origin = 2 * SAMPLE_NS;
        stage.mix(origin, &block(0, vec![0.5, 0.5, -0.25])).unwrap();
        stage
            .mix(origin, &block(BLOCK + 2, vec![0.9, -0.9, 0.1, 0.7]))
            .unwrap();
        stage.mix(origin, &block(2, vec![0.25; BLOCK + 1])).unwrap();
        stage.mix(origin, &block(BLOCK + 3, vec![-0.25])).unwrap();
        let wav = stage.close(0, Some((BLOCK + 3) as u64), 1., 1.).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(folder.metadata().unwrap().permissions().mode() & 0o077, 0);
            for entry in fs::read_dir(&folder).unwrap() {
                assert_eq!(
                    entry.unwrap().metadata().unwrap().permissions().mode() & 0o077,
                    0
                );
            }
        }
        let destination = root.path().join("recordings/meeting.wav");
        fs::create_dir(destination.parent().unwrap()).unwrap();
        assert!(!wav.path().starts_with(destination.parent().unwrap()));
        wav.publish(&destination).unwrap();
        wav.discard();
        drop(stage);
        drop(wav);
        assert!(!folder.exists());
        let mut reader = hound::WavReader::open(destination).unwrap();
        assert_eq!(reader.spec().sample_rate, 16_000);
        assert_eq!(reader.spec().channels, 1);
        assert_eq!(reader.spec().bits_per_sample, 16);
        let samples = reader
            .samples::<i16>()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        assert_eq!(samples[0], 0);
        assert!(samples[1..BLOCK].iter().all(|s| *s == 8191));
        assert_eq!(&samples[BLOCK..], &[32767, -32767, 3276]);
    }

    #[test]
    fn disk_errors_and_interruption_preserve_private_audio_but_discard_cleans_up() {
        let root = tempfile::tempdir().unwrap();
        for fault in ["interrupt", "write", "close", "publish", "discard"] {
            let mut stage = AudioStage::create(root.path(), Uuid::new_v4()).unwrap();
            let folder = stage.storage.folder.clone();
            let raw = folder.join("mixed.f32le");
            stage.mix(0, &block(1, vec![0.25])).unwrap();
            match fault {
                "write" => {
                    // Deterministic write failure without exhausting the host disk.
                    stage.mix = File::open(&raw).unwrap();
                    assert!(stage.mix(0, &block(2, vec![0.7])).is_err());
                }
                "close" => {
                    fs::write(folder.join("audio.wav"), b"existing").unwrap();
                    assert!(stage.close(0, None, 1., 1.).is_err());
                    assert_eq!(fs::read(folder.join("audio.wav")).unwrap(), b"existing");
                }
                "publish" => {
                    let wav = stage.close(0, None, 1., 1.).unwrap();
                    let destination = root.path().join("existing.wav");
                    fs::write(&destination, b"existing").unwrap();
                    assert!(wav.publish(&destination).is_err());
                    assert_eq!(fs::read(&destination).unwrap(), b"existing");
                    assert_eq!(hound::WavReader::open(wav.path()).unwrap().duration(), 2);
                }
                "discard" => stage.close(0, None, 1., 1.).unwrap().discard(),
                "interrupt" => {}
                _ => unreachable!(),
            }
            drop(stage);
            if fault == "discard" {
                assert!(!folder.exists());
            } else {
                assert_eq!(
                    fs::read(raw).unwrap(),
                    [0f32.to_le_bytes(), 0.25f32.to_le_bytes()].concat()
                );
            }
        }
    }

    #[test]
    fn ready_phrase_keeps_fifo_and_clock_bounds_until_the_backlog_drains() {
        let mut stage = AudioStage::temporary();
        let phrase = |index| FullSystemLiveChunk {
            source_samples: vec![block(index, vec![0.25; 480])],
        };
        let pop = |stage: &mut AudioStage| {
            stage.pop_ready(None).unwrap().unwrap().source_samples[0].capture_ns / SAMPLE_NS
        };

        stage.enqueue(phrase(10)).unwrap();
        assert_eq!(stage.microphone.file.metadata().unwrap().len(), 0);
        assert_eq!(stage.pending_start_ns(), Some(10 * SAMPLE_NS));
        stage.enqueue(phrase(5)).unwrap();
        assert_eq!(pop(&mut stage), 10);
        stage.enqueue(phrase(20)).unwrap();
        assert_eq!(stage.pending_start_ns(), Some(5 * SAMPLE_NS));
        assert_eq!(pop(&mut stage), 5);
        assert_eq!(pop(&mut stage), 20);
        assert_eq!(stage.pending_start_ns(), None);

        // A failed backlog write must leave the ready phrase intact.
        stage.microphone.file = File::open(stage.storage.folder.join("microphone.queue")).unwrap();
        stage.enqueue(phrase(30)).unwrap();
        assert!(stage.enqueue(phrase(25)).is_err());
        assert_eq!(stage.pending_start_ns(), Some(30 * SAMPLE_NS));
        assert_eq!(pop(&mut stage), 30);
        assert!(stage.pop_ready(None).unwrap().is_none());
    }

    #[test]
    fn stalled_speech_drains_independently_after_close_and_detects_short_reads() {
        let mut stage = AudioStage::temporary();
        for index in 0..3 {
            for source in [Source::Microphone, Source::SystemAudio] {
                let mut phrase = block(index * LIMIT, vec![index as f32 / 10.; LIMIT]);
                phrase.source = source;
                stage
                    .enqueue(FullSystemLiveChunk {
                        source_samples: vec![phrase],
                    })
                    .unwrap();
            }
        }
        let _wav = stage.close(0, None, 1., 1.).unwrap();
        stage.microphone.file.set_len(16).unwrap();
        let first = stage.pop_ready(Some(Source::Microphone)).unwrap().unwrap();
        assert_eq!(first.source_samples[0].capture_ns, 0);
        assert!(stage.pop_ready(Some(Source::Microphone)).is_err());
        for index in 0..3 {
            let chunk = stage.pop_ready(Some(Source::SystemAudio)).unwrap().unwrap();
            let phrase = &chunk.source_samples[0];
            assert_eq!(phrase.source, Source::SystemAudio);
            assert_eq!(phrase.capture_ns, (index * LIMIT) as u64 * SAMPLE_NS);
            assert_eq!(phrase.samples, vec![index as f32 / 10.; LIMIT]);
        }
        assert!(stage
            .pop_ready(Some(Source::SystemAudio))
            .unwrap()
            .is_none());
        assert_eq!(stage.system.file.metadata().unwrap().len(), 0);
    }
}
