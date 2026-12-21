//! A memory-bounded, disk-backed queue for live transcription audio.
//!
//! Speech recognition can be slower than real time on low-power notebooks.  A
//! normal unbounded channel retains every `Vec<f32>` in RAM in that situation.
//! This queue stages each VAD segment in a small per-session spool directory and
//! keeps only the segment currently being written/read in memory.

use crate::audio::recording_state::{AudioChunk, DeviceType};
use serde::Serialize;
use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::sync::Notify;

const QUEUE_MAGIC: &[u8; 4] = b"CSQ1";
const HEADER_BYTES: u64 = 4 + 4 + 8 + 8 + 1 + 8;
const MAX_SAMPLES_PER_CHUNK: usize = 16_000 * 120;
const CAPTURE_TIMELINE_END: &str = ".timeline-end";
static ACTIVE_SPOOLS: LazyLock<Mutex<HashSet<PathBuf>>> =
    LazyLock::new(|| Mutex::new(HashSet::new()));

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct TranscriptionMetricsSnapshot {
    pub chunks_in_queue: usize,
    pub is_processing: bool,
    pub last_activity_ms: u64,
    pub queued_audio_seconds: f64,
    pub processing_realtime_factor: Option<f64>,
    pub estimated_seconds_remaining: Option<f64>,
    pub spool_bytes: u64,
    pub total_chunks_queued: u64,
    pub total_chunks_completed: u64,
    pub failed_chunks: u64,
}

#[derive(Debug, Default)]
pub struct TranscriptionMetrics {
    pub(super) source_languages: Mutex<Option<super::source_language::SourceLanguages>>,
    queued_chunks: AtomicU64,
    completed_chunks: AtomicU64,
    failed_chunks: AtomicU64,
    queued_audio_ms: AtomicU64,
    processed_audio_ms: AtomicU64,
    processing_wall_ms: AtomicU64,
    spool_bytes: AtomicU64,
    worker_active: AtomicBool,
    processing: AtomicBool,
    last_activity_epoch_ms: AtomicU64,
}

impl TranscriptionMetrics {
    pub fn mark_failed(&self) {
        self.failed_chunks.fetch_add(1, Ordering::AcqRel);
        self.touch();
    }
    fn touch(&self) {
        self.last_activity_epoch_ms
            .store(unix_epoch_ms(), Ordering::Release);
    }

    fn enqueued(&self, audio_ms: u64, spool_bytes: u64) {
        self.queued_chunks.fetch_add(1, Ordering::AcqRel);
        self.queued_audio_ms.fetch_add(audio_ms, Ordering::AcqRel);
        self.spool_bytes.fetch_add(spool_bytes, Ordering::AcqRel);
        self.touch();
    }

    pub fn set_worker_active(&self, active: bool) {
        self.worker_active.store(active, Ordering::Release);
        if !active {
            self.processing.store(false, Ordering::Release);
        }
        self.touch();
    }

    pub fn mark_processing_started(&self) {
        self.processing.store(true, Ordering::Release);
        self.touch();
    }

    pub fn mark_processing_stopped(&self) {
        self.processing.store(false, Ordering::Release);
        self.touch();
    }

    pub fn mark_completed(&self, audio_ms: u64, spool_bytes: u64, wall_time: Duration) {
        self.completed_chunks.fetch_add(1, Ordering::AcqRel);
        atomic_saturating_sub(&self.queued_audio_ms, audio_ms);
        atomic_saturating_sub(&self.spool_bytes, spool_bytes);
        self.processed_audio_ms
            .fetch_add(audio_ms, Ordering::AcqRel);
        self.processing_wall_ms.fetch_add(
            u64::try_from(wall_time.as_millis()).unwrap_or(u64::MAX),
            Ordering::AcqRel,
        );
        self.processing.store(false, Ordering::Release);
        self.touch();
    }

    pub fn snapshot(&self) -> TranscriptionMetricsSnapshot {
        let queued = self.queued_chunks.load(Ordering::Acquire);
        let completed = self.completed_chunks.load(Ordering::Acquire);
        let queued_audio_ms = self.queued_audio_ms.load(Ordering::Acquire);
        let processed_audio_ms = self.processed_audio_ms.load(Ordering::Acquire);
        let processing_wall_ms = self.processing_wall_ms.load(Ordering::Acquire);
        let processing_realtime_factor =
            (processed_audio_ms > 0).then(|| processing_wall_ms as f64 / processed_audio_ms as f64);
        let estimated_seconds_remaining =
            processing_realtime_factor.map(|rtf| queued_audio_ms as f64 / 1000.0 * rtf);
        let last_activity_epoch_ms = self.last_activity_epoch_ms.load(Ordering::Acquire);

        TranscriptionMetricsSnapshot {
            chunks_in_queue: usize::try_from(queued.saturating_sub(completed))
                .unwrap_or(usize::MAX),
            is_processing: self.worker_active.load(Ordering::Acquire)
                && (self.processing.load(Ordering::Acquire) || queued > completed),
            last_activity_ms: unix_epoch_ms().saturating_sub(last_activity_epoch_ms),
            queued_audio_seconds: queued_audio_ms as f64 / 1000.0,
            processing_realtime_factor,
            estimated_seconds_remaining,
            spool_bytes: self.spool_bytes.load(Ordering::Acquire),
            total_chunks_queued: queued,
            total_chunks_completed: completed,
            failed_chunks: self.failed_chunks.load(Ordering::Acquire),
        }
    }
}

fn atomic_saturating_sub(value: &AtomicU64, amount: u64) {
    let _ = value.fetch_update(Ordering::AcqRel, Ordering::Acquire, |current| {
        Some(current.saturating_sub(amount))
    });
}

fn unix_epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .try_into()
        .unwrap_or(u64::MAX)
}

struct QueueShared {
    spool_dir: PathBuf,
    retain_files: bool,
    next_write: AtomicU64,
    closed: AtomicBool,
    notify: Notify,
    metrics: Arc<TranscriptionMetrics>,
}

impl Drop for QueueShared {
    fn drop(&mut self) {
        if self.retain_files {
            return; // Recording recovery data belongs to the meeting, not this task.
        }
        {
            let mut active = ACTIVE_SPOOLS.lock().unwrap_or_else(|e| e.into_inner());
            active.remove(&self.spool_dir);
        }
        let spool_dir = std::mem::take(&mut self.spool_dir);
        let remove = move || {
            if let Err(error) = fs::remove_dir_all(&spool_dir) {
                if error.kind() != io::ErrorKind::NotFound {
                    log::warn!("Failed to remove transcription spool");
                }
            }
        };
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            let _ = handle.spawn_blocking(remove);
        } else {
            remove();
        }
    }
}

pub struct TranscriptionQueueSender {
    shared: Arc<QueueShared>,
}

pub struct TranscriptionQueueReceiver {
    shared: Arc<QueueShared>,
    next_read: u64,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ChunkKind {
    Audio = 0,
    // Speech uses this flag for a clear source. Capture uses it to mark an ID
    // holding the exact starting sample. Older capture readers ignore this bit.
    Tagged = 0x80,
    PositionedCapturePreview = 0x40,
}

/// A bounded handoff keeps filesystem latency out of the capture/mixing task.
/// One worker owns the disk producer, preserving sequence order.
pub(crate) struct BufferedSpool {
    sender: Option<tokio::sync::mpsc::Sender<(AudioChunk, ChunkKind)>>,
    worker: Option<tokio::task::JoinHandle<()>>,
    metrics: Arc<TranscriptionMetrics>,
    state: Arc<crate::audio::recording_state::RecordingState>,
    capture: bool,
    warned: Arc<AtomicBool>,
    capture_end: Arc<AtomicU64>,
}

impl BufferedSpool {
    pub fn new(
        writer: TranscriptionQueueSender,
        state: Arc<crate::audio::recording_state::RecordingState>,
        capture: bool,
    ) -> Self {
        // Capture arrives in one-second batches (about 12 MiB for a minute).
        // Speech segments are capped by VAD; keep at most eight in RAM.
        let (sender, mut receiver) = tokio::sync::mpsc::channel(if capture { 60 } else { 8 });
        let metrics = writer.shared.metrics.clone();
        let warned = Arc::new(AtomicBool::new(false));
        let worker_state = state.clone();
        let worker_warned = warned.clone();
        let capture_end = Arc::new(AtomicU64::new(0));
        let worker_end = capture_end.clone();
        let worker = tokio::spawn(async move {
            while let Some((chunk, kind)) = receiver.recv().await {
                if writer.send_entry(chunk, kind).await.is_err() {
                    Self::report_loss(&worker_state, capture, &worker_warned);
                }
            }
            let end = worker_end.load(Ordering::Acquire);
            if end > 0 {
                let directory = writer.shared.spool_dir.clone();
                if !matches!(
                    tokio::task::spawn_blocking(move || publish_capture_timeline_end(
                        &directory, end
                    ))
                    .await,
                    Ok(Ok(()))
                ) {
                    writer.shared.metrics.mark_failed();
                    Self::report_loss(&worker_state, capture, &worker_warned);
                }
            }
        });
        Self {
            sender: Some(sender),
            worker: Some(worker),
            metrics,
            state,
            capture,
            warned,
            capture_end,
        }
    }

    fn report_loss(
        state: &crate::audio::recording_state::RecordingState,
        capture: bool,
        warned: &AtomicBool,
    ) {
        if capture {
            state.mark_capture_incomplete();
        }
        if !warned.swap(true, Ordering::AcqRel) {
            state.report_warning(if capture {
                "Some audio could not be saved. Recording continues and will be marked incomplete. Check available disk space; keep the recovery files."
            } else {
                "Live transcription could not keep up. Recording continues; use Retranscribe on the saved audio after stopping."
            });
        }
    }

    pub fn mark_failed(&self) {
        self.metrics.mark_failed();
    }

    #[cfg(test)]
    pub async fn send(&self, chunk: AudioChunk) -> io::Result<()> {
        self.send_with_source(chunk, false).await
    }

    pub(crate) async fn send_capture(&self, mut chunk: AudioChunk, start: u64) -> io::Result<()> {
        chunk.chunk_id = start;
        // Record the submitted end even when this chunk cannot enter the queue.
        self.capture_end
            .store(start + chunk.data.len() as u64, Ordering::Release);
        self.send_entry(chunk, ChunkKind::Tagged).await
    }

    pub(crate) async fn send_with_source(
        &self,
        chunk: AudioChunk,
        clear_source: bool,
    ) -> io::Result<()> {
        let kind = if clear_source {
            ChunkKind::Tagged
        } else {
            ChunkKind::Audio
        };
        self.send_entry(chunk, kind).await
    }

    async fn send_entry(&self, chunk: AudioChunk, kind: ChunkKind) -> io::Result<()> {
        if self
            .sender
            .as_ref()
            .is_some_and(|sender| sender.try_send((chunk, kind)).is_ok())
        {
            return Ok(());
        }
        self.mark_failed();
        Self::report_loss(&self.state, self.capture, &self.warned);
        Err(io::Error::other("Audio spool buffer unavailable"))
    }

    pub async fn finish(&mut self) {
        self.sender.take();
        if let Some(mut worker) = self.worker.take() {
            if !matches!(
                tokio::time::timeout(Duration::from_secs(30), &mut worker).await,
                Ok(Ok(()))
            ) {
                self.mark_failed();
                Self::report_loss(&self.state, self.capture, &self.warned);
                worker.abort();
            }
        }
    }
}

impl Drop for BufferedSpool {
    fn drop(&mut self) {
        if let Some(worker) = self.worker.take() {
            self.mark_failed();
            Self::report_loss(&self.state, self.capture, &self.warned);
            worker.abort();
        }
    }
}

#[derive(Debug)]
pub struct QueuedAudioChunk {
    pub chunk: AudioChunk,
    pub clear_source: bool,
    audio_ms: u64,
    spool_bytes: u64,
}

impl QueuedAudioChunk {
    pub fn audio_ms(&self) -> u64 {
        self.audio_ms
    }

    pub fn spool_bytes(&self) -> u64 {
        self.spool_bytes
    }
}

pub fn transcription_queue() -> io::Result<(
    TranscriptionQueueSender,
    TranscriptionQueueReceiver,
    Arc<TranscriptionMetrics>,
)> {
    transcription_queue_in(&transcription_spool_root())
}

pub(crate) fn transcription_spool_root() -> PathBuf {
    std::env::temp_dir()
        .join("clawscribe")
        .join("transcription-queue")
}

fn transcription_queue_in(
    spool_root: &Path,
) -> io::Result<(
    TranscriptionQueueSender,
    TranscriptionQueueReceiver,
    Arc<TranscriptionMetrics>,
)> {
    // Serialize directory creation/registration with startup cleanup.
    let mut active = ACTIVE_SPOOLS.lock().unwrap_or_else(|e| e.into_inner());
    let spool_dir = spool_root.join(uuid::Uuid::new_v4().to_string());
    fs::create_dir_all(&spool_dir)?;
    let queue = create_queue(spool_dir.clone(), false)?;
    active.insert(spool_dir);
    Ok(queue)
}

/// Called during setup, before the UI can start a recording.
pub fn cleanup_abandoned_transcription_spools() {
    cleanup_stale_spools(&transcription_spool_root());
}

/// Preserve mixed capture on disk until final audio has been durably saved.
pub fn recording_audio_queue(
    folder: &Path,
) -> io::Result<(
    TranscriptionQueueSender,
    TranscriptionQueueReceiver,
    Arc<TranscriptionMetrics>,
)> {
    let spool_dir = folder.join(".audio-spool");
    fs::create_dir(&spool_dir)?;
    create_queue(spool_dir, true)
}

fn create_queue(
    spool_dir: PathBuf,
    retain_files: bool,
) -> io::Result<(
    TranscriptionQueueSender,
    TranscriptionQueueReceiver,
    Arc<TranscriptionMetrics>,
)> {
    let metrics = Arc::new(TranscriptionMetrics::default());
    let shared = Arc::new(QueueShared {
        spool_dir,
        retain_files,
        next_write: AtomicU64::new(0),
        closed: AtomicBool::new(false),
        notify: Notify::new(),
        metrics: metrics.clone(),
    });

    Ok((
        TranscriptionQueueSender {
            shared: shared.clone(),
        },
        TranscriptionQueueReceiver {
            shared,
            next_read: 0,
        },
        metrics,
    ))
}

fn plain_directory(path: &Path) -> bool {
    let Ok(metadata) = fs::symlink_metadata(path) else {
        return false;
    };
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        // Also exclude junctions and other Windows reparse points.
        if metadata.file_attributes() & 0x400 != 0 {
            return false;
        }
    }
    metadata.is_dir() && !metadata.file_type().is_symlink()
}

fn cleanup_stale_spools(spool_root: &Path) {
    let active = ACTIVE_SPOOLS.lock().unwrap_or_else(|e| e.into_inner());
    if !plain_directory(spool_root) || !spool_root.parent().is_some_and(plain_directory) {
        return;
    }
    let Ok(entries) = fs::read_dir(spool_root) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if !uuid::Uuid::parse_str(name).is_ok_and(|id| id.to_string() == name) {
            continue;
        }
        let path = entry.path();
        if active.contains(&path) || !plain_directory(&path) {
            continue;
        }
        // remove_dir_all removes nested links themselves, never their targets.
        if fs::remove_dir_all(&path).is_err() {
            log::warn!("Failed to remove abandoned transcription spool");
        }
    }
}

impl TranscriptionQueueSender {
    pub async fn send(&self, chunk: AudioChunk) -> io::Result<()> {
        self.send_entry(chunk, ChunkKind::Audio).await
    }

    async fn send_entry(&self, chunk: AudioChunk, kind: ChunkKind) -> io::Result<()> {
        if self.shared.closed.load(Ordering::Acquire) {
            return Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "transcription queue is closed",
            ));
        }

        // There is intentionally one producer (the audio pipeline), so a file is
        // fully committed before `next_write` advances to the next sequence.
        let sequence = self.shared.next_write.load(Ordering::Acquire);
        let final_path = queue_path(&self.shared.spool_dir, sequence);
        let temp_path = final_path.with_extension("tmp");
        let audio_ms = chunk_audio_ms(&chunk);
        let spool_bytes = HEADER_BYTES.saturating_add(
            u64::try_from(chunk.data.len())
                .unwrap_or(u64::MAX)
                .saturating_mul(std::mem::size_of::<f32>() as u64),
        );

        let retain_files = self.shared.retain_files;
        let incomplete = retain_files.then(|| self.shared.spool_dir.join(".incomplete"));
        let written = tokio::task::spawn_blocking(move || {
            let result = write_chunk(&temp_path, &final_path, &chunk, kind, retain_files);
            if let (Err(_), Some(path)) = (&result, incomplete) {
                let _ = fs::write(path, b"capture incomplete");
            }
            result
        })
        .await
        .map_err(|error| io::Error::other(format!("queue writer task failed: {error}")))
        .and_then(|result| result);
        if let Err(error) = written {
            self.shared.metrics.mark_failed();
            return Err(error);
        }

        self.shared
            .next_write
            .store(sequence + 1, Ordering::Release);
        self.shared.metrics.enqueued(audio_ms, spool_bytes);
        self.shared.notify.notify_one();
        Ok(())
    }
}

impl Drop for TranscriptionQueueSender {
    fn drop(&mut self) {
        self.shared.closed.store(true, Ordering::Release);
        self.shared.notify.notify_waiters();
    }
}

impl TranscriptionQueueReceiver {
    pub fn metrics(&self) -> Arc<TranscriptionMetrics> {
        self.shared.metrics.clone()
    }

    pub async fn recv(&mut self) -> io::Result<Option<QueuedAudioChunk>> {
        loop {
            if self.next_read < self.shared.next_write.load(Ordering::Acquire) {
                return self.read_next().await.map(Some);
            }
            if self.shared.closed.load(Ordering::Acquire) {
                if self.next_read < self.shared.next_write.load(Ordering::Acquire) {
                    return self.read_next().await.map(Some);
                }
                return Ok(None);
            }

            // Pin and enable the waiter before re-checking `next_write` and
            // `closed` so a concurrent `notify_waiters()` from sender drop
            // cannot fire in between and lose the wakeup.
            {
                let shared = self.shared.clone();
                let notified = shared.notify.notified();
                tokio::pin!(notified);
                notified.as_mut().enable();
                if self.next_read < self.shared.next_write.load(Ordering::Acquire) {
                    continue;
                }
                if self.shared.closed.load(Ordering::Acquire) {
                    continue;
                }
                notified.await;
            }
        }
    }

    /// Not cancel-safe: the blocking task removes the spool file, so a caller
    /// that drops `recv()` mid-read must not call it again (the dispatcher
    /// stops after cancellation).
    async fn read_next(&mut self) -> io::Result<QueuedAudioChunk> {
        let path = queue_path(&self.shared.spool_dir, self.next_read);
        let retain_files = self.shared.retain_files;
        let (chunk, kind, spool_bytes) = tokio::task::spawn_blocking(move || {
            let spool_bytes = fs::metadata(&path)?.len();
            let (chunk, kind) = read_entry(&path)?;
            if !retain_files {
                fs::remove_file(&path)?;
            }
            Ok::<_, io::Error>((chunk, kind, spool_bytes))
        })
        .await
        .map_err(|error| io::Error::other(format!("queue reader task failed: {error}")))??;
        self.next_read += 1;
        let audio_ms = chunk_audio_ms(&chunk);
        Ok(QueuedAudioChunk {
            chunk,
            clear_source: !retain_files && kind == ChunkKind::Tagged,
            audio_ms,
            spool_bytes,
        })
    }
}

fn queue_path(spool_dir: &Path, sequence: u64) -> PathBuf {
    spool_dir.join(format!("{sequence:020}.chunk"))
}

fn chunk_audio_ms(chunk: &AudioChunk) -> u64 {
    if chunk.sample_rate == 0 {
        return 0;
    }
    ((chunk.data.len() as f64 / chunk.sample_rate as f64) * 1000.0)
        .round()
        .max(0.0) as u64
}

fn write_chunk(
    temp_path: &Path,
    final_path: &Path,
    chunk: &AudioChunk,
    kind: ChunkKind,
    durable: bool,
) -> io::Result<()> {
    let file = File::create(temp_path)?;
    let mut writer = BufWriter::new(file);
    writer.write_all(QUEUE_MAGIC)?;
    writer.write_all(&chunk.sample_rate.to_le_bytes())?;
    writer.write_all(&chunk.timestamp.to_le_bytes())?;
    writer.write_all(&chunk.chunk_id.to_le_bytes())?;
    // The low bit retains the historical channel encoding.
    let device = match chunk.device_type {
        DeviceType::Microphone => 0,
        DeviceType::System => 1,
    };
    writer.write_all(&[device | kind as u8])?;
    writer.write_all(
        &u64::try_from(chunk.data.len())
            .unwrap_or(u64::MAX)
            .to_le_bytes(),
    )?;
    writer.write_all(bytemuck::cast_slice(&chunk.data))?;
    writer.flush()?;
    // Live transcription chunks are deleted at the next start, so only a kept
    // recording has to survive a power loss.
    if durable {
        writer.get_ref().sync_data()?;
    }
    drop(writer);
    retry_publish(|| fs::rename(temp_path, final_path))?;
    Ok(())
}

fn retry_publish(mut publish: impl FnMut() -> io::Result<()>) -> io::Result<()> {
    for attempt in 0..5 {
        match publish() {
            Ok(()) => return Ok(()),
            Err(error) if attempt == 4 => return Err(error),
            Err(_) => std::thread::sleep(Duration::from_millis(50)),
        }
    }
    unreachable!()
}

pub(crate) fn read_chunk(path: &Path) -> io::Result<AudioChunk> {
    read_entry(path).map(|(chunk, _)| chunk)
}

pub(crate) fn read_capture_chunk(path: &Path) -> io::Result<(AudioChunk, Option<u64>)> {
    let (chunk, kind) = read_entry(path)?;
    let position = (kind != ChunkKind::Audio).then_some(chunk.chunk_id);
    Ok((chunk, position))
}

fn publish_capture_timeline_end(directory: &Path, end: u64) -> io::Result<()> {
    let temporary = directory.join(".timeline-end.pending");
    let mut file = File::create(&temporary)?;
    file.write_all(&end.to_le_bytes())?;
    file.sync_data()?;
    drop(file);
    retry_publish(|| fs::rename(&temporary, directory.join(CAPTURE_TIMELINE_END)))
}

pub(crate) fn capture_timeline_end(directory: &Path) -> Option<u64> {
    read_u64(&mut File::open(directory.join(CAPTURE_TIMELINE_END)).ok()?).ok()
}

fn read_entry(path: &Path) -> io::Result<(AudioChunk, ChunkKind)> {
    let file = File::open(path)?;
    let mut reader = BufReader::new(file);
    let mut magic = [0u8; 4];
    reader.read_exact(&mut magic)?;
    if &magic != QUEUE_MAGIC {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid transcription queue file",
        ));
    }

    let sample_rate = read_u32(&mut reader)?;
    let timestamp = read_f64(&mut reader)?;
    let chunk_id = read_u64(&mut reader)?;
    let mut device = [0u8; 1];
    reader.read_exact(&mut device)?;
    let kind = match device[0] & 0xc0 {
        0 => ChunkKind::Audio,
        0x80 => ChunkKind::Tagged,
        0x40 => ChunkKind::PositionedCapturePreview,
        _ => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid audio spool flags",
            ))
        }
    };
    let device_type = match device[0] & 0x3f {
        0 => DeviceType::Microphone,
        1 => DeviceType::System,
        _ => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid transcription queue device type",
            ))
        }
    };
    let sample_count = usize::try_from(read_u64(&mut reader)?)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "sample count overflow"))?;
    if sample_count > MAX_SAMPLES_PER_CHUNK {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "transcription queue chunk is too large",
        ));
    }
    let mut data = vec![0.0f32; sample_count];
    reader.read_exact(bytemuck::cast_slice_mut(&mut data))?;

    Ok((
        AudioChunk {
            data,
            sample_rate,
            timestamp,
            chunk_id,
            device_type,
        },
        kind,
    ))
}

fn read_u32(reader: &mut impl Read) -> io::Result<u32> {
    let mut bytes = [0u8; 4];
    reader.read_exact(&mut bytes)?;
    Ok(u32::from_le_bytes(bytes))
}

fn read_u64(reader: &mut impl Read) -> io::Result<u64> {
    let mut bytes = [0u8; 8];
    reader.read_exact(&mut bytes)?;
    Ok(u64::from_le_bytes(bytes))
}

fn read_f64(reader: &mut impl Read) -> io::Result<f64> {
    let mut bytes = [0u8; 8];
    reader.read_exact(&mut bytes)?;
    Ok(f64::from_le_bytes(bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn multiple_queued_segments_retain_their_own_source_certainty() {
        let root = tempfile::tempdir().unwrap();
        let (writer, mut reader, _) = transcription_queue_in(root.path()).unwrap();
        writer
            .send_entry(chunk(1), ChunkKind::Tagged)
            .await
            .unwrap();
        writer.send(chunk(2)).await.unwrap();
        assert!(reader.recv().await.unwrap().unwrap().clear_source);
        assert!(!reader.recv().await.unwrap().unwrap().clear_source);
    }

    #[test]
    fn startup_removes_only_abandoned_queue_directories() {
        let root = tempfile::tempdir().unwrap();
        let abandoned = root.path().join(uuid::Uuid::new_v4().to_string());
        fs::create_dir(&abandoned).unwrap();
        fs::write(abandoned.join("0.bin"), b"staged audio").unwrap();
        let unrelated = root.path().join("other-application");
        fs::create_dir(&unrelated).unwrap();
        let (sender, receiver, _) = transcription_queue_in(root.path()).unwrap();
        let active = sender.shared.spool_dir.clone();
        cleanup_stale_spools(root.path());
        assert!(!abandoned.exists(), "No age threshold after a crash");
        assert!(active.is_dir());
        assert!(unrelated.is_dir());
        drop(sender);
        assert!(active.is_dir(), "Receiver still owns the session");
        drop(receiver);
        assert!(!active.exists());
    }

    #[test]
    fn publishing_retries_transient_locks_and_bounds_permanent_failures() {
        let mut attempts = 0;
        retry_publish(|| {
            attempts += 1;
            if attempts < 3 {
                Err(io::ErrorKind::PermissionDenied.into())
            } else {
                Ok(())
            }
        })
        .unwrap();
        assert_eq!(attempts, 3);
        attempts = 0;
        assert!(retry_publish(|| {
            attempts += 1;
            Err(io::ErrorKind::PermissionDenied.into())
        })
        .is_err());
        assert_eq!(attempts, 5);
    }

    #[tokio::test]
    async fn buffered_spool_survives_pressure_and_resumes_after_disk_failure() {
        let folder = tempfile::tempdir().unwrap();
        let (writer, mut receiver, metrics) = recording_audio_queue(folder.path()).unwrap();
        let state = crate::audio::recording_state::RecordingState::new();
        state.start_recording().unwrap();
        let mut buffered = BufferedSpool::new(writer, state.clone(), true);
        // On the current-thread executor the worker cannot run until we yield.
        for id in 0..60 {
            buffered.send_capture(chunk(id), id * 3).await.unwrap();
        }
        assert!(buffered.send_capture(chunk(60), 180).await.is_err());
        assert!(state.is_recording() && state.capture_incomplete());
        for id in 0..60 {
            assert_eq!(
                receiver.recv().await.unwrap().unwrap().chunk.chunk_id,
                id * 3
            );
        }
        buffered.send_capture(chunk(61), 183).await.unwrap();
        assert_eq!(receiver.recv().await.unwrap().unwrap().chunk.chunk_id, 183);
        buffered.finish().await;
        assert!(receiver.recv().await.unwrap().is_none());
        assert_eq!(
            capture_timeline_end(&folder.path().join(".audio-spool")),
            Some(186)
        );
        assert_eq!(metrics.snapshot().failed_chunks, 1);
    }

    #[tokio::test]
    async fn disk_write_failure_does_not_stop_later_capture() {
        let folder = tempfile::tempdir().unwrap();
        let (writer, mut receiver, metrics) = recording_audio_queue(folder.path()).unwrap();
        let spool = folder.path().join(".audio-spool");
        std::fs::remove_dir(&spool).unwrap();
        let state = crate::audio::recording_state::RecordingState::new();
        state.start_recording().unwrap();
        let mut buffered = BufferedSpool::new(writer, state.clone(), true);
        buffered.send(chunk(0)).await.unwrap();
        tokio::time::timeout(Duration::from_secs(5), async {
            while metrics.snapshot().failed_chunks == 0 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        std::fs::create_dir(&spool).unwrap();
        buffered.send(chunk(1)).await.unwrap();
        assert_eq!(receiver.recv().await.unwrap().unwrap().chunk.chunk_id, 1);
        assert!(state.is_recording() && state.capture_incomplete());
        buffered.finish().await;
    }

    #[tokio::test]
    async fn positioned_capture_uses_a_header_older_capture_readers_can_decode() {
        let folder = tempfile::tempdir().unwrap();
        let (writer, mut reader, _) = recording_audio_queue(folder.path()).unwrap();
        let mut buffered = BufferedSpool::new(
            writer,
            crate::audio::recording_state::RecordingState::new(),
            true,
        );
        buffered.send_capture(chunk(0), 123).await.unwrap();
        buffered.finish().await;

        let path = queue_path(&folder.path().join(".audio-spool"), 0);
        let mut bytes = fs::read(&path).unwrap();
        assert_eq!(&bytes[..4], b"CSQ1");
        assert_eq!(bytes[24] & 0x7f, 1);
        assert!(!reader.recv().await.unwrap().unwrap().clear_source);
        assert_eq!(read_capture_chunk(&path).unwrap().1, Some(123));

        // Recovery also understands positioned chunks from the earlier PR.
        bytes[24] = 0x40 | 1;
        fs::write(&path, bytes).unwrap();
        assert_eq!(read_capture_chunk(&path).unwrap().1, Some(123));
    }

    fn chunk(id: u64) -> AudioChunk {
        AudioChunk {
            data: vec![0.25, -0.5, 0.75],
            sample_rate: 16_000,
            timestamp: 1.25,
            chunk_id: id,
            device_type: DeviceType::System,
        }
    }

    #[tokio::test]
    async fn queue_round_trips_audio_and_reports_real_status() {
        let (sender, mut receiver, metrics) = transcription_queue().unwrap();
        sender.send(chunk(7)).await.unwrap();

        let queued = metrics.snapshot();
        assert_eq!(queued.chunks_in_queue, 1);
        assert!(queued.spool_bytes > HEADER_BYTES);

        let item = receiver.recv().await.unwrap().unwrap();
        assert_eq!(item.chunk.chunk_id, 7);
        assert_eq!(item.chunk.device_type, DeviceType::System);
        assert_eq!(item.chunk.data, vec![0.25, -0.5, 0.75]);

        metrics.mark_processing_started();
        metrics.mark_completed(
            item.audio_ms(),
            item.spool_bytes(),
            Duration::from_millis(2),
        );
        let completed = metrics.snapshot();
        assert_eq!(completed.chunks_in_queue, 0);
        assert_eq!(completed.total_chunks_completed, 1);
        assert_eq!(completed.spool_bytes, 0);
    }

    #[tokio::test]
    async fn dropping_sender_closes_receiver_after_spooled_items() {
        let (sender, mut receiver, _) = transcription_queue().unwrap();
        sender.send(chunk(1)).await.unwrap();
        drop(sender);

        assert!(receiver.recv().await.unwrap().is_some());
        assert!(receiver.recv().await.unwrap().is_none());
    }

    #[tokio::test]
    async fn two_hour_live_segment_backlog_is_spooled_and_ordered() {
        // 1,200 six-second VAD segments represent two hours of continuous
        // speech. Tiny payloads keep the test fast; the queue's storage path is
        // identical for production-sized buffers.
        const SEGMENTS: u64 = 1_200;
        let (sender, mut receiver, metrics) = transcription_queue().unwrap();
        for id in 0..SEGMENTS {
            sender.send(chunk(id)).await.unwrap();
        }
        drop(sender);

        assert_eq!(metrics.snapshot().chunks_in_queue, SEGMENTS as usize);
        for expected_id in 0..SEGMENTS {
            let item = receiver.recv().await.unwrap().unwrap();
            assert_eq!(item.chunk.chunk_id, expected_id);
            metrics.mark_completed(
                item.audio_ms(),
                item.spool_bytes(),
                Duration::from_millis(1),
            );
        }
        assert!(receiver.recv().await.unwrap().is_none());
        assert_eq!(metrics.snapshot().chunks_in_queue, 0);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn dropping_sender_wakes_racing_receiver_without_hanging() {
        let root = tempfile::tempdir().unwrap();
        for iteration in 0..200 {
            let (sender, mut receiver, _) = transcription_queue_in(root.path()).unwrap();
            let recv_task = tokio::spawn(async move { receiver.recv().await });
            if iteration % 2 == 0 {
                tokio::task::yield_now().await;
            }
            drop(sender);
            let result = tokio::time::timeout(Duration::from_secs(2), recv_task)
                .await
                .expect("receiver hung waiting for sender drop wakeup")
                .expect("receiver task panicked")
                .expect("receiver returned I/O error");
            assert!(result.is_none());
        }
    }

    #[tokio::test]
    async fn spool_cleanup_removes_directory_on_drop_inside_tokio_runtime() {
        let root = tempfile::tempdir().unwrap();
        let (sender, mut receiver, _) = transcription_queue_in(root.path()).unwrap();
        let spool_dir = sender.shared.spool_dir.clone();
        assert!(spool_dir.is_dir());

        sender.send(chunk(42)).await.unwrap();
        let chunk_file = queue_path(&spool_dir, 0);
        assert!(chunk_file.is_file());
        let item = receiver.recv().await.unwrap().unwrap();
        assert_eq!(item.chunk.chunk_id, 42);
        assert!(!chunk_file.exists());

        drop(sender);
        assert!(spool_dir.is_dir(), "Receiver still owns the spool");
        drop(receiver);
        assert!(!ACTIVE_SPOOLS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains(&spool_dir));

        tokio::time::timeout(Duration::from_secs(2), async {
            while spool_dir.exists() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("spool directory was not removed after drop");
    }
}
