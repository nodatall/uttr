//! One local, ordered feed per meeting. Only the writer touches images or events.jsonl.
use crate::managers::full_system_audio::FullSystemTranscriptionSource;
use serde::Serialize;
use serde_json::{json, Value};
use specta::Type;
use std::collections::VecDeque;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::{
    atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    mpsc::{sync_channel, Receiver, SyncSender},
    Arc, Mutex,
};
use std::thread::{self, JoinHandle};
use uuid::Uuid;

const MAX_PENDING: usize = 32;
const FINAL_RESERVE: usize = 8;
const MAX_IMAGES: usize = 400;
const MAX_BYTES: usize = 96 * 1024 * 1024;

pub fn host_time_ns() -> u64 {
    #[cfg(target_os = "macos")]
    unsafe {
        extern "C" {
            fn clock_gettime_nsec_np(clock: libc::clockid_t) -> u64;
        }
        clock_gettime_nsec_np(libc::CLOCK_UPTIME_RAW)
    }
    #[cfg(not(target_os = "macos"))]
    {
        use std::time::Instant;
        static EPOCH: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
        EPOCH.get_or_init(Instant::now).elapsed().as_nanos() as u64
    }
}

#[derive(Debug, Clone, Copy, Serialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum ScreenStatus {
    Off,
    Starting,
    Recording,
    VideoFailed,
    Interrupted,
    Failed,
    Disconnected,
}

#[derive(Serialize, Type)]
pub struct MeetingFeedStatus {
    pub folder: Option<PathBuf>,
    pub screen: ScreenStatus,
}

#[derive(Debug, Default)]
struct QueueState {
    pending: AtomicUsize,
    dropped: AtomicUsize,
    failed: AtomicBool,
}

#[derive(Debug)]
enum Message {
    Event(Value),
    Image(u64, Vec<u8>),
}

#[derive(Debug)]
struct Publisher {
    origin_ns: u64,
    queue: Arc<QueueState>,
    sender: Mutex<Option<SyncSender<(usize, Message)>>>,
    screen: Mutex<ScreenStatus>,
    video_started: AtomicBool,
    video_failed: AtomicBool,
}

impl Publisher {
    fn publish(&self, message: Message) {
        let sender = self.sender.lock().unwrap();
        let Some(sender) = sender.as_ref() else {
            return;
        };
        // Keep room for final speech and the two coverage events when image
        // delivery falls behind. Closing the sender always signals the final flush.
        let limit = match &message {
            Message::Event(e) if e["type"] == "screen_start" || e["type"] == "screen_end" => {
                MAX_PENDING + 2
            }
            Message::Event(e) if e["final"] == true => MAX_PENDING,
            _ => MAX_PENDING - FINAL_RESERVE,
        };
        if self.queue.pending.load(Ordering::Relaxed) >= limit {
            self.queue.dropped.fetch_add(1, Ordering::Relaxed);
            return;
        }
        self.queue.pending.fetch_add(1, Ordering::Relaxed);
        let missed = self.queue.dropped.swap(0, Ordering::Relaxed);
        if sender.try_send((missed, message)).is_err() {
            self.queue.pending.fetch_sub(1, Ordering::Relaxed);
            self.queue.failed.store(true, Ordering::Relaxed);
        }
    }

    fn screen_event(&self, kind: i32, ns: u64, x: f64, y: f64, bytes: &[u8]) {
        let ms = ns.saturating_sub(self.origin_ns) / 1_000_000;
        let event = match kind {
            1 => {
                *self.screen.lock().unwrap() = ScreenStatus::Recording;
                json!({"type":"screen_start","capture_ms":ms})
            }
            2 if !bytes.is_empty() => {
                self.publish(Message::Image(ms, bytes.to_vec()));
                return;
            }
            2 | 10 => json!({"type":"gap","capture_ms":ms,"reason":"image"}),
            3 if x >= 0.0 && y >= 0.0 => json!({"type":"cursor","capture_ms":ms,"x":x,"y":y}),
            3 => json!({"type":"cursor","capture_ms":ms,"x":null,"y":null}),
            4 => {
                *self.screen.lock().unwrap() = ScreenStatus::Interrupted;
                json!({"type":"gap","capture_ms":ms,"reason":"screen"})
            }
            5..=7 => {
                let reason = match kind {
                    5 => "stopped",
                    6 => "failed",
                    _ => "disconnected",
                };
                *self.screen.lock().unwrap() = match kind {
                    5 => ScreenStatus::Off,
                    6 => ScreenStatus::Failed,
                    _ => ScreenStatus::Disconnected,
                };
                json!({"type":"screen_end","capture_ms":ms,"reason":reason})
            }
            8 => {
                self.video_started.store(true, Ordering::Relaxed);
                json!({"type":"video_start","capture_ms":ms})
            }
            9 => {
                self.video_failed.store(true, Ordering::Relaxed);
                json!({"type":"video_error","capture_ms":ms})
            }
            11 => {
                // The first complete screen sample resumes capture independently of JPEG delivery.
                let mut screen = self.screen.lock().unwrap();
                if matches!(*screen, ScreenStatus::Interrupted) {
                    *screen = ScreenStatus::Recording;
                }
                return;
            }
            _ => return,
        };
        self.publish(Message::Event(event));
    }
}

#[cfg(target_os = "macos")]
mod native {
    use super::Publisher;
    use std::ffi::{c_char, c_void, CString};
    use std::path::Path;

    extern "C" {
        fn uttr_meeting_screen_start(
            id: u32,
            folder: *const c_char,
            origin_ns: u64,
            callback: unsafe extern "C" fn(usize, i32, u64, f64, f64, *const u8, usize),
            context: usize,
        ) -> *mut c_void;
        fn uttr_meeting_screen_stop(handle: *mut c_void, ns: u64);
        fn uttr_meeting_screen_close(handle: *mut c_void);
        fn uttr_meeting_screen_mux(
            folder: *const c_char,
            audio: *const c_char,
            cancelled: unsafe extern "C" fn(usize) -> bool,
            context: usize,
        ) -> bool;
    }

    unsafe extern "C" fn receive(
        context: usize,
        kind: i32,
        ns: u64,
        x: f64,
        y: f64,
        bytes: *const u8,
        len: usize,
    ) {
        // Swift serializes callbacks and borrows the JPEG only until return.
        let bytes = if bytes.is_null() {
            &[]
        } else {
            std::slice::from_raw_parts(bytes, len)
        };
        (*(context as *const Publisher)).screen_event(kind, ns, x, y, bytes);
    }

    pub(super) fn start(id: u32, folder: &Path, publisher: &Publisher) -> Option<usize> {
        let folder = CString::new(folder.to_str()?).ok()?;
        let handle = unsafe {
            uttr_meeting_screen_start(
                id,
                folder.as_ptr(),
                publisher.origin_ns,
                receive,
                publisher as *const _ as usize,
            )
        };
        (!handle.is_null()).then_some(handle as usize)
    }

    pub(super) fn stop(handle: usize, ns: u64) {
        unsafe { uttr_meeting_screen_stop(handle as *mut _, ns) }
    }

    pub(super) fn close(handle: usize) {
        unsafe { uttr_meeting_screen_close(handle as *mut _) }
    }

    pub(crate) fn mux(
        folder: &Path,
        audio: &Path,
        cancel: &tokio::sync::watch::Receiver<bool>,
    ) -> bool {
        // Swift polls synchronously during this call and never stores context.
        unsafe extern "C" fn cancelled(context: usize) -> bool {
            let signal = unsafe { &*(context as *const tokio::sync::watch::Receiver<bool>) };
            *signal.borrow()
        }
        let path = |p: &Path| CString::new(p.to_str()?).ok();
        let (Some(folder), Some(audio)) = (path(folder), path(audio)) else {
            return false;
        };
        unsafe {
            uttr_meeting_screen_mux(
                folder.as_ptr(),
                audio.as_ptr(),
                cancelled,
                cancel as *const _ as usize,
            )
        }
    }
}

#[cfg(target_os = "macos")]
pub(crate) use native::mux;

#[derive(Debug, Clone, Copy)]
pub(crate) struct MeetingRecording {
    pub id: Uuid,
    pub has_video: bool,
    pub duration_ns: u64,
}

#[derive(Debug)]
pub struct MeetingFeed {
    pub folder: PathBuf,
    id: Uuid,
    stop_ns: AtomicU64,
    // Stable address until close_screen fences all native callbacks.
    publisher: Arc<Publisher>,
    #[cfg(target_os = "macos")]
    capture: Mutex<Option<usize>>,
    writer: Mutex<Option<JoinHandle<()>>>,
}

impl MeetingFeed {
    pub fn start(
        recordings_dir: &Path,
        origin_ns: u64,
        display_id: Option<u32>,
    ) -> io::Result<Self> {
        if !recordings_dir.symlink_metadata()?.is_dir() {
            return Err(io::Error::from(io::ErrorKind::InvalidInput));
        }
        let id = Uuid::new_v4();
        let folder = recordings_dir.join(format!("meeting-{id}"));
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        builder.mode(0o700);
        builder.create(&folder)?;
        let (sender, receiver) = sync_channel(MAX_PENDING + 2);
        let queue = Arc::new(QueueState::default());
        let worker_queue = Arc::clone(&queue);
        let writer = private_file(&folder.join("events.jsonl"))
            .and_then(|events| {
                let path = folder.clone();
                thread::Builder::new()
                    .name("meeting-feed".into())
                    .spawn(move || {
                        let mut writer = Writer::new(events, path, origin_ns);
                        if let Err(error) = writer.run(receiver, &worker_queue, display_id) {
                            worker_queue.failed.store(true, Ordering::Relaxed);
                            log::warn!("Meeting feed unavailable ({:?})", error.kind());
                        }
                    })
            })
            .inspect_err(|_| {
                let _ = fs::remove_dir_all(&folder);
            })?;
        let publisher = Arc::new(Publisher {
            origin_ns,
            queue,
            sender: Mutex::new(Some(sender)),
            video_started: AtomicBool::new(false),
            video_failed: AtomicBool::new(false),
            screen: Mutex::new(if display_id.is_some() {
                ScreenStatus::Starting
            } else {
                ScreenStatus::Off
            }),
        });
        #[cfg(target_os = "macos")]
        let capture = display_id.and_then(|id| native::start(id, &folder, &publisher));
        #[cfg(target_os = "macos")]
        if display_id.is_some() && capture.is_none() {
            publisher.screen_event(6, host_time_ns(), 0., 0., &[]);
        }
        Ok(Self {
            folder,
            id,
            stop_ns: AtomicU64::new(0),
            publisher,
            #[cfg(target_os = "macos")]
            capture: Mutex::new(capture),
            writer: Mutex::new(Some(writer)),
        })
    }

    pub fn origin_ns(&self) -> u64 {
        self.publisher.origin_ns
    }

    pub fn status(&self) -> MeetingFeedStatus {
        // Movie finalization can fail even after screen capture has ended.
        let screen = match *self.publisher.screen.lock().unwrap() {
            ScreenStatus::Recording if self.publisher.video_failed.load(Ordering::Relaxed) => {
                ScreenStatus::VideoFailed
            }
            status => status,
        };
        MeetingFeedStatus {
            folder: (!self.publisher.queue.failed.load(Ordering::Relaxed))
                .then(|| self.folder.clone()),
            screen,
        }
    }

    pub fn transcript(
        &self,
        segment_id: &str,
        source: FullSystemTranscriptionSource,
        start_ms: u64,
        end_ms: u64,
        approximate: bool,
        is_final: bool,
        text: &str,
    ) {
        let source = match source {
            FullSystemTranscriptionSource::Microphone => "microphone",
            FullSystemTranscriptionSource::SystemAudio => "system_audio",
        };
        self.publisher.publish(Message::Event(json!({
            "type":"transcript", "segment_id":segment_id, "source":source,
            "start_ms":start_ms,"end_ms":end_ms,"approximate":approximate,
            "final":is_final,"text":text
        })));
    }

    pub fn stop_screen(&self) {
        self.stop_screen_at(host_time_ns());
    }

    pub(crate) fn stop_screen_at(&self, ns: u64) {
        if self
            .stop_ns
            .compare_exchange(0, ns, Ordering::Relaxed, Ordering::Relaxed)
            .is_err()
        {
            return;
        }
        #[cfg(target_os = "macos")]
        if let Some(handle) = *self.capture.lock().unwrap() {
            native::stop(handle, ns);
        }
    }

    pub(crate) fn close_screen(&self) {
        self.stop_screen();
        #[cfg(target_os = "macos")]
        if let Some(handle) = self.capture.lock().unwrap().take() {
            native::close(handle);
        }
    }

    pub(crate) fn recording(&self) -> MeetingRecording {
        MeetingRecording {
            id: self.id,
            has_video: self.publisher.video_started.load(Ordering::Relaxed),
            duration_ns: self
                .stop_ns
                .load(Ordering::Relaxed)
                .saturating_sub(self.origin_ns()),
        }
    }

    #[cfg(test)]
    pub(crate) fn simulate_video_stop(&self, duration_ns: u64) {
        self.publisher
            .screen_event(8, self.origin_ns(), 0., 0., &[]);
        self.stop_ns
            .store(self.origin_ns() + duration_ns, Ordering::Relaxed);
    }

    pub fn finish(&self, discard: bool) {
        self.close_screen();
        let mut writer = self.writer.lock().unwrap();
        if let Some(worker) = writer.take() {
            self.publisher.sender.lock().unwrap().take();
            if worker.join().is_err() {
                log::warn!("Meeting feed writer stopped unexpectedly");
            }
            if discard && fs::remove_dir_all(&self.folder).is_err() {
                log::warn!("Could not remove discarded meeting feed");
            }
        }
    }
}

impl Drop for MeetingFeed {
    fn drop(&mut self) {
        self.finish(false);
    }
}

fn private_file(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    #[cfg(unix)]
    options.mode(0o600);
    options.write(true).create_new(true).open(path)
}

struct Writer {
    events: File,
    folder: PathBuf,
    origin_ns: u64,
    id: u64,
    images: VecDeque<(String, usize)>,
    bytes: usize,
}

impl Writer {
    fn new(events: File, folder: PathBuf, origin_ns: u64) -> Self {
        Self {
            events,
            folder,
            origin_ns,
            id: 0,
            images: VecDeque::new(),
            bytes: 0,
        }
    }

    fn append(&mut self, mut event: Value) -> io::Result<()> {
        self.id += 1;
        event["id"] = self.id.into();
        event["published_ms"] = (host_time_ns().saturating_sub(self.origin_ns) / 1_000_000).into();
        let mut line = serde_json::to_vec(&event)?;
        line.push(b'\n');
        self.events.write_all(&line)
    }

    fn image(&mut self, ms: u64, bytes: &[u8]) -> io::Result<()> {
        let path = format!("frame-{}.jpg", self.id + 1);
        let temporary = self.folder.join(format!(".{path}.tmp"));
        let result = private_file(&temporary)
            .and_then(|mut f| f.write_all(bytes))
            .and_then(|()| fs::rename(&temporary, self.folder.join(&path)));
        if result.is_err() {
            let _ = fs::remove_file(temporary);
            return self.append(json!({"type":"gap","reason":"image","capture_ms":ms}));
        }
        self.append(json!({"type":"frame","capture_ms":ms,"path":path}))?;
        self.images.push_back((path, bytes.len()));
        self.bytes += bytes.len();
        while self.images.len() > MAX_IMAGES || self.bytes > MAX_BYTES {
            let (expired, len) = self.images.pop_front().unwrap();
            self.bytes -= len;
            if let Err(error) = fs::remove_file(self.folder.join(&expired)) {
                if error.kind() != io::ErrorKind::NotFound {
                    return Err(error);
                }
            }
            self.append(json!({"type":"expired","path":expired}))?;
        }
        Ok(())
    }

    fn report_drops(&mut self, dropped: usize) -> io::Result<()> {
        if dropped != 0 {
            self.append(json!({"type":"gap","reason":"backpressure","dropped":dropped}))?;
        }
        Ok(())
    }

    fn run(
        &mut self,
        receiver: Receiver<(usize, Message)>,
        queue: &QueueState,
        display_id: Option<u32>,
    ) -> io::Result<()> {
        self.append(json!({"type":"session_start","version":1,"display_id":display_id}))?;
        for (missed, message) in receiver {
            queue.pending.fetch_sub(1, Ordering::Relaxed);
            self.report_drops(missed)?;
            match message {
                Message::Event(event) => self.append(event)?,
                Message::Image(ms, bytes) => self.image(ms, &bytes)?,
            }
        }
        self.report_drops(queue.dropped.load(Ordering::Relaxed))?;
        self.append(json!({"type":"session_end"}))?;
        self.events.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn events(folder: &Path) -> Vec<Value> {
        let lines = fs::read_to_string(folder.join("events.jsonl")).unwrap();
        lines
            .split_inclusive('\n')
            .filter(|line| line.ends_with('\n'))
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    #[test]
    fn readers_see_atomic_images_and_ordered_transcript_revisions_until_close() {
        let temp = tempfile::tempdir().unwrap();
        let feed = MeetingFeed::start(temp.path(), host_time_ns(), None).unwrap();
        let ns = feed.origin_ns() + 12_000_000;
        let jpeg = vec![42; 64 * 1024];
        feed.publisher.screen_event(1, ns, 0., 0., &[]);
        feed.publisher.screen_event(2, ns, 0., 0., &jpeg);
        feed.publisher.screen_event(3, ns, 0.25, 0.5, &[]);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        let first = loop {
            let lines = events(&feed.folder);
            if lines.len() >= 4 {
                break lines;
            }
            assert!(std::time::Instant::now() < deadline);
            thread::sleep(std::time::Duration::from_millis(5));
        };
        assert_eq!(first[2]["path"], "frame-3.jpg");
        assert_eq!(first[2]["capture_ms"], 12);
        assert_eq!(fs::read(feed.folder.join("frame-3.jpg")).unwrap(), jpeg);
        assert_eq!(first[3]["x"], 0.25);
        feed.publisher.screen_event(7, ns, 0., 0., &[]);
        let source = FullSystemTranscriptionSource::Microphone;
        feed.transcript("m1", source, 20, 100, true, false, "remove");
        feed.transcript("m1", source, 20, 200, false, true, "remove\nthis");
        feed.finish(false);
        feed.transcript("late", source, 200, 300, false, true, "ignored");
        let lines = events(&feed.folder);
        assert_eq!(&lines[..4], &first);
        assert_eq!(lines[4]["reason"], "disconnected");
        assert_eq!(lines[5]["segment_id"], lines[6]["segment_id"]);
        assert_eq!(lines[6]["final"], true);
        assert_eq!(lines[6]["text"], "remove\nthis");
        assert_eq!(lines[7]["type"], "session_end");
        assert_eq!(lines.len(), 8);
        for (i, event) in lines.iter().enumerate() {
            assert_eq!(event["id"], i + 1);
            assert!(event["published_ms"].is_u64());
        }
        let other = MeetingFeed::start(temp.path(), host_time_ns(), None).unwrap();
        other.finish(true);
        other.publisher.screen_event(2, ns, 0., 0., &jpeg);
        assert!(!other.folder.exists());
        assert!(feed.folder.exists());
    }

    #[test]
    fn image_failure_does_not_interrupt_capture_or_prevent_recovery() {
        let temp = tempfile::tempdir().unwrap();
        let feed = MeetingFeed::start(temp.path(), host_time_ns(), None).unwrap();
        for (kind, status) in [
            (1, "recording"),
            (8, "recording"),
            (10, "recording"),
            (4, "interrupted"),
            (10, "interrupted"),
            (11, "recording"),
            (10, "recording"),
        ] {
            feed.publisher
                .screen_event(kind, host_time_ns(), 0., 0., &[]);
            assert_eq!(json!(feed.status().screen), status, "event {kind}");
        }
        feed.finish(false);
        let lines = events(&feed.folder);
        let gaps: Vec<_> = lines
            .iter()
            .filter(|line| line["type"] == "gap")
            .map(|line| line["reason"].as_str().unwrap())
            .collect();
        assert_eq!(gaps, ["image", "screen", "image", "image"]);
    }

    #[test]
    fn video_failure_only_warns_about_screenshots_while_capture_is_active() {
        let temp = tempfile::tempdir().unwrap();
        for (end, status) in [(5, "off"), (6, "failed"), (7, "disconnected")] {
            let feed = MeetingFeed::start(temp.path(), host_time_ns(), None).unwrap();
            let send = |kind, bytes: &[u8]| {
                feed.publisher
                    .screen_event(kind, host_time_ns(), 0., 0., bytes);
            };
            let screen = || json!(feed.status().screen);
            send(1, &[]);
            send(9, &[]);
            assert_eq!(screen(), "video_failed");
            send(2, &[42]);
            assert_eq!(screen(), "video_failed");
            send(4, &[]);
            assert_eq!(screen(), "interrupted");
            send(2, &[42]);
            assert_eq!(screen(), "interrupted");
            send(11, &[]);
            send(10, &[]);
            assert_eq!(screen(), "video_failed");
            send(end, &[]);
            assert_eq!(screen(), status);
            send(9, &[]);
            send(11, &[]);
            assert_eq!(screen(), status);
        }
    }

    #[test]
    fn backpressure_reserves_final_speech_and_reports_missing_images() {
        let temp = tempfile::tempdir().unwrap();
        let (sender, receiver) = sync_channel(MAX_PENDING + 2);
        let queue = Arc::new(QueueState::default());
        let publisher = Publisher {
            origin_ns: host_time_ns(),
            queue: queue.clone(),
            sender: Mutex::new(Some(sender)),
            video_started: AtomicBool::new(false),
            video_failed: AtomicBool::new(false),
            screen: Mutex::new(ScreenStatus::Off),
        };
        for _ in 0..MAX_PENDING {
            publisher.screen_event(3, 0, 0.1, 0.1, &[]);
        }
        publisher.publish(Message::Event(json!({"type":"transcript","final":true})));
        publisher.screen_event(5, 0, 0., 0., &[]);
        drop(publisher);
        let file = private_file(&temp.path().join("events.jsonl")).unwrap();
        let mut writer = Writer::new(file, temp.path().to_owned(), host_time_ns());
        writer.run(receiver, &queue, None).unwrap();
        let lines = events(temp.path());
        let tail = &lines[lines.len() - 4..];
        assert_eq!(tail[0]["dropped"], FINAL_RESERVE);
        assert_eq!(tail[1]["type"], "transcript");
        assert_eq!(tail[2]["type"], "screen_end");
        assert_eq!(tail[3]["type"], "session_end");
    }

    #[test]
    fn expired_frame_names_are_never_reused() {
        let temp = tempfile::tempdir().unwrap();
        let file = private_file(&temp.path().join("events.jsonl")).unwrap();
        let mut writer = Writer::new(file, temp.path().to_owned(), host_time_ns());
        for i in 0..=MAX_IMAGES {
            writer.image(i as u64, &[1]).unwrap();
        }
        assert!(!temp.path().join("frame-1.jpg").exists());
        assert_eq!(writer.images.len(), MAX_IMAGES);
        let lines = events(temp.path());
        assert_eq!(lines.last().unwrap()["type"], "expired");
        assert_eq!(lines.last().unwrap()["path"], "frame-1.jpg");
    }
}
