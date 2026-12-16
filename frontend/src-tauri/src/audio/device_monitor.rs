// Audio device monitoring for disconnect/reconnect detection
use anyhow::Result;
use log::{debug, error, info, warn};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use super::devices::{list_audio_devices, AudioDevice};

/// Device monitoring events
#[derive(Debug, Clone)]
pub enum DeviceEvent {
    /// A device that was in use has disconnected
    DeviceDisconnected {
        device_name: String,
        device_type: DeviceMonitorType,
    },
    /// A previously disconnected device has reconnected
    DeviceReconnected {
        device_name: String,
        device_type: DeviceMonitorType,
    },
    /// Device list has changed (new device added or removed)
    DeviceListChanged,
    /// The system default device changed while the recording follows the
    /// default. `device_name` is the new default; capture should reopen on it.
    DefaultDeviceChanged {
        device_name: String,
        device_type: DeviceMonitorType,
    },
}

/// Type of device being monitored
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DeviceMonitorType {
    Microphone,
    SystemAudio,
}

/// Monitor state for a single device
#[derive(Debug, Clone)]
struct MonitoredDevice {
    name: String,
    device_type: DeviceMonitorType,
    consecutive_missing: u32,
    is_bluetooth: bool,
    /// The preference is the system default, so capture follows a change of it.
    follows_default: bool,
}

impl MonitoredDevice {
    fn new(name: String, device_type: DeviceMonitorType) -> Self {
        // Heuristic: check if device name contains bluetooth-related keywords
        let is_bluetooth = name.to_lowercase().contains("airpods")
            || name.to_lowercase().contains("bluetooth")
            || name.to_lowercase().contains("wireless");

        Self {
            name,
            device_type,
            consecutive_missing: 0,
            is_bluetooth,
            follows_default: false,
        }
    }

    fn kind(&self) -> &'static str {
        match self.device_type {
            DeviceMonitorType::Microphone => "microphone",
            DeviceMonitorType::SystemAudio => "output",
        }
    }

    fn label(&self) -> String {
        super::device_log::label(self.kind(), &self.name)
    }

    /// Get appropriate disconnect threshold based on device type
    fn disconnect_threshold(&self) -> u32 {
        // Bluetooth devices get more grace period (they can briefly disconnect)
        if self.is_bluetooth {
            3 // 3 polling cycles (6-15 seconds)
        } else {
            2 // 2 polling cycles (4-10 seconds)
        }
    }

    /// Get appropriate reconnect check interval
    #[allow(dead_code)]
    fn reconnect_interval(&self) -> Duration {
        if self.is_bluetooth {
            Duration::from_secs(5) // Check every 5s for Bluetooth
        } else {
            Duration::from_secs(3) // Check every 3s for wired devices
        }
    }
}

const FAST_DEVICE_CHECK: Duration = Duration::from_secs(2);
const HEALTHY_DEVICE_CHECK: Duration = Duration::from_secs(5);

fn device_check_interval(devices: &[MonitoredDevice]) -> Duration {
    if devices.iter().any(|device| device.consecutive_missing > 0) {
        FAST_DEVICE_CHECK
    } else {
        HEALTHY_DEVICE_CHECK
    }
}

/// Audio device monitor that detects disconnects and reconnects
pub struct AudioDeviceMonitor {
    monitor_handle: Option<JoinHandle<()>>,
    event_sender: mpsc::UnboundedSender<DeviceEvent>,
    stop_signal: Arc<tokio::sync::Notify>,
}

impl AudioDeviceMonitor {
    /// Create a new device monitor
    pub fn new() -> (Self, mpsc::UnboundedReceiver<DeviceEvent>) {
        let (event_sender, event_receiver) = mpsc::unbounded_channel();
        let stop_signal = Arc::new(tokio::sync::Notify::new());

        (
            Self {
                monitor_handle: None,
                event_sender,
                stop_signal,
            },
            event_receiver,
        )
    }

    /// Start monitoring specified devices
    pub fn start_monitoring(
        &mut self,
        microphone: Option<Arc<AudioDevice>>,
        system_audio: Option<Arc<AudioDevice>>,
    ) -> Result<()> {
        self.start_monitoring_following(microphone, system_audio, false)
    }

    /// Start monitoring. With `follow_default_output` the system source
    /// follows a change of the system default output device.
    pub fn start_monitoring_following(
        &mut self,
        microphone: Option<Arc<AudioDevice>>,
        system_audio: Option<Arc<AudioDevice>>,
        follow_default_output: bool,
    ) -> Result<()> {
        if self.monitor_handle.is_some() {
            warn!("Device monitor already running");
            return Ok(());
        }

        let mut monitored_devices = Vec::new();

        if let Some(mic) = microphone {
            monitored_devices.push(MonitoredDevice::new(
                mic.name.clone(),
                DeviceMonitorType::Microphone,
            ));
            let monitored = monitored_devices.last().unwrap();
            info!(
                "🔍 Monitoring {} (Bluetooth: {})",
                monitored.label(),
                monitored.is_bluetooth
            );
        }

        if let Some(sys) = system_audio {
            let mut monitored =
                MonitoredDevice::new(sys.name.clone(), DeviceMonitorType::SystemAudio);
            monitored.follows_default = follow_default_output;
            info!(
                "🔍 Monitoring {} (Bluetooth: {}, follows the default: {})",
                monitored.label(),
                monitored.is_bluetooth,
                monitored.follows_default
            );
            monitored_devices.push(monitored);
        }

        if monitored_devices.is_empty() {
            return Err(anyhow::anyhow!("No devices to monitor"));
        }

        let event_sender = self.event_sender.clone();
        let stop_signal = self.stop_signal.clone();

        let handle = tokio::spawn(async move {
            Self::monitor_loop(monitored_devices, event_sender, stop_signal).await;
        });

        self.monitor_handle = Some(handle);
        info!("✅ Device monitor started");
        Ok(())
    }

    /// Stop monitoring
    pub async fn stop_monitoring(&mut self) {
        info!("Stopping device monitor");
        self.stop_signal.notify_one();

        if let Some(mut handle) = self.monitor_handle.take() {
            if tokio::time::timeout(Duration::from_secs(3), &mut handle)
                .await
                .is_err()
            {
                handle.abort();
                warn!("Audio device monitoring did not stop before the deadline");
            }
        }

        info!("Device monitor stopped");
    }

    /// Main monitoring loop
    async fn monitor_loop(
        mut monitored_devices: Vec<MonitoredDevice>,
        event_sender: mpsc::UnboundedSender<DeviceEvent>,
        stop_signal: Arc<tokio::sync::Notify>,
    ) {
        let mut last_device_list = Vec::new();
        let mut check_interval = FAST_DEVICE_CHECK;

        loop {
            // Check for stop signal with timeout
            tokio::select! {
                _ = stop_signal.notified() => {
                    info!("Device monitor received stop signal");
                    break;
                }
                _ = tokio::time::sleep(check_interval) => {
                    // Continue with monitoring check
                }
            }

            // Enumeration can block inside a driver. Stopping the monitor
            // must not wait for that native call or pin the async executor.
            let runtime = tokio::runtime::Handle::current();
            let follow_default = monitored_devices
                .iter()
                .any(|device| device.follows_default);
            let scan = tokio::task::spawn_blocking(move || {
                let devices = runtime.block_on(list_audio_devices());
                let default_output = follow_default
                    .then(|| {
                        super::com_anchor::ensure_device_enumerator();
                        super::devices::default_output_device().ok()
                    })
                    .flatten()
                    .map(|device| device.name);
                devices.map(|devices| (devices, default_output))
            });
            let (current_devices, default_output) = match tokio::select! {
                _ = stop_signal.notified() => break,
                result = scan => result,
            } {
                Ok(Ok(scan)) => scan,
                _ => {
                    error!("Failed to list audio devices");
                    continue;
                }
            };

            // Check if device list changed
            if current_devices.len() != last_device_list.len() {
                debug!(
                    "Device list changed: {} -> {} devices",
                    last_device_list.len(),
                    current_devices.len()
                );
                let _ = event_sender.send(DeviceEvent::DeviceListChanged);
            }
            last_device_list = current_devices.clone();

            for event in check_devices(
                &mut monitored_devices,
                &current_devices,
                default_output.as_deref(),
            ) {
                let _ = event_sender.send(event);
            }

            let next_interval = device_check_interval(&monitored_devices);
            if next_interval != check_interval {
                debug!("Adjusting monitor interval to {:?}", next_interval);
                check_interval = next_interval;
            }
        }
    }
}

/// One monitoring pass: compare the monitored devices with the current list
/// and, for a device that follows the default, with the current default.
fn check_devices(
    monitored_devices: &mut [MonitoredDevice],
    current_devices: &[AudioDevice],
    default_output: Option<&str>,
) -> Vec<DeviceEvent> {
    let mut events = Vec::new();
    for monitored in monitored_devices {
        let kind = match monitored.device_type {
            DeviceMonitorType::Microphone => super::devices::DeviceType::Input,
            DeviceMonitorType::SystemAudio => super::devices::DeviceType::Output,
        };
        let present = |name: &str| {
            current_devices
                .iter()
                .any(|device| device.name == name && device.device_type == kind)
        };

        if monitored.follows_default && monitored.device_type == DeviceMonitorType::SystemAudio {
            if let Some(default) =
                default_output.filter(|default| *default != monitored.name && present(default))
            {
                info!(
                    "The default output changed from {} to {}; recording follows it",
                    monitored.label(),
                    super::device_log::label(monitored.kind(), default)
                );
                monitored.name = default.to_owned();
                monitored.consecutive_missing = 0;
                monitored.is_bluetooth =
                    MonitoredDevice::new(default.to_owned(), monitored.device_type).is_bluetooth;
                events.push(DeviceEvent::DefaultDeviceChanged {
                    device_name: monitored.name.clone(),
                    device_type: monitored.device_type,
                });
                continue;
            }
        }

        if present(&monitored.name) {
            // Device is present
            if monitored.consecutive_missing > 0 {
                // Device has reconnected!
                info!(
                    "✅ {} reconnected after {} missing checks",
                    monitored.label(),
                    monitored.consecutive_missing
                );

                events.push(DeviceEvent::DeviceReconnected {
                    device_name: monitored.name.clone(),
                    device_type: monitored.device_type,
                });

                monitored.consecutive_missing = 0;
            }
        } else {
            // Device is missing
            monitored.consecutive_missing += 1;

            debug!(
                "⚠️ {} missing for {} checks (threshold: {})",
                monitored.label(),
                monitored.consecutive_missing,
                monitored.disconnect_threshold()
            );

            // Only emit disconnect event once when threshold is reached
            if monitored.consecutive_missing == monitored.disconnect_threshold() {
                warn!("❌ {} disconnected!", monitored.label());

                events.push(DeviceEvent::DeviceDisconnected {
                    device_name: monitored.name.clone(),
                    device_type: monitored.device_type,
                });
            }
        }
    }
    events
}

impl Default for AudioDeviceMonitor {
    fn default() -> Self {
        Self::new().0
    }
}

impl Drop for AudioDeviceMonitor {
    fn drop(&mut self) {
        // Signal stop
        self.stop_signal.notify_one();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn device_scan_slows_when_healthy_and_speeds_up_when_a_source_is_missing() {
        let mut devices = [
            MonitoredDevice::new("Microphone".into(), DeviceMonitorType::Microphone),
            MonitoredDevice::new("Speakers".into(), DeviceMonitorType::SystemAudio),
        ];
        assert_eq!(device_check_interval(&devices), Duration::from_secs(5));
        devices[1].consecutive_missing = 1;
        assert_eq!(device_check_interval(&devices), Duration::from_secs(2));
        devices[1].consecutive_missing = 0;
        assert_eq!(device_check_interval(&devices), Duration::from_secs(5));
    }

    #[test]
    fn test_bluetooth_detection() {
        let airpods = MonitoredDevice::new(
            "John's AirPods Pro".to_string(),
            DeviceMonitorType::Microphone,
        );
        assert!(airpods.is_bluetooth);
        assert_eq!(airpods.disconnect_threshold(), 3);

        let builtin = MonitoredDevice::new(
            "Built-in Microphone".to_string(),
            DeviceMonitorType::Microphone,
        );
        assert!(!builtin.is_bluetooth);
        assert_eq!(builtin.disconnect_threshold(), 2);
    }

    fn devices(names: &[(&str, super::super::devices::DeviceType)]) -> Vec<AudioDevice> {
        names
            .iter()
            .map(|(name, kind)| AudioDevice::new((*name).to_owned(), kind.clone()))
            .collect()
    }

    #[test]
    fn a_followed_default_output_switches_once_to_the_new_default() {
        use super::super::devices::DeviceType::Output;
        let mut monitored = [MonitoredDevice::new(
            "Synthetic speakers".into(),
            DeviceMonitorType::SystemAudio,
        )];
        monitored[0].follows_default = true;
        let current = devices(&[
            ("Synthetic speakers", Output),
            ("Synthetic headset", Output),
        ]);

        assert!(check_devices(&mut monitored, &current, Some("Synthetic speakers")).is_empty());
        let events = check_devices(&mut monitored, &current, Some("Synthetic headset"));
        assert!(matches!(
            events.as_slice(),
            [DeviceEvent::DefaultDeviceChanged { device_name, device_type: DeviceMonitorType::SystemAudio }]
                if device_name == "Synthetic headset"
        ));
        // Followed once: the next pass sees the same default and stays quiet.
        assert!(check_devices(&mut monitored, &current, Some("Synthetic headset")).is_empty());

        // The headset disappears and Windows falls back to the speakers: the
        // switch replaces a disconnect of the headset.
        let current = devices(&[("Synthetic speakers", Output)]);
        let events = check_devices(&mut monitored, &current, Some("Synthetic speakers"));
        assert!(matches!(
            events.as_slice(),
            [DeviceEvent::DefaultDeviceChanged { device_name, .. }] if device_name == "Synthetic speakers"
        ));
    }

    #[test]
    fn a_named_output_or_an_absent_default_is_not_followed() {
        use super::super::devices::DeviceType::Output;
        let current = devices(&[
            ("Synthetic speakers", Output),
            ("Synthetic headset", Output),
        ]);
        let mut named = [MonitoredDevice::new(
            "Synthetic speakers".into(),
            DeviceMonitorType::SystemAudio,
        )];
        assert!(check_devices(&mut named, &current, Some("Synthetic headset")).is_empty());
        assert_eq!(named[0].name, "Synthetic speakers");

        let mut following = [MonitoredDevice::new(
            "Synthetic speakers".into(),
            DeviceMonitorType::SystemAudio,
        )];
        following[0].follows_default = true;
        // A default that is not in the device list yet is not opened.
        assert!(check_devices(&mut following, &current, Some("Not listed yet")).is_empty());
        assert!(check_devices(&mut following, &current, None).is_empty());
        assert_eq!(following[0].name, "Synthetic speakers");
    }

    #[tokio::test]
    async fn test_monitor_creation() {
        let (mut monitor, _receiver) = AudioDeviceMonitor::new();
        assert!(monitor.monitor_handle.is_none());

        // Stop should be safe even if not started
        monitor.stop_monitoring().await;
    }
}
