use anyhow::Result;
use cpal::traits::{DeviceTrait, StreamTrait};
use cpal::{Device, Stream, SupportedStreamConfig};
use log::{error, info, warn};
use ringbuf::{
    traits::{Consumer, Observer, Producer, Split},
    HeapCons, HeapProd, HeapRb,
};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;

use super::capture::{get_current_backend, AudioCaptureBackend};
use super::devices::{get_device_and_config, AudioDevice};
use super::outcome::CaptureLossPlace;
use super::pipeline::{AudioCapture, CAPTURE_SAMPLE_RATE};
use super::recording_state::{CaptureProgress, DeviceType, RecordingState, CAPTURE_HANDOFF_MS};

#[cfg(target_os = "macos")]
use super::capture::CoreAudioCapture;

/// Stream backend implementation
pub enum StreamBackend {
    /// CPAL-based stream (ScreenCaptureKit or default)
    Cpal(Stream),
    /// Core Audio direct implementation (macOS only)
    #[cfg(target_os = "macos")]
    CoreAudio {
        task: Option<tokio::task::JoinHandle<()>>,
    },
}

// SAFETY: While Stream doesn't implement Send, we ensure it's only accessed
// from the same thread context by using spawn_blocking for operations that cross thread boundaries
unsafe impl Send for StreamBackend {}

/// Simplified audio stream wrapper with multi-backend support
pub struct AudioStream {
    device: Arc<AudioDevice>,
    backend: StreamBackend,
}

// SAFETY: AudioStream contains StreamBackend which we've marked as Send
unsafe impl Send for AudioStream {}

struct CapturePacket {
    samples: usize,
    resume_revision: u64,
    timestamp: f64,
    missing_frames: usize,
}

/// A resampled source holds a partial input block between packets. Loopback
/// sends no packets while nothing plays, so the worker flushes that block
/// after this much idle time. It is longer than the 150 ms delivery gap that
/// already restarts the resampler and well inside the mixer's 400 ms grace.
const IDLE_RESAMPLER_FLUSH: Duration = Duration::from_millis(200);

/// Lost samples counted by the real-time callback and reported by the worker.
/// Only atomics: the callback never allocates or locks.
struct LossCounter {
    samples: AtomicUsize,
    // First lost position since the last report, in 48 kHz frames.
    first_at: AtomicU64,
}

impl Default for LossCounter {
    fn default() -> Self {
        Self {
            samples: AtomicUsize::new(0),
            first_at: AtomicU64::new(u64::MAX),
        }
    }
}

impl LossCounter {
    fn add(&self, samples: usize, seconds: f64) {
        if samples > 0 {
            let at = (seconds.max(0.0) * f64::from(CAPTURE_SAMPLE_RATE)).round() as u64;
            self.first_at.fetch_min(at, Ordering::Relaxed);
            self.samples.fetch_add(samples, Ordering::Relaxed);
        }
    }

    /// Device samples and the first position. A report that races a new
    /// loss can lose its position; the caller supplies a fallback.
    fn take(&self) -> Option<(usize, Option<u64>)> {
        let at = self.first_at.swap(u64::MAX, Ordering::Relaxed);
        let samples = self.samples.swap(0, Ordering::Relaxed);
        (samples > 0).then_some((samples, (at != u64::MAX).then_some(at)))
    }
}

#[derive(Default)]
struct CaptureHandoffStatus {
    copying: AtomicBool,
    // The handoff ring was full.
    dropped: LossCounter,
    // The microphone stopped delivering packets.
    gaps: LossCounter,
    progress: Arc<CaptureProgress>,
}

struct CaptureInput<T> {
    ready: HeapProd<CapturePacket>,
    samples: HeapProd<T>,
    status: Arc<CaptureHandoffStatus>,
    missing_frames: usize,
    last_capture_end: Option<(u64, f64)>,
    report_source_gaps: bool,
}

struct CaptureOutput<T> {
    ready: HeapCons<CapturePacket>,
    samples: HeapCons<T>,
    status: Arc<CaptureHandoffStatus>,
}

fn capture_handoff<T>(frames: usize, channels: usize) -> (CaptureInput<T>, CaptureOutput<T>) {
    // A callback may contain as little as one frame. Reserve enough packet
    // descriptors to use the entire sample ring at any callback size.
    let (ready_tx, ready_rx) = HeapRb::new(frames).split();
    let (sample_tx, sample_rx) = HeapRb::new(frames * channels).split();
    let status = Arc::new(CaptureHandoffStatus::default());
    (
        CaptureInput {
            ready: ready_tx,
            samples: sample_tx,
            status: status.clone(),
            missing_frames: 0,
            last_capture_end: None,
            report_source_gaps: false,
        },
        CaptureOutput {
            ready: ready_rx,
            samples: sample_rx,
            status,
        },
    )
}

fn handoff_frames(rate: u32) -> usize {
    (rate as usize * CAPTURE_HANDOFF_MS as usize).div_ceil(1_000)
}

fn packet_capture_age(reported: Option<Duration>, frames: usize, rate: u32) -> Duration {
    let duration = Duration::from_secs_f64(frames as f64 / f64::from(rate));
    // A bogus QPC timestamp can put a current packet before recording start.
    // Allow endpoint latency for short packets and a few periods for larger
    // ones. Use the packet duration when the reported age is implausible.
    let max_age = duration.saturating_mul(4).max(Duration::from_millis(100));
    reported
        .filter(|&age| age >= duration / 2 && age <= max_age)
        .unwrap_or(duration)
}

impl<T: Copy> CaptureInput<T> {
    fn copy_samples(
        &mut self,
        samples: &[T],
        resume_revision: u64,
        timestamp: f64,
        rate: u32,
        channels: usize,
    ) -> bool {
        let frames = samples.len() / channels;
        // A source can disappear between callbacks, including normal WASAPI
        // loopback silence. Only a substantial forward gap is a discontinuity.
        if let Some((revision, last_end)) = self.last_capture_end {
            let gap = timestamp - last_end;
            if revision == resume_revision && gap > 0.150 {
                let missing = (gap * f64::from(rate)).round() as usize;
                self.missing_frames += missing;
                // Loopback can legitimately stop delivering packets in
                // silence. An unexplained gap in mic delivery is sample loss.
                if self.report_source_gaps {
                    self.status.gaps.add(missing * channels, last_end);
                }
            }
        }
        let callback_end = timestamp + frames as f64 / f64::from(rate);
        self.last_capture_end = Some((resume_revision, callback_end));
        let available = if self.ready.is_full() {
            0
        } else {
            self.samples.vacant_len() / channels
        };
        let accepted = frames.min(available);
        if accepted > 0 {
            let end = timestamp + accepted as f64 / f64::from(rate);
            self.status
                .progress
                .pending_packets
                .fetch_add(1, Ordering::AcqRel);
            self.status.progress.admitted_end.fetch_max(
                (end * f64::from(CAPTURE_SAMPLE_RATE)).round() as u64,
                Ordering::Release,
            );
            let sample_count = accepted * channels;
            self.samples.push_slice(&samples[..sample_count]);
            // The descriptor makes the samples visible as one complete packet.
            let _ = self.ready.try_push(CapturePacket {
                samples: sample_count,
                resume_revision,
                timestamp,
                missing_frames: std::mem::take(&mut self.missing_frames),
            });
        }
        let dropped = frames - accepted;
        self.missing_frames += dropped;
        self.status.dropped.add(
            dropped * channels,
            timestamp + accepted as f64 / f64::from(rate),
        );
        dropped == 0
    }
}

#[cfg(windows)]
struct DspThreadPriority(Option<windows::Win32::Foundation::HANDLE>);

#[cfg(windows)]
impl DspThreadPriority {
    fn elevate() -> Self {
        use windows::Win32::System::Threading::{
            AvSetMmThreadCharacteristicsW, GetCurrentThread, SetThreadPriority,
            THREAD_PRIORITY_HIGHEST,
        };
        let mut task_index = 0;
        // These APIs affect only the current worker. The MMCSS handle is
        // released on this same thread when the worker exits.
        unsafe {
            if let Ok(handle) =
                AvSetMmThreadCharacteristicsW(windows::core::w!("Pro Audio"), &mut task_index)
            {
                Self(Some(handle))
            } else {
                let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);
                Self(None)
            }
        }
    }
}

#[cfg(windows)]
impl Drop for DspThreadPriority {
    fn drop(&mut self) {
        if let Some(handle) = self.0 {
            // The handle is owned by this worker's MMCSS registration.
            let _ = unsafe {
                windows::Win32::System::Threading::AvRevertMmThreadCharacteristics(handle)
            };
        }
    }
}

impl<T: cpal::SizedSample + Copy + Default + Send + 'static> CaptureOutput<T> {
    fn run(
        mut self,
        state: Arc<RecordingState>,
        capture: AudioCapture,
        sender: mpsc::Sender<super::recording_state::AudioChunk>,
        sample_rate: u32,
        channels: u16,
        to_f32: impl Fn(T) -> f32,
    ) {
        let mut raw = Vec::new();
        let mut converted = Vec::new();
        let source = capture.device_type();
        let progress = self.status.progress.clone();
        let mut last_packet = std::time::Instant::now();
        let mut last_position = 0;
        loop {
            let stopped = !state.is_recording() || !self.ready.write_is_held();
            // A Stop can race a callback already copying its final packet.
            let can_exit = stopped && !self.status.copying.load(Ordering::SeqCst);
            for (counter, place) in [
                (&self.status.dropped, CaptureLossPlace::CaptureBuffer),
                (&self.status.gaps, CaptureLossPlace::MicrophoneGap),
            ] {
                if let Some((dropped, at)) = counter.take() {
                    state.record_capture_loss(
                        place,
                        &source,
                        at.unwrap_or(last_position),
                        (dropped * 48_000).div_ceil(usize::from(channels) * sample_rate as usize)
                            as u64,
                    );
                }
            }
            if let Some(packet) = self.ready.try_pop() {
                last_position = (packet.timestamp * f64::from(CAPTURE_SAMPLE_RATE)).round() as u64;
                raw.resize(packet.samples, T::default());
                let count = self.samples.pop_slice(&mut raw);
                debug_assert_eq!(count, packet.samples);
                converted.clear();
                converted.extend(raw[..count].iter().copied().map(&to_f32));
                capture.process_captured_data(
                    &converted,
                    packet.resume_revision,
                    packet.timestamp,
                    packet.missing_frames,
                    |chunk| state.send_captured_chunk(&sender, chunk),
                );
                // Publish the held block before releasing the packet, so the
                // mixer never sees this source as idle while it holds audio.
                progress
                    .holding
                    .store(capture.holds_unflushed_audio(), Ordering::Release);
                progress.pending_packets.fetch_sub(1, Ordering::AcqRel);
                last_packet = std::time::Instant::now();
            } else if can_exit {
                capture.finish_capture(|chunk| state.send_captured_chunk(&sender, chunk));
                progress.holding.store(false, Ordering::Release);
                return;
            } else {
                if progress.holding.load(Ordering::Acquire)
                    && last_packet.elapsed() >= IDLE_RESAMPLER_FLUSH
                {
                    // Deliver the held block while the mixer still waits for
                    // it; the next packet starts a new resampler run.
                    capture.flush_idle(|chunk| state.send_captured_chunk(&sender, chunk));
                    progress.holding.store(false, Ordering::Release);
                }
                // The real-time thread only writes to the ring; it never wakes
                // the worker through a lock or performs an OS wait.
                std::thread::park_timeout(Duration::from_millis(2));
            }
        }
    }
}

impl AudioStream {
    /// Create a new audio stream for the given device
    pub async fn create(
        device: Arc<AudioDevice>,
        state: Arc<RecordingState>,
        device_type: DeviceType,
        recording_sender: Option<mpsc::UnboundedSender<super::recording_state::AudioChunk>>,
    ) -> Result<Self> {
        // Get current backend from global config
        let backend_type = get_current_backend();
        Self::create_with_backend(device, state, device_type, recording_sender, backend_type).await
    }

    /// Create a new audio stream with explicit backend selection
    pub async fn create_with_backend(
        device: Arc<AudioDevice>,
        state: Arc<RecordingState>,
        device_type: DeviceType,
        recording_sender: Option<mpsc::UnboundedSender<super::recording_state::AudioChunk>>,
        backend_type: AudioCaptureBackend,
    ) -> Result<Self> {
        info!(
            "🎵 Stream: Creating audio stream for device: {} with backend: {:?}, device_type: {:?}",
            crate::audio::device_log::label("audio", &device.name),
            backend_type,
            device_type
        );

        // For system audio devices, use the selected backend
        // For microphone devices, always use CPAL
        #[cfg(target_os = "macos")]
        let use_core_audio =
            device_type == DeviceType::System && backend_type == AudioCaptureBackend::CoreAudio;

        #[cfg(not(target_os = "macos"))]
        let use_core_audio = false;

        #[cfg(target_os = "macos")]
        info!(
            "🎵 Stream: use_core_audio = {}, device_type == System: {}, backend == CoreAudio: {}",
            use_core_audio,
            device_type == DeviceType::System,
            backend_type == AudioCaptureBackend::CoreAudio
        );

        #[cfg(not(target_os = "macos"))]
        info!(
            "🎵 Stream: use_core_audio = {}, device_type == System: {}",
            use_core_audio,
            device_type == DeviceType::System
        );

        #[cfg(target_os = "macos")]
        if use_core_audio {
            info!("🎵 Stream: Using Core Audio backend (cidre) for system audio");
            return Self::create_core_audio_stream(device, state, device_type, recording_sender)
                .await;
        }

        // Default path: use CPAL
        #[cfg(target_os = "macos")]
        let backend_name = if backend_type == AudioCaptureBackend::ScreenCaptureKit {
            "ScreenCaptureKit"
        } else {
            "CPAL (default)"
        };

        #[cfg(not(target_os = "macos"))]
        let backend_name = "CPAL";

        info!(
            "🎵 Stream: Using CPAL backend ({}) for device: {}",
            backend_name,
            crate::audio::device_log::label("audio", &device.name)
        );
        Self::create_cpal_stream(device, state, device_type, recording_sender).await
    }

    /// Create a CPAL-based stream (ScreenCaptureKit on macOS)
    async fn create_cpal_stream(
        device: Arc<AudioDevice>,
        state: Arc<RecordingState>,
        device_type: DeviceType,
        _recording_sender: Option<mpsc::UnboundedSender<super::recording_state::AudioChunk>>,
    ) -> Result<Self> {
        info!(
            "Creating CPAL stream for device: {}",
            crate::audio::device_log::label("audio", &device.name)
        );

        // Get the underlying cpal device and config
        let (cpal_device, config) = get_device_and_config(&device).await?;

        info!(
            "Audio config - Sample rate: {}, Channels: {}, Format: {:?}",
            config.sample_rate().0,
            config.channels(),
            config.sample_format()
        );

        // Create audio capture processor
        let capture = AudioCapture::new(
            device.clone(),
            state.clone(),
            config.sample_rate().0,
            config.channels(),
            device_type,
        );

        // Build the appropriate stream based on sample format
        state.check_startup()?;
        let stream = Self::build_stream(&cpal_device, &config, state.clone(), capture)?;

        // A Stop can also arrive while the driver is building the stream.
        state.check_startup()?;
        stream.play()?;
        info!(
            "CPAL stream started for device: {}",
            crate::audio::device_log::label("audio", &device.name)
        );

        Ok(Self {
            device,
            backend: StreamBackend::Cpal(stream),
        })
    }

    /// Create a Core Audio stream (macOS only)
    #[cfg(target_os = "macos")]
    async fn create_core_audio_stream(
        device: Arc<AudioDevice>,
        state: Arc<RecordingState>,
        device_type: DeviceType,
        _recording_sender: Option<mpsc::UnboundedSender<super::recording_state::AudioChunk>>,
    ) -> Result<Self> {
        info!(
            "🔊 Stream: Creating Core Audio stream for device: {}",
            crate::audio::device_log::label("audio", &device.name)
        );

        // Create Core Audio capture
        info!("🔊 Stream: Calling CoreAudioCapture::new()...");
        state.check_startup()?;
        let capture_impl = CoreAudioCapture::new().map_err(|e| {
            error!("❌ Stream: CoreAudioCapture::new() failed: {}", e);
            anyhow::anyhow!("Failed to create Core Audio capture: {}", e)
        })?;

        info!("✅ Stream: CoreAudioCapture created, calling stream()...");
        state.check_startup()?;
        let core_stream = capture_impl.stream().map_err(|e| {
            error!("❌ Stream: capture_impl.stream() failed: {}", e);
            anyhow::anyhow!("Failed to create Core Audio stream: {}", e)
        })?;

        let sample_rate = core_stream.sample_rate();
        info!(
            "✅ Stream: Core Audio stream created with sample rate: {} Hz",
            sample_rate
        );

        // Create audio capture processor for pipeline integration
        // CRITICAL: Core Audio tap is MONO (with_mono_global_tap_excluding_processes)
        let capture = AudioCapture::new(
            device.clone(),
            state.clone(),
            sample_rate,
            1, // Core Audio tap is MONO (not stereo!)
            device_type,
        );

        // Spawn task to process Core Audio stream samples
        // The stream needs to be polled continuously to produce samples
        let device_name = device.name.clone();
        info!("🔊 Stream: Spawning tokio task to poll Core Audio stream...");
        let task = tokio::spawn({
            let capture = capture.clone();
            let mut stream = core_stream;

            async move {
                use futures_util::StreamExt;

                let mut buffer = Vec::new();
                let mut frame_count = 0;
                let frames_per_chunk = 1024; // Process in chunks of 1024 samples

                info!(
                    "✅ Stream: Core Audio processing task started for {}",
                    crate::audio::device_log::label("audio", &device_name)
                );

                let mut _sample_count = 0u64;
                while let Some(sample) = stream.next().await {
                    _sample_count += 1;
                    // if _sample_count % 48000 == 0 {
                    //     info!("📊 Stream: Received {} samples from Core Audio stream", _sample_count);
                    // }

                    buffer.push(sample);
                    frame_count += 1;

                    // Process when we have enough samples
                    if frame_count >= frames_per_chunk {
                        capture.process_audio_data(&buffer);
                        buffer.clear();
                        frame_count = 0;
                    }
                }

                // Process any remaining samples
                if !buffer.is_empty() {
                    capture.process_audio_data(&buffer);
                }

                info!(
                    "⚠️ Stream: Core Audio processing task ended for {}",
                    crate::audio::device_log::label("audio", &device_name)
                );
            }
        });

        info!(
            "✅ Stream: Core Audio stream fully initialized for device: {}",
            crate::audio::device_log::label("audio", &device.name)
        );

        Ok(Self {
            device: device.clone(),
            backend: StreamBackend::CoreAudio { task: Some(task) },
        })
    }

    /// Build stream based on sample format
    fn build_stream(
        device: &Device,
        config: &SupportedStreamConfig,
        state: Arc<RecordingState>,
        capture: AudioCapture,
    ) -> Result<Stream> {
        match config.sample_format() {
            cpal::SampleFormat::F32 => {
                Self::build_typed_stream(device, config, state, capture, |sample: f32| sample)
            }
            cpal::SampleFormat::I16 => {
                Self::build_typed_stream(device, config, state, capture, |sample: i16| {
                    sample as f32 / i16::MAX as f32
                })
            }
            cpal::SampleFormat::I32 => {
                Self::build_typed_stream(device, config, state, capture, |sample: i32| {
                    sample as f32 / i32::MAX as f32
                })
            }
            cpal::SampleFormat::I8 => {
                Self::build_typed_stream(device, config, state, capture, |sample: i8| {
                    sample as f32 / i8::MAX as f32
                })
            }
            format => Err(anyhow::anyhow!("Unsupported sample format: {format:?}")),
        }
    }

    fn build_typed_stream<T: cpal::SizedSample + Copy + Default + Send + 'static>(
        device: &Device,
        config: &SupportedStreamConfig,
        state: Arc<RecordingState>,
        capture: AudioCapture,
        to_f32: impl Fn(T) -> f32 + Send + 'static,
    ) -> Result<Stream> {
        let sender = state
            .capture_sender()
            .ok_or_else(|| anyhow::anyhow!("Audio pipeline not ready"))?;
        let rate = config.sample_rate().0;
        let channels = config.channels();
        let (mut input, output) = capture_handoff(handoff_frames(rate), usize::from(channels));
        let source = capture.device_type();
        input.report_source_gaps = source == DeviceType::Microphone;
        state.register_capture_progress(source, &input.status.progress);
        let callback_state = state.clone();
        let error_handler = capture.clone();
        let stream = device.build_input_stream(
            &config.clone().into(),
            move |data: &[T], info: &cpal::InputCallbackInfo| {
                input.status.copying.store(true, Ordering::SeqCst);
                let callback = std::time::Instant::now();
                let channels = usize::from(channels);
                let frames = data.len() / channels;
                let time = info.timestamp();
                let age =
                    packet_capture_age(time.callback.duration_since(&time.capture), frames, rate);
                let captured_at = callback.checked_sub(age).unwrap_or(callback);
                if let Some(stamp) = callback_state.admit_capture(captured_at, frames, rate) {
                    if !input.copy_samples(
                        &data[stamp.skipped_frames * channels..frames * channels],
                        stamp.resume_revision,
                        stamp.seconds,
                        rate,
                        channels,
                    ) {
                        let kept = frames - stamp.skipped_frames;
                        let end = stamp.seconds + kept as f64 / f64::from(rate);
                        callback_state.record_capture_gap_end(
                            (end * f64::from(CAPTURE_SAMPLE_RATE)).round() as u64,
                        );
                    }
                }
                input.status.copying.store(false, Ordering::SeqCst);
            },
            move |err| error_handler.handle_stream_error(err),
            None,
        )?;
        std::thread::Builder::new()
            .name("audio-capture-dsp".into())
            .spawn(move || {
                #[cfg(windows)]
                let _priority = DspThreadPriority::elevate();
                output.run(state, capture, sender, rate, channels, to_f32);
            })?;
        Ok(stream)
    }

    /// Get device info
    pub fn device(&self) -> &AudioDevice {
        &self.device
    }

    /// Stop the stream
    pub fn stop(self) -> Result<()> {
        info!(
            "Stopping audio stream for device: {}",
            crate::audio::device_log::label("audio", &self.device.name)
        );

        match self.backend {
            StreamBackend::Cpal(stream) => {
                // CRITICAL: Pause the stream first to stop callbacks immediately
                // This ensures closures stop executing before we drop the stream,
                // allowing Arc references captured in callbacks to be released
                if let Err(e) = stream.pause() {
                    warn!("Failed to pause stream before drop: {}", e);
                }
                info!("Stream paused, now dropping to release callbacks");
                drop(stream);
            }
            #[cfg(target_os = "macos")]
            StreamBackend::CoreAudio { task } => {
                // Abort the processing task and wait briefly for cleanup
                if let Some(task_handle) = task {
                    info!("Aborting Core Audio task...");
                    task_handle.abort();
                    // Give the runtime a moment to clean up the aborted task
                    // This helps ensure Arc references in the closure are dropped
                    std::thread::sleep(std::time::Duration::from_millis(50));
                    info!("Core Audio task aborted");
                }
            }
        }

        // Explicitly drop self.device Arc reference
        drop(self.device);
        info!("Audio stream stopped and device reference dropped");
        Ok(())
    }
}

/// Audio stream manager for handling multiple streams
pub struct AudioStreamManager {
    microphone_stream: Option<AudioStream>,
    system_stream: Option<AudioStream>,
    state: Arc<RecordingState>,
}

// SAFETY: AudioStreamManager contains AudioStream which we've marked as Send
unsafe impl Send for AudioStreamManager {}

impl AudioStreamManager {
    pub fn new(state: Arc<RecordingState>) -> Self {
        Self {
            microphone_stream: None,
            system_stream: None,
            state,
        }
    }

    /// Start audio streams for the given devices
    pub async fn start_streams(
        &mut self,
        microphone_device: Option<Arc<AudioDevice>>,
        system_device: Option<Arc<AudioDevice>>,
        recording_sender: Option<mpsc::UnboundedSender<super::recording_state::AudioChunk>>,
        mut first_source_started: impl FnMut(),
    ) -> Result<()> {
        self.state.check_startup()?;
        let microphone_first = microphone_device.is_some();
        if let Some(device) = microphone_device {
            self.start_source(device, DeviceType::Microphone, recording_sender.clone())
                .await?;
            first_source_started();
        }

        if let Some(device) = system_device {
            if self.state.startup_stopped() && microphone_first {
                return Ok(()); // Drain the microphone prefix, don't open another source.
            }
            if self
                .start_source(device.clone(), DeviceType::System, recording_sender)
                .await
                .is_err()
            {
                if self.state.startup_stopped() && microphone_first {
                    return Ok(());
                }
                self.state.check_startup()?;
                self.state.mark_source_missing(device, DeviceType::System);
                self.state.report_warning(
                    "Could not capture system audio from the selected output. Retry the connection or choose a different output for your next recording.",
                );
            } else if !microphone_first {
                first_source_started();
            }
        }

        if !self.has_active_streams() {
            return Err(anyhow::anyhow!("No audio streams could be created"));
        }
        Ok(())
    }

    async fn start_source(
        &mut self,
        device: Arc<AudioDevice>,
        device_type: DeviceType,
        sender: Option<mpsc::UnboundedSender<super::recording_state::AudioChunk>>,
    ) -> Result<()> {
        let stream = AudioStream::create(
            device.clone(),
            self.state.clone(),
            device_type.clone(),
            sender,
        )
        .await?;
        match device_type {
            DeviceType::Microphone => {
                self.state.set_microphone_device(device);
                self.microphone_stream = Some(stream);
            }
            DeviceType::System => {
                self.state.set_system_device(device);
                self.system_stream = Some(stream);
            }
        }
        Ok(())
    }

    /// Replace only the requested source. A failed open leaves the other
    /// source's stream running and the requested source's slot empty.
    pub async fn reconnect_source(
        &mut self,
        device: Arc<AudioDevice>,
        device_type: DeviceType,
    ) -> Result<()> {
        self.state.clear_active_device(&device_type);
        if let Some(stream) = self.take_source(&device_type) {
            let _ = stream.stop();
        }
        // Closing the previous stream or opening its replacement can block in
        // the driver. Stop closes capture independently of both calls.
        if self.state.is_recording() {
            self.start_source(device, device_type.clone(), None).await?;
        }
        if !self.state.is_recording() {
            self.state.clear_active_device(&device_type);
            if let Some(stream) = self.take_source(&device_type) {
                let _ = stream.stop();
            }
        }
        Ok(())
    }

    fn take_source(&mut self, source: &DeviceType) -> Option<AudioStream> {
        self.source_slot(source).take()
    }

    pub(super) fn move_source_to(&mut self, source: &DeviceType, target: &mut Self) {
        *target.source_slot(source) = self.take_source(source);
    }

    fn source_slot(&mut self, source: &DeviceType) -> &mut Option<AudioStream> {
        match source {
            DeviceType::Microphone => &mut self.microphone_stream,
            DeviceType::System => &mut self.system_stream,
        }
    }

    pub fn source_active(&self, device_type: &DeviceType) -> bool {
        match device_type {
            DeviceType::Microphone => self.microphone_stream.is_some(),
            DeviceType::System => self.system_stream.is_some(),
        }
    }

    /// Stop all audio streams
    pub fn stop_streams(&mut self) -> Result<()> {
        info!("Stopping all audio streams");

        let mut errors = Vec::new();

        // Stop microphone stream
        if let Some(mic_stream) = self.microphone_stream.take() {
            if let Err(e) = mic_stream.stop() {
                error!("Failed to stop microphone stream: {}", e);
                errors.push(e);
            }
        }

        // Stop system stream
        if let Some(sys_stream) = self.system_stream.take() {
            if let Err(e) = sys_stream.stop() {
                error!("Failed to stop system stream: {}", e);
                errors.push(e);
            }
        }

        if !errors.is_empty() {
            Err(anyhow::anyhow!("Failed to stop some streams: {:?}", errors))
        } else {
            info!("All audio streams stopped successfully");
            Ok(())
        }
    }

    /// Get stream count
    pub fn active_stream_count(&self) -> usize {
        let mut count = 0;
        if self.microphone_stream.is_some() {
            count += 1;
        }
        if self.system_stream.is_some() {
            count += 1;
        }
        count
    }

    /// Check if any streams are active
    pub fn has_active_streams(&self) -> bool {
        self.microphone_stream.is_some() || self.system_stream.is_some()
    }
}

impl Drop for AudioStreamManager {
    fn drop(&mut self) {
        if let Err(e) = self.stop_streams() {
            error!("Error stopping streams during drop: {}", e);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capture_handoff_is_bounded_and_drains_accepted_packets_after_stop() {
        let state = RecordingState::new();
        state.start_recording().unwrap();
        let (sender, mut receiver) = mpsc::channel(2);
        state.set_audio_sender(sender.clone());
        let capture = AudioCapture::new(
            Arc::new(AudioDevice::new(
                "Fixture output".into(),
                super::super::devices::DeviceType::Output,
            )),
            state.clone(),
            48_000,
            1,
            DeviceType::System,
        );
        let (mut input, output) = capture_handoff(4, 1);
        assert!(input.copy_samples(&[1_i16, 2], 0, 0.0, 48_000, 1));
        assert!(!input.copy_samples(&[3, 4, 5, 6], 0, 2.0 / 48_000.0, 48_000, 1));

        // The driver can still own its callback when Stop freezes capture.
        state.stop_recording();
        output.run(state.clone(), capture, sender, 48_000, 1, f32::from);

        assert_eq!(receiver.try_recv().unwrap().data, [1.0, 2.0]);
        assert_eq!(receiver.try_recv().unwrap().data, [3.0, 4.0]);
        assert!(matches!(
            receiver.try_recv(),
            Err(mpsc::error::TryRecvError::Disconnected)
        ));
        assert!(state.capture_incomplete());
        assert_eq!(state.health.lock().unwrap().details.dropped_samples, 2);
    }

    #[test]
    fn short_callbacks_use_the_full_handoff_duration() {
        let rate = 48_000;
        let frames = handoff_frames(rate);
        let (mut input, _output) = capture_handoff(frames, 2);
        for frame in 0..frames {
            let start = frame as f64 / f64::from(rate);
            assert!(input.copy_samples(&[1_i16, 2], 0, start, rate, 2));
        }
        assert_eq!(
            input.status.progress.admitted_end.load(Ordering::Acquire),
            frames as u64
        );
        assert!(!input.copy_samples(&[3, 4], 0, 0.4, rate, 2));
    }

    #[test]
    fn implausible_driver_timestamps_use_the_packet_duration() {
        let expected = Duration::from_millis(10);
        for reported in [None, Some(Duration::ZERO), Some(Duration::from_secs(60))] {
            assert_eq!(packet_capture_age(reported, 480, 48_000), expected);
        }
        let bluetooth_latency = Duration::from_millis(70);
        assert_eq!(
            packet_capture_age(Some(bluetooth_latency), 480, 48_000),
            bluetooth_latency
        );
    }

    #[test]
    fn a_delivery_gap_counts_missing_microphone_frames_and_excludes_pause() {
        let (mut input, mut output) = capture_handoff(100, 1);
        input.report_source_gaps = true;
        assert!(input.copy_samples(&[0_i16; 10], 0, 0.0, 1_000, 1));
        assert!(input.copy_samples(&[0_i16; 10], 0, 0.2, 1_000, 1));
        assert!(input.copy_samples(&[0_i16; 10], 1, 0.5, 1_000, 1));
        assert_eq!(output.ready.try_pop().unwrap().missing_frames, 0);
        assert_eq!(output.ready.try_pop().unwrap().missing_frames, 190);
        assert_eq!(output.ready.try_pop().unwrap().missing_frames, 0);
        assert_eq!(output.status.gaps.take(), Some((190, Some(480))));
        assert_eq!(output.status.dropped.take(), None);
    }

    /// WASAPI loopback stops delivering packets while nothing plays. Drive a
    /// continuous microphone and a resampled 8-channel 44.1 kHz output through
    /// the real handoff, DSP worker, resampler and mixer: play, pause 1.2 s,
    /// play again. A normal pause must lose nothing.
    #[tokio::test(flavor = "multi_thread")]
    async fn loopback_pause_and_resume_loses_no_audio() {
        use super::super::device_detection::InputDeviceKind;
        use super::super::devices::DeviceType as CaptureDeviceType;
        use super::super::pipeline::AudioPipeline;
        use super::super::transcription::queue::transcription_queue;

        const MIC_RATE: u32 = 48_000;
        const SYSTEM_RATE: u32 = 44_100;
        const SYSTEM_CHANNELS: usize = 8;
        let state = RecordingState::new();
        let (sender, receiver) = mpsc::channel(128);
        let (speech_writer, _speech, _) = transcription_queue().unwrap();
        let pipeline = AudioPipeline::new(
            receiver,
            speech_writer,
            state.clone(),
            0,
            CAPTURE_SAMPLE_RATE,
            "Fixture mic".into(),
            InputDeviceKind::Unknown,
            "Fixture output".into(),
            InputDeviceKind::Unknown,
            Ok(None),
        )
        .unwrap();
        state.set_audio_sender(sender.clone());
        state.start_recording().unwrap();
        let pipeline_task = tokio::spawn(pipeline.run());

        let mut workers = Vec::new();
        let mut inputs = Vec::new();
        for (source, rate, channels) in [
            (DeviceType::Microphone, MIC_RATE, 1),
            (DeviceType::System, SYSTEM_RATE, SYSTEM_CHANNELS),
        ] {
            let kind = if source == DeviceType::Microphone {
                CaptureDeviceType::Input
            } else {
                CaptureDeviceType::Output
            };
            let capture = AudioCapture::new(
                Arc::new(AudioDevice::new("Fixture".into(), kind)),
                state.clone(),
                rate,
                channels as u16,
                source.clone(),
            );
            let (mut input, output) = capture_handoff::<f32>(handoff_frames(rate), channels);
            input.report_source_gaps = source == DeviceType::Microphone;
            state.register_capture_progress(source, &input.status.progress);
            let (state, sender) = (state.clone(), sender.clone());
            workers.push(std::thread::spawn(move || {
                output.run(state, capture, sender, rate, channels as u16, |sample| {
                    sample
                })
            }));
            inputs.push(input);
        }
        let [mic, system] = &mut inputs[..] else {
            unreachable!()
        };

        // 10 ms packets. Speech-like tone on the output, quiet room on the mic.
        let tone = |frame: usize, rate: u32| {
            0.2 * (std::f32::consts::TAU * 440.0 * frame as f32 / rate as f32).sin()
        };
        let mut mic_frame = 0usize;
        let mut system_frame = 0usize;
        let mic_packet = 480;
        let system_packet = 441;
        let mut feed = |until_s: f64, system_plays: bool| {
            let mic_until = (until_s * f64::from(MIC_RATE)) as usize;
            let system_until = (until_s * f64::from(SYSTEM_RATE)) as usize;
            while mic_frame < mic_until {
                let samples: Vec<f32> = (mic_frame..mic_frame + mic_packet)
                    .map(|frame| 0.001 * tone(frame, MIC_RATE))
                    .collect();
                assert!(mic.copy_samples(
                    &samples,
                    0,
                    mic_frame as f64 / f64::from(MIC_RATE),
                    MIC_RATE,
                    1
                ));
                mic_frame += mic_packet;
                // Keep up with real-time draining; a full queue is a different loss.
                while mic.status.progress.pending_packets.load(Ordering::Acquire) > 8
                    || system
                        .status
                        .progress
                        .pending_packets
                        .load(Ordering::Acquire)
                        > 8
                    || sender.capacity() < 32
                {
                    std::thread::sleep(Duration::from_millis(1));
                }
                if !system_plays {
                    system_frame =
                        (mic_frame as f64 * f64::from(SYSTEM_RATE) / f64::from(MIC_RATE)) as usize;
                    continue;
                }
                while system_frame < system_until
                    && system_frame as f64 / f64::from(SYSTEM_RATE)
                        <= mic_frame as f64 / f64::from(MIC_RATE)
                {
                    let samples: Vec<f32> = (system_frame..system_frame + system_packet)
                        .flat_map(|frame| [tone(frame, SYSTEM_RATE); SYSTEM_CHANNELS])
                        .collect();
                    assert!(system.copy_samples(
                        &samples,
                        0,
                        system_frame as f64 / f64::from(SYSTEM_RATE),
                        SYSTEM_RATE,
                        SYSTEM_CHANNELS
                    ));
                    system_frame += system_packet;
                }
            }
        };
        feed(0.5, true);
        feed(1.7, false);
        // Let the mixer move past the paused output, as it does in real time.
        tokio::time::sleep(Duration::from_millis(600)).await;
        feed(2.2, true);
        tokio::time::sleep(Duration::from_millis(600)).await;

        state.stop_recording();
        drop(inputs);
        for worker in workers {
            tokio::task::spawn_blocking(move || worker.join().unwrap())
                .await
                .unwrap();
        }
        drop(sender);
        pipeline_task.await.unwrap().unwrap();
        let details = state.health.lock().unwrap().details.clone();
        assert_eq!(
            details.dropped_samples, 0,
            "loss events: {:?}",
            details.loss_events
        );
        assert!(!state.capture_incomplete());
    }
}
