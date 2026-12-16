use anyhow::{anyhow, Result};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{Sample, SampleFormat, Stream, SupportedStreamConfig};
use log::{error, info, warn};
use serde::Serialize;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tauri::{AppHandle, Emitter, Runtime};

use super::audio_processing::audio_to_mono;

#[cfg(windows)]
const SIGNAL_CHECK_DURATION: Duration = Duration::from_secs(5);
#[cfg(windows)]
const SIGNAL_CHECK_GRACE: Duration = Duration::from_secs(1);

#[cfg(windows)]
fn begin_signal_check(
    check: &Mutex<std::sync::Weak<Instant>>,
    now: Instant,
) -> Result<Arc<Instant>, &'static str> {
    let mut active = check.lock().unwrap_or_else(|error| error.into_inner());
    if let Some(deadline) = active.upgrade() {
        return Err(if now >= *deadline + SIGNAL_CHECK_GRACE {
            "The audio device is not responding. Try again later."
        } else {
            "A signal check is already running."
        });
    }
    let deadline = Arc::new(now + SIGNAL_CHECK_DURATION);
    *active = Arc::downgrade(&deadline);
    Ok(deadline)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum SignalResult {
    Detected,
    NoSignal,
    Unavailable,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SignalUpdate {
    source: &'static str,
    rms: f32,
    peak: f32,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SignalCheckResult {
    microphone: SignalResult,
    system_audio: SignalResult,
}

#[cfg(windows)]
struct SignalObservation {
    source: &'static str,
    level: Option<SignalUpdate>,
    detected: bool,
}

#[cfg(windows)]
impl SignalObservation {
    fn observe(&mut self, level: &LevelSnapshot) {
        self.detected |= level.is_active;
        self.level = Some(SignalUpdate {
            source: self.source,
            rms: level.rms_level,
            peak: level.peak_level,
        });
    }

    fn result(&self) -> SignalResult {
        if self.detected {
            SignalResult::Detected
        } else {
            SignalResult::NoSignal
        }
    }
}

#[tauri::command]
pub async fn check_audio_signal(
    microphone: Option<String>,
    system_audio: Option<String>,
    updates: tauri::ipc::Channel<SignalUpdate>,
) -> Result<SignalCheckResult, String> {
    #[cfg(not(windows))]
    {
        let _ = (microphone, system_audio, updates);
        Err("The dual-source signal check is available on Windows.".into())
    }
    #[cfg(windows)]
    {
        use super::devices::{default_input_device, default_output_device, DeviceType};
        static CHECK: Mutex<std::sync::Weak<Instant>> = Mutex::new(std::sync::Weak::new());
        let permit = begin_signal_check(&CHECK, Instant::now())?;
        if super::recording_commands::audio_signal_check_blocked() {
            return Err("The signal check is unavailable while recording or saving.".into());
        }
        let deadline = *permit;
        let epoch = super::recording_commands::recording_epoch();
        let start = |name, kind, default, source, updates| {
            let permit = permit.clone();
            let runtime = tokio::runtime::Handle::current();
            tokio::task::spawn_blocking(move || {
                let _permit = permit;
                measure_signal_source(
                    runtime, name, kind, default, source, updates, deadline, epoch,
                )
            })
        };
        let microphone = start(
            microphone,
            DeviceType::Input,
            default_input_device as fn() -> _,
            "microphone",
            updates.clone(),
        );
        let system_audio = start(
            system_audio,
            DeviceType::Output,
            default_output_device,
            "systemAudio",
            updates,
        );
        let finish = |task| async move {
            // A stalled driver must not strand the UI or admit more check workers.
            match tokio::time::timeout_at((deadline + SIGNAL_CHECK_GRACE).into(), task).await {
                Ok(Ok(result)) => result,
                _ => SignalResult::Unavailable,
            }
        };
        let (microphone, system_audio) = tokio::join!(finish(microphone), finish(system_audio));
        if super::recording_commands::audio_signal_check_blocked()
            || super::recording_commands::recording_epoch() != epoch
        {
            return Err("The signal check ended because recording or saving started.".into());
        }
        Ok(SignalCheckResult {
            microphone,
            system_audio,
        })
    }
}

#[cfg(windows)]
fn measure_signal_source(
    runtime: tokio::runtime::Handle,
    name: Option<String>,
    kind: super::devices::DeviceType,
    default: fn() -> Result<super::devices::AudioDevice>,
    source: &'static str,
    updates: tauri::ipc::Channel<SignalUpdate>,
    deadline: Instant,
    epoch: u64,
) -> SignalResult {
    use super::devices::{get_device_and_config, parse_audio_device};
    let recording_interrupted = || {
        super::recording_commands::audio_signal_check_blocked()
            || super::recording_commands::recording_epoch() != epoch
    };
    let can_measure = || Instant::now() < deadline && !recording_interrupted();
    let run = || -> Result<SignalResult> {
        if !can_measure() {
            return Ok(SignalResult::Unavailable);
        }
        super::com_anchor::ensure_device_enumerator();
        let endpoint = match name {
            Some(name) => parse_audio_device(&name)?,
            None => default()?,
        };
        if endpoint.device_type != kind {
            return Ok(SignalResult::Unavailable);
        }
        let (device, config) = runtime.block_on(get_device_and_config(&endpoint))?;
        if !can_measure() {
            return Ok(SignalResult::Unavailable);
        }
        let observation = Arc::new(Mutex::new(SignalObservation {
            source,
            level: None,
            detected: false,
        }));
        let callback_state = observation.clone();
        let failed = Arc::new(AtomicBool::new(false));
        let callback_failed = failed.clone();
        // WASAPI input streams on render endpoints are loopback streams, the
        // same device and format path used by recording. Only levels leave here.
        let _stream = create_level_stream(
            &device,
            config,
            move |samples, channels| {
                if let Some(level) = calculate_levels(samples, channels) {
                    if let Ok(mut state) = callback_state.try_lock() {
                        state.observe(&level);
                    }
                }
            },
            move |_| callback_failed.store(true, Ordering::Release),
        )?;
        while can_measure() && !failed.load(Ordering::Acquire) {
            let level = observation
                .lock()
                .map_err(|_| anyhow!("Signal check state unavailable"))?
                .level
                .take();
            if updates
                .send(level.unwrap_or(SignalUpdate {
                    source,
                    rms: 0.0,
                    peak: 0.0,
                }))
                .is_err()
            {
                break;
            }
            std::thread::sleep(
                Duration::from_millis(100).min(deadline.saturating_duration_since(Instant::now())),
            );
        }
        if failed.load(Ordering::Acquire) || recording_interrupted() {
            return Ok(SignalResult::Unavailable);
        }
        let result = observation
            .lock()
            .map_err(|_| anyhow!("Signal check state unavailable"))?
            .result();
        Ok(result)
    };
    run().unwrap_or(SignalResult::Unavailable)
}

#[derive(Debug, Serialize, Clone)]
pub struct AudioLevelData {
    pub device_name: String,
    pub device_type: String, // "input" or "output"
    pub rms_level: f32,      // RMS level (0.0 to 1.0)
    pub peak_level: f32,     // Peak level (0.0 to 1.0)
    pub is_active: bool,     // Whether audio is being detected
}

#[derive(Debug, Serialize, Clone)]
pub struct AudioLevelUpdate {
    pub timestamp: u64,
    pub levels: Vec<AudioLevelData>,
}

#[derive(Debug, Serialize, Clone)]
pub struct MonitoredMicrophone {
    pub requested_name: String,
    pub device_name: String,
    pub used_default: bool,
}

#[derive(Clone)]
struct LevelSnapshot {
    rms_level: f32,
    peak_level: f32,
    is_active: bool,
    updated_at: Instant,
}

struct MonitorState {
    keep_running: Arc<AtomicBool>,
    worker: std::thread::JoinHandle<()>,
}

static IS_MONITORING: AtomicBool = AtomicBool::new(false);
static MONITOR_STATE: LazyLock<Mutex<Option<MonitorState>>> = LazyLock::new(|| Mutex::new(None));

/// Start real microphone level monitoring for the specified input devices.
pub async fn start_monitoring<R: Runtime>(
    app_handle: AppHandle<R>,
    device_names: Vec<String>,
) -> Result<Vec<MonitoredMicrophone>> {
    info!(
        "Starting audio level monitoring for devices: {:?}",
        crate::audio::device_log::labels("audio", &device_names)
    );

    stop_monitoring().await?;

    let normalized_device_names = normalize_device_names(device_names);
    if normalized_device_names.is_empty() {
        return Err(anyhow!("No microphone devices were provided to monitor"));
    }

    let levels = Arc::new(Mutex::new(HashMap::<String, LevelSnapshot>::new()));
    let keep_running = Arc::new(AtomicBool::new(true));
    let (setup_tx, setup_rx) = mpsc::channel::<Result<Vec<MonitoredMicrophone>, String>>();
    let worker_keep_running = keep_running.clone();
    let worker_levels = levels.clone();
    let worker_device_names = normalized_device_names.clone();
    let worker_app_handle = app_handle.clone();

    super::com_anchor::ensure_device_enumerator();
    let worker = std::thread::Builder::new()
        .name("clawscribe-mic-level-monitor".to_string())
        .spawn(move || {
            run_monitor_thread(
                worker_app_handle,
                worker_device_names,
                worker_levels,
                worker_keep_running,
                setup_tx,
            );
        })
        .map_err(|err| anyhow!("Failed to start microphone level monitor thread: {}", err))?;

    let setup_result =
        tokio::task::spawn_blocking(move || setup_rx.recv_timeout(Duration::from_secs(10)))
            .await
            .map_err(|err| anyhow!("Microphone level monitor setup task failed: {}", err))?
            .map_err(|err| anyhow!("Microphone level monitor setup timed out: {}", err))?;

    let monitored_devices = match setup_result {
        Ok(devices) => devices,
        Err(err) => {
            keep_running.store(false, Ordering::SeqCst);
            if let Err(join_err) = worker.join() {
                warn!(
                    "Microphone level monitor thread failed after setup error: {:?}",
                    join_err
                );
            }
            return Err(anyhow!(err));
        }
    };

    let mut state = MONITOR_STATE
        .lock()
        .map_err(|_| anyhow!("Audio level monitor state lock is poisoned"))?;

    IS_MONITORING.store(true, Ordering::SeqCst);
    *state = Some(MonitorState {
        keep_running,
        worker,
    });

    Ok(monitored_devices)
}

/// Stop audio level monitoring and release microphone streams.
pub async fn stop_monitoring() -> Result<()> {
    info!("Stopping audio level monitoring");
    IS_MONITORING.store(false, Ordering::SeqCst);

    let mut state = MONITOR_STATE
        .lock()
        .map_err(|_| anyhow!("Audio level monitor state lock is poisoned"))?;

    if let Some(state) = state.take() {
        state.keep_running.store(false, Ordering::SeqCst);
        if let Err(err) = state.worker.join() {
            warn!("Microphone level monitor thread failed to stop: {:?}", err);
        }
    }

    Ok(())
}

/// Check if currently monitoring.
pub fn is_monitoring() -> bool {
    IS_MONITORING.load(Ordering::SeqCst)
}

fn normalize_device_names(device_names: Vec<String>) -> Vec<String> {
    device_names
        .into_iter()
        .map(|name| strip_device_type_suffix(&name).to_string())
        .filter(|name| !name.trim().is_empty())
        .fold(Vec::new(), |mut unique, name| {
            if !unique.iter().any(|existing| existing == &name) {
                unique.push(name);
            }
            unique
        })
}

fn strip_device_type_suffix(device_name: &str) -> &str {
    let trimmed = device_name.trim();
    trimmed
        .strip_suffix("(input)")
        .or_else(|| trimmed.strip_suffix("(Input)"))
        .or_else(|| trimmed.strip_suffix("(INPUT)"))
        .unwrap_or(trimmed)
        .trim()
}

fn find_input_device(host: &cpal::Host, device_name: &str) -> Result<(String, cpal::Device)> {
    let devices = host
        .input_devices()?
        .filter_map(|device| device.name().ok().map(|name| (name, device)));
    #[cfg(target_os = "windows")]
    let default_device = host
        .default_input_device()
        .and_then(|device| device.name().ok().map(|name| (name, device)));
    #[cfg(not(target_os = "windows"))]
    let default_device = None;
    select_input_device(devices, device_name, default_device)
}

fn select_input_device<T>(
    devices: impl IntoIterator<Item = (String, T)>,
    device_name: &str,
    default_device: Option<(String, T)>,
) -> Result<(String, T)> {
    for (name, device) in devices {
        if name == device_name {
            return Ok((name, device));
        }
    }

    default_device.ok_or_else(|| anyhow!("Input device '{}' was not found", device_name))
}

fn run_monitor_thread<R: Runtime>(
    app_handle: AppHandle<R>,
    monitored_names: Vec<String>,
    levels: Arc<Mutex<HashMap<String, LevelSnapshot>>>,
    keep_running: Arc<AtomicBool>,
    setup_tx: mpsc::Sender<Result<Vec<MonitoredMicrophone>, String>>,
) {
    let host = cpal::default_host();
    let mut streams = Vec::new();
    let mut monitored_devices = Vec::<MonitoredMicrophone>::new();
    let mut failures = Vec::new();

    for device_name in &monitored_names {
        match find_input_device(&host, device_name) {
            Ok((actual_name, device)) => {
                if monitored_devices
                    .iter()
                    .any(|monitored| monitored.device_name == actual_name)
                {
                    continue;
                }
                match create_input_level_stream(&device, &actual_name, levels.clone()) {
                    Ok(stream) => {
                        streams.push(stream);
                        monitored_devices.push(MonitoredMicrophone {
                            requested_name: device_name.clone(),
                            used_default: actual_name != *device_name,
                            device_name: actual_name,
                        });
                    }
                    Err(err) => {
                        warn!(
                            "Failed to create microphone level stream for {}: {}",
                            crate::audio::device_log::label("microphone", &device_name),
                            err
                        );
                        failures.push(format!("{}: {}", device_name, err));
                    }
                }
            }
            Err(err) => {
                warn!(
                    "Microphone device not found for level test: {}",
                    crate::audio::device_log::label("microphone", &device_name)
                );
                failures.push(format!("{}: {}", device_name, err));
            }
        }
    }

    if streams.is_empty() {
        let _ = setup_tx.send(Err(format!(
            "No microphone level streams could be started{}",
            format_failure_suffix(&failures)
        )));
        return;
    }

    if !failures.is_empty() {
        warn!(
            "Audio level monitoring started; {} device(s) failed",
            failures.len()
        );
    }

    let actual_names: Vec<String> = monitored_devices
        .iter()
        .map(|device| device.device_name.clone())
        .collect();
    let _ = setup_tx.send(Ok(monitored_devices));

    while keep_running.load(Ordering::SeqCst) {
        std::thread::sleep(Duration::from_millis(100));
        let level_update = build_level_update(&actual_names, &levels);

        if let Err(err) = app_handle.emit("audio-levels", &level_update) {
            error!("Failed to emit microphone audio levels: {}", err);
            break;
        }
    }

    drop(streams);
    info!("Audio level monitoring thread ended");
}

fn create_input_level_stream(
    device: &cpal::Device,
    device_name: &str,
    levels: Arc<Mutex<HashMap<String, LevelSnapshot>>>,
) -> Result<Stream> {
    let config = device
        .default_input_config()
        .map_err(|err| anyhow!("Failed to get default input config: {}", err))?;
    let device_name = device_name.to_string();
    create_level_stream(
        device,
        config,
        move |samples, channels| {
            if let Some(level) = calculate_levels(samples, channels) {
                if let Ok(mut levels) = levels.try_lock() {
                    levels.insert(device_name.clone(), level);
                }
            }
        },
        |err| error!("Microphone level stream error: {}", err),
    )
}

fn create_level_stream(
    device: &cpal::Device,
    config: SupportedStreamConfig,
    mut on_samples: impl FnMut(&[f32], u16) + Send + 'static,
    on_error: impl FnMut(cpal::StreamError) + Send + 'static,
) -> Result<Stream> {
    let channels = config.channels();
    let stream_config = config.config();
    macro_rules! converted_stream {
        ($sample:ty) => {
            device.build_input_stream(
                &stream_config,
                move |samples: &[$sample], _| {
                    let samples: Vec<f32> =
                        samples.iter().map(|&sample| sample.to_sample()).collect();
                    on_samples(&samples, channels);
                },
                on_error,
                None,
            )?
        };
    }
    let stream = match config.sample_format() {
        SampleFormat::F32 => device.build_input_stream(
            &stream_config,
            move |samples: &[f32], _| on_samples(samples, channels),
            on_error,
            None,
        )?,
        SampleFormat::I16 => converted_stream!(i16),
        SampleFormat::U16 => converted_stream!(u16),
        SampleFormat::I32 => converted_stream!(i32),
        other => {
            return Err(anyhow!(
                "Unsupported level stream sample format: {:?}",
                other
            ))
        }
    };

    stream.play()?;
    Ok(stream)
}

fn calculate_levels(data: &[f32], channels: u16) -> Option<LevelSnapshot> {
    let mono;
    let mono_data = if channels > 1 {
        mono = audio_to_mono(data, channels);
        mono.as_slice()
    } else {
        data
    };
    if mono_data.is_empty() {
        return None;
    }

    let rms = (mono_data.iter().map(|sample| sample * sample).sum::<f32>()
        / mono_data.len() as f32)
        .sqrt();
    if !rms.is_finite() {
        return None;
    }
    let rms = rms.min(1.0);
    let peak = mono_data
        .iter()
        .map(|sample| sample.abs())
        .fold(0.0, f32::max)
        .min(1.0);

    Some(LevelSnapshot {
        rms_level: rms,
        peak_level: peak,
        is_active: rms > 0.001,
        updated_at: Instant::now(),
    })
}

fn build_level_update(
    monitored_names: &[String],
    levels: &Arc<Mutex<HashMap<String, LevelSnapshot>>>,
) -> AudioLevelUpdate {
    let now = Instant::now();
    let snapshots = levels
        .lock()
        .map(|levels| levels.clone())
        .unwrap_or_default();
    let emitted_levels = monitored_names
        .iter()
        .map(|device_name| {
            let snapshot = snapshots.get(device_name);
            let is_fresh = snapshot
                .map(|snapshot| {
                    now.duration_since(snapshot.updated_at) < Duration::from_millis(500)
                })
                .unwrap_or(false);

            AudioLevelData {
                device_name: device_name.clone(),
                device_type: "input".to_string(),
                rms_level: snapshot
                    .filter(|_| is_fresh)
                    .map(|snapshot| snapshot.rms_level)
                    .unwrap_or(0.0),
                peak_level: snapshot
                    .filter(|_| is_fresh)
                    .map(|snapshot| snapshot.peak_level)
                    .unwrap_or(0.0),
                is_active: snapshot
                    .filter(|_| is_fresh)
                    .map(|snapshot| snapshot.is_active)
                    .unwrap_or(false),
            }
        })
        .collect();

    AudioLevelUpdate {
        timestamp: SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64,
        levels: emitted_levels,
    }
}

fn format_failure_suffix(failures: &[String]) -> String {
    if failures.is_empty() {
        String::new()
    } else {
        format!(": {}", failures.join("; "))
    }
}

#[cfg(test)]
mod tests {
    use super::{normalize_device_names, select_input_device};

    #[test]
    fn selected_microphone_takes_precedence_over_the_default() {
        let selected = select_input_device(
            vec![("USB Microphone".to_string(), 1)],
            "USB Microphone",
            Some(("Built-in Microphone".to_string(), 2)),
        )
        .unwrap();
        assert_eq!(selected, ("USB Microphone".to_string(), 1));
    }

    #[test]
    fn unavailable_microphone_uses_the_current_default_with_its_actual_name() {
        let selected = select_input_device(
            vec![("Microphone (2- USB Headset)".to_string(), 1)],
            "Microphone (1- USB Headset)",
            Some(("Microphone (2- USB Headset)".to_string(), 1)),
        )
        .expect("A stale endpoint name must not prevent testing the current default");
        assert_eq!(selected, ("Microphone (2- USB Headset)".to_string(), 1));
    }

    #[test]
    fn unavailable_microphone_without_a_default_remains_an_error() {
        assert!(select_input_device::<u8>(Vec::new(), "USB Microphone", None).is_err());
    }

    #[test]
    fn display_suffixes_do_not_change_endpoint_names() {
        assert_eq!(
            normalize_device_names(vec![
                " Microphone (2- USB Headset) (input) ".to_string(),
                "Microphone (2- USB Headset)".to_string(),
                "  ".to_string(),
            ]),
            vec!["Microphone (2- USB Headset)".to_string()]
        );
    }

    #[cfg(windows)]
    #[test]
    fn signal_check_reports_a_stalled_driver_until_its_workers_exit() {
        use super::{begin_signal_check, Duration, Instant, Mutex};
        let check = Mutex::default();
        let start = Instant::now();
        let permit = begin_signal_check(&check, start).unwrap();
        let worker = permit.clone();
        assert_eq!(
            begin_signal_check(&check, start + Duration::from_secs(1)).unwrap_err(),
            "A signal check is already running."
        );
        drop(permit);
        let after_timeout = start + Duration::from_secs(6);
        assert_eq!(
            begin_signal_check(&check, after_timeout).unwrap_err(),
            "The audio device is not responding. Try again later."
        );
        drop(worker);
        assert!(begin_signal_check(&check, after_timeout).is_ok());
    }

    #[cfg(windows)]
    #[test]
    fn signal_check_retains_detection_after_the_source_goes_quiet() {
        use super::{calculate_levels, SignalObservation, SignalResult};
        let mut observation = SignalObservation {
            source: "systemAudio",
            level: None,
            detected: false,
        };
        assert_eq!(observation.result(), SignalResult::NoSignal);
        assert!(calculate_levels(&[], 2).is_none());
        assert!(calculate_levels(&[f32::NAN], 1).is_none());
        observation.observe(&calculate_levels(&[0.5, 0.5], 2).unwrap());
        observation.observe(&calculate_levels(&[0.0, 0.0], 2).unwrap());
        assert_eq!(observation.result(), SignalResult::Detected);
        assert_eq!(observation.level.unwrap().rms, 0.0);
    }
}
