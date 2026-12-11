use rubato::{FftFixedIn, Resampler};
use std::time::Duration;

// Make this a constant you can tweak
const RESAMPLER_CHUNK_SIZE: usize = 512;

pub struct FrameResampler {
    resampler: Option<FftFixedIn<f32>>,
    input_hz: usize,
    output_hz: usize,
    isolated: Option<IsolatedRun>,
    chunk_in: usize,
    in_buf: Vec<f32>,
    frame_samples: usize,
    pending: Vec<f32>,
    failed: bool,
}

struct IsolatedRun {
    delay: usize,
    input: usize,
    output: usize,
}

impl FrameResampler {
    pub fn new(in_hz: usize, out_hz: usize, frame_dur: Duration) -> Self {
        let frame_samples = ((out_hz as f64 * frame_dur.as_secs_f64()).round()) as usize;
        assert!(frame_samples > 0, "frame duration too short");

        // Use fixed chunk size instead of GCD-based
        let chunk_in = RESAMPLER_CHUNK_SIZE;

        let resampler = (in_hz != out_hz).then(|| {
            FftFixedIn::<f32>::new(in_hz, out_hz, chunk_in, 1, 1)
                .expect("Failed to create resampler")
        });

        Self {
            resampler,
            input_hz: in_hz,
            output_hz: out_hz,
            isolated: None,
            chunk_in,
            in_buf: Vec::with_capacity(chunk_in),
            frame_samples,
            pending: Vec::with_capacity(frame_samples),
            failed: false,
        }
    }

    pub(crate) fn output_delay(&self) -> usize {
        self.resampler.as_ref().map_or(0, |r| r.output_delay())
    }

    pub(crate) fn reset(&mut self) {
        if let Some(resampler) = &mut self.resampler {
            resampler.reset();
        }
        self.in_buf.clear();
        self.pending.clear();
        self.failed = false;
        self.isolated = None;
    }

    /// A private dictation cannot rely on a future recording to flush its FFT tail.
    pub(crate) fn begin_isolated_run(&mut self) {
        self.reset();
        if self.resampler.is_some() {
            self.isolated = Some(IsolatedRun {
                delay: self.output_delay(),
                input: 0,
                output: 0,
            });
        }
    }

    pub fn push(&mut self, src: &[f32], mut emit: impl FnMut(&[f32])) {
        self.push_with_validity(src, |frame, _| emit(frame));
    }

    /// `Some(valid)` excludes only zeros appended to complete an output frame.
    /// All available resampler output is observed, including its filtered tail.
    /// An empty frame with `None` reports failure without adding audio. A failure
    /// leaves subsequent coverage unknown.
    pub fn push_with_validity(
        &mut self,
        mut src: &[f32],
        mut emit: impl FnMut(&[f32], Option<usize>),
    ) {
        if self.resampler.is_none() {
            self.emit_frames(src, &mut emit);
            return;
        }
        if let Some(run) = &mut self.isolated {
            run.input += src.len();
        }

        while !src.is_empty() {
            let space = self.chunk_in - self.in_buf.len();
            let take = space.min(src.len());
            self.in_buf.extend_from_slice(&src[..take]);
            src = &src[take..];

            if self.in_buf.len() == self.chunk_in {
                // let start = std::time::Instant::now();
                if let Ok(out) = self
                    .resampler
                    .as_mut()
                    .unwrap()
                    .process(&[&self.in_buf[..]], None)
                {
                    // let duration = start.elapsed();
                    // log::debug!("Resampler took: {:?}", duration);
                    self.emit_frames(&out[0], &mut emit);
                } else {
                    self.failed = true;
                    emit(&[], None);
                }
                self.in_buf.clear();
            }
        }
    }

    pub fn finish(&mut self, mut emit: impl FnMut(&[f32])) {
        self.finish_with_validity(|frame, _| emit(frame));
    }

    pub fn finish_with_validity(&mut self, mut emit: impl FnMut(&[f32], Option<usize>)) {
        // Only isolated runs flush delayed samples. Continuous streams keep
        // their FFT history and stop after submitting the final input chunk.
        while !self.in_buf.is_empty()
            || (!self.failed
                && self
                    .isolated
                    .as_ref()
                    .is_some_and(|run| run.output < run.input * self.output_hz / self.input_hz))
        {
            self.in_buf.resize(self.chunk_in, 0.0);
            let out = self
                .resampler
                .as_mut()
                .unwrap()
                .process(&[&self.in_buf[..]], None);
            self.in_buf.clear();
            if let Ok(out) = out {
                self.emit_frames(&out[0], &mut emit);
            } else {
                self.failed = true;
            }
        }

        if self.failed {
            emit(&[], None);
        }

        // Emit any remaining pending frame (padded with zeros)
        if !self.pending.is_empty() {
            let valid = (!self.failed).then_some(self.pending.len());
            self.pending.resize(self.frame_samples, 0.0);
            emit(&self.pending, valid);
            self.pending.clear();
        }
    }

    fn emit_frames(&mut self, mut data: &[f32], emit: &mut impl FnMut(&[f32], Option<usize>)) {
        if let Some(run) = &mut self.isolated {
            let skip = run.delay.min(data.len());
            run.delay -= skip;
            let remaining = run.input * self.output_hz / self.input_hz - run.output;
            data = &data[skip..][..remaining.min(data.len() - skip)];
            run.output += data.len();
        }
        while !data.is_empty() {
            let space = self.frame_samples - self.pending.len();
            let take = space.min(data.len());
            self.pending.extend_from_slice(&data[..take]);
            data = &data[take..];

            if self.pending.len() == self.frame_samples {
                emit(&self.pending, (!self.failed).then_some(self.pending.len()));
                self.pending.clear();
            }
        }
    }
}
