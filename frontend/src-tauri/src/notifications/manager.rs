use crate::notifications::{
    settings::{ConsentManager, NotificationSettings},
    system::SystemNotificationHandler,
    types::{Notification, NotificationType},
};
use anyhow::Result;
use log::{error as log_error, info as log_info, warn as log_warn};
use std::sync::Arc;
use tauri::{AppHandle, Runtime};
use tokio::sync::RwLock;

/// Internal persistence backend so tests can exercise `NotificationManager`
/// without mutating user settings on disk.
enum SettingsBackend<R: Runtime> {
    Disk(Arc<ConsentManager<R>>),
    #[cfg(test)]
    Memory(Arc<RwLock<NotificationSettings>>),
}

impl<R: Runtime> SettingsBackend<R> {
    async fn has_consent(&self) -> bool {
        match self {
            Self::Disk(manager) => manager.has_consent().await,
            #[cfg(test)]
            Self::Memory(settings) => settings.read().await.consent_given,
        }
    }

    async fn has_system_permission(&self) -> bool {
        match self {
            Self::Disk(manager) => manager.has_system_permission().await,
            #[cfg(test)]
            Self::Memory(settings) => settings.read().await.system_permission_granted,
        }
    }

    async fn set_system_permission(&self, granted: bool) -> Result<()> {
        match self {
            Self::Disk(manager) => manager.set_system_permission(granted).await,
            #[cfg(test)]
            Self::Memory(settings) => {
                settings.write().await.system_permission_granted = granted;
                Ok(())
            }
        }
    }

    async fn save_settings(&self, new_settings: &NotificationSettings) -> Result<()> {
        match self {
            Self::Disk(manager) => manager.save_settings(new_settings).await,
            #[cfg(test)]
            Self::Memory(settings) => {
                *settings.write().await = new_settings.clone();
                Ok(())
            }
        }
    }

    async fn set_dnd_mode(&self, enabled: bool) -> Result<()> {
        match self {
            Self::Disk(manager) => manager.set_dnd_mode(enabled).await,
            #[cfg(test)]
            Self::Memory(settings) => {
                settings.write().await.manual_dnd_mode = enabled;
                Ok(())
            }
        }
    }

    async fn set_consent(&self, consent: bool) -> Result<()> {
        match self {
            Self::Disk(manager) => manager.set_consent(consent).await,
            #[cfg(test)]
            Self::Memory(settings) => {
                settings.write().await.consent_given = consent;
                Ok(())
            }
        }
    }
}

/// Internal delivery backend so tests never trigger real OS notifications.
enum SystemBackend<R: Runtime> {
    Tauri(Arc<SystemNotificationHandler<R>>),
    #[cfg(test)]
    Mock {
        grant_permission: bool,
        entered_show: Option<Arc<tokio::sync::Notify>>,
        release_show: Option<Arc<tokio::sync::Notify>>,
        shown_count: Arc<std::sync::atomic::AtomicUsize>,
    },
}

impl<R: Runtime> SystemBackend<R> {
    async fn request_permission(&self) -> Result<bool> {
        match self {
            Self::Tauri(handler) => handler.request_permission().await,
            #[cfg(test)]
            Self::Mock {
                grant_permission, ..
            } => Ok(*grant_permission),
        }
    }

    async fn show_notification(&self, notification: Notification) -> Result<()> {
        match self {
            Self::Tauri(handler) => handler.show_notification(notification).await,
            #[cfg(test)]
            Self::Mock {
                entered_show,
                release_show,
                shown_count,
                ..
            } => {
                if let Some(entered) = entered_show {
                    entered.notify_one();
                }
                if let Some(release) = release_show {
                    release.notified().await;
                }
                shown_count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Ok(())
            }
        }
    }

    async fn is_dnd_active(&self) -> bool {
        match self {
            Self::Tauri(handler) => handler.is_dnd_active().await,
            #[cfg(test)]
            Self::Mock { .. } => false,
        }
    }

    async fn get_system_dnd_status(&self) -> bool {
        match self {
            Self::Tauri(handler) => handler.get_system_dnd_status().await,
            #[cfg(test)]
            Self::Mock { .. } => false,
        }
    }

    async fn clear_notifications(&self) -> Result<()> {
        match self {
            Self::Tauri(handler) => handler.clear_notifications().await,
            #[cfg(test)]
            Self::Mock { .. } => Ok(()),
        }
    }
}

/// Central notification manager that coordinates all notification functionality
pub struct NotificationManager<R: Runtime> {
    #[allow(dead_code)] // Reserved for future functionality
    app_handle: AppHandle<R>,
    system_handler: SystemBackend<R>,
    consent_manager: SettingsBackend<R>,
    settings: Arc<RwLock<NotificationSettings>>,
    initialized: Arc<RwLock<bool>>,
}

impl<R: Runtime> NotificationManager<R> {
    /// Create a new notification manager
    pub async fn new(app_handle: AppHandle<R>) -> Result<Self> {
        let system_handler = Arc::new(SystemNotificationHandler::new(app_handle.clone()));
        let consent_manager = Arc::new(ConsentManager::new(app_handle.clone())?);

        // Load initial settings
        let settings = consent_manager
            .get_settings_with_migration()
            .await
            .unwrap_or_else(|_| NotificationSettings::default());

        let manager = Self {
            app_handle,
            system_handler: SystemBackend::Tauri(system_handler),
            consent_manager: SettingsBackend::Disk(consent_manager),
            settings: Arc::new(RwLock::new(settings)),
            initialized: Arc::new(RwLock::new(false)),
        };

        log_info!("NotificationManager created successfully");
        Ok(manager)
    }

    /// Initialize the notification system
    pub async fn initialize(&self) -> Result<()> {
        let mut initialized = self.initialized.write().await;
        if *initialized {
            return Ok(());
        }

        log_info!("Initializing notification system...");

        // Check if this is the first launch
        if !self.consent_manager.has_consent().await {
            log_info!("First launch detected, notification consent will be requested by UI");
        }

        // Try to request system permission if not already granted
        if !self.consent_manager.has_system_permission().await {
            match self.system_handler.request_permission().await {
                Ok(granted) => {
                    self.consent_manager.set_system_permission(granted).await?;
                    self.settings.write().await.system_permission_granted = granted;
                    if granted {
                        log_info!("System notification permission granted");
                    } else {
                        log_warn!("System notification permission was not granted");
                    }
                }
                Err(e) => {
                    log_error!("Failed to request notification permission: {}", e);
                }
            }
        }

        *initialized = true;
        log_info!("Notification system initialized successfully");
        Ok(())
    }

    /// Show a notification if all conditions are met
    pub async fn show_notification(&self, notification: Notification) -> Result<()> {
        // Ensure system is initialized
        if !*self.initialized.read().await {
            self.initialize().await?;
        }

        // Check if we should show notifications
        if !self.should_show_notification(&notification).await {
            log_info!("Skipping notification due to settings");
            return Ok(());
        }

        // Log the notification attempt
        log_info!("Showing notification");

        // Show the notification
        self.system_handler.show_notification(notification).await
    }

    /// Show a recording started notification
    pub async fn show_recording_started(&self, meeting_name: Option<String>) -> Result<()> {
        let enabled = {
            let settings = self.settings.read().await;
            settings.notification_preferences.show_recording_started
        };
        log_info!(
            "🔔 Checking notification settings - show_recording_started: {}",
            enabled
        );

        if !enabled {
            log_info!("🚫 Recording started notification is disabled, skipping");
            return Ok(());
        }

        log_info!("✅ Recording started notification is enabled, showing notification");
        let notification = Notification::recording_started(meeting_name);
        self.show_notification(notification).await
    }

    /// Show a recording stopped notification
    pub async fn show_recording_stopped(&self) -> Result<()> {
        let enabled = {
            let settings = self.settings.read().await;
            settings.notification_preferences.show_recording_stopped
        };
        if !enabled {
            return Ok(());
        }

        let notification = Notification::recording_stopped();
        self.show_notification(notification).await
    }

    /// Show a recording paused notification
    pub async fn show_recording_paused(&self) -> Result<()> {
        let enabled = {
            let settings = self.settings.read().await;
            settings.notification_preferences.show_recording_paused
        };
        if !enabled {
            return Ok(());
        }

        let notification = Notification::recording_paused();
        self.show_notification(notification).await
    }

    /// Show a recording resumed notification
    pub async fn show_recording_resumed(&self) -> Result<()> {
        let enabled = {
            let settings = self.settings.read().await;
            settings.notification_preferences.show_recording_resumed
        };
        if !enabled {
            return Ok(());
        }

        let notification = Notification::recording_resumed();
        self.show_notification(notification).await
    }

    /// Show a transcription complete notification
    pub async fn show_transcription_complete(&self, file_path: Option<String>) -> Result<()> {
        let enabled = {
            let settings = self.settings.read().await;
            settings
                .notification_preferences
                .show_transcription_complete
        };
        if !enabled {
            return Ok(());
        }

        let notification = Notification::transcription_complete(file_path);
        self.show_notification(notification).await
    }

    /// Show a meeting reminder notification
    pub async fn show_meeting_reminder(
        &self,
        minutes_until: u64,
        meeting_title: Option<String>,
    ) -> Result<()> {
        let enabled = {
            let settings = self.settings.read().await;
            settings.notification_preferences.show_meeting_reminders
                && settings
                    .notification_preferences
                    .meeting_reminder_minutes
                    .contains(&minutes_until)
        };
        if !enabled {
            return Ok(());
        }

        let notification = Notification::meeting_reminder(minutes_until, meeting_title);
        self.show_notification(notification).await
    }

    /// Show a system error notification
    pub async fn show_system_error(&self, error: String) -> Result<()> {
        let enabled = {
            let settings = self.settings.read().await;
            settings.notification_preferences.show_system_errors
        };
        if !enabled {
            return Ok(());
        }

        let notification = Notification::system_error(error);
        self.show_notification(notification).await
    }

    /// Show a test notification
    pub async fn show_test_notification(&self) -> Result<()> {
        let notification = Notification::test_notification();
        self.system_handler.show_notification(notification).await
    }

    /// Get current notification settings
    pub async fn get_settings(&self) -> NotificationSettings {
        self.settings.read().await.clone()
    }

    /// Update notification settings
    pub async fn update_settings(&self, new_settings: NotificationSettings) -> Result<()> {
        log_info!("📝 Updating notification settings:");
        log_info!(
            "   show_recording_started: {}",
            new_settings.notification_preferences.show_recording_started
        );
        log_info!(
            "   show_recording_stopped: {}",
            new_settings.notification_preferences.show_recording_stopped
        );

        // Validate settings
        crate::notifications::settings::validate_settings(&new_settings)?;

        // Save to disk
        self.consent_manager.save_settings(&new_settings).await?;
        log_info!("💾 Settings saved to disk");

        // Update in-memory settings
        let mut settings = self.settings.write().await;
        *settings = new_settings;

        log_info!("✅ Notification settings updated successfully");
        Ok(())
    }

    /// Check if Do Not Disturb is active (system or manual)
    pub async fn is_dnd_active(&self) -> bool {
        let (manual_dnd, respect_dnd) = {
            let settings = self.settings.read().await;
            (settings.manual_dnd_mode, settings.respect_do_not_disturb)
        };

        // Check manual DND first
        if manual_dnd {
            return true;
        }

        // Check system DND if user wants to respect it
        if respect_dnd {
            self.system_handler.is_dnd_active().await
        } else {
            false
        }
    }

    /// Get system DND status
    pub async fn get_system_dnd_status(&self) -> bool {
        self.system_handler.get_system_dnd_status().await
    }

    /// Enable or disable manual DND mode
    pub async fn set_manual_dnd(&self, enabled: bool) -> Result<()> {
        self.consent_manager.set_dnd_mode(enabled).await?;

        // Update in-memory settings
        let mut settings = self.settings.write().await;
        settings.manual_dnd_mode = enabled;

        log_info!("Manual DND mode set to: {}", enabled);
        Ok(())
    }

    /// Request notification permission from the system
    pub async fn request_permission(&self) -> Result<bool> {
        let granted = self.system_handler.request_permission().await?;
        self.consent_manager.set_system_permission(granted).await?;

        // Update in-memory settings
        let mut settings = self.settings.write().await;
        settings.system_permission_granted = granted;

        Ok(granted)
    }

    /// Set user consent for notifications
    pub async fn set_consent(&self, consent: bool) -> Result<()> {
        self.consent_manager.set_consent(consent).await?;

        // Update in-memory settings
        let mut settings = self.settings.write().await;
        settings.consent_given = consent;

        log_info!("User consent set to: {}", consent);
        Ok(())
    }

    /// Check if we should show a specific notification based on settings
    async fn should_show_notification(&self, notification: &Notification) -> bool {
        let settings = self.settings.read().await.clone();

        // Check basic consent and permissions
        if !settings.consent_given || !settings.system_permission_granted {
            return false;
        }

        // Check DND status
        if settings.manual_dnd_mode
            || (settings.respect_do_not_disturb && self.system_handler.is_dnd_active().await)
        {
            // Only show critical notifications when DND is active
            match notification.priority {
                crate::notifications::types::NotificationPriority::Critical => {}
                _ => return false,
            }
        }

        // Check notification type specific settings
        match &notification.notification_type {
            NotificationType::RecordingStarted => {
                settings.notification_preferences.show_recording_started
            }
            NotificationType::RecordingStopped => {
                settings.notification_preferences.show_recording_stopped
            }
            NotificationType::RecordingPaused => {
                settings.notification_preferences.show_recording_paused
            }
            NotificationType::RecordingResumed => {
                settings.notification_preferences.show_recording_resumed
            }
            NotificationType::TranscriptionComplete => {
                settings
                    .notification_preferences
                    .show_transcription_complete
            }
            NotificationType::MeetingReminder(_) => {
                settings.notification_preferences.show_meeting_reminders
            }
            NotificationType::SystemError(_) => {
                settings.notification_preferences.show_system_errors
            }
            NotificationType::Test => true, // Always show test notifications
        }
    }

    /// Clear all notifications
    pub async fn clear_notifications(&self) -> Result<()> {
        self.system_handler.clear_notifications().await
    }

    /// Check if the notification system is properly initialized and ready
    pub async fn is_ready(&self) -> bool {
        *self.initialized.read().await
    }

    /// Get notification statistics (for analytics/debugging)
    pub async fn get_stats(&self) -> NotificationStats {
        let settings = self.settings.read().await.clone();

        NotificationStats {
            consent_given: settings.consent_given,
            system_permission_granted: settings.system_permission_granted,
            manual_dnd_active: settings.manual_dnd_mode,
            system_dnd_active: self.get_system_dnd_status().await,
            recording_notifications_enabled: settings
                .notification_preferences
                .show_recording_started,
            meeting_reminders_enabled: settings.notification_preferences.show_meeting_reminders,
        }
    }
}

/// Notification system statistics
#[derive(Debug, Clone, serde::Serialize)]
pub struct NotificationStats {
    pub consent_given: bool,
    pub system_permission_granted: bool,
    pub manual_dnd_active: bool,
    pub system_dnd_active: bool,
    pub recording_notifications_enabled: bool,
    pub meeting_reminders_enabled: bool,
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;
    use tokio::sync::Notify;

    fn mock_manager(
        initial_settings: NotificationSettings,
        grant_permission: bool,
        entered_show: Option<Arc<Notify>>,
        release_show: Option<Arc<Notify>>,
    ) -> (
        tauri::App<tauri::test::MockRuntime>,
        Arc<NotificationManager<tauri::test::MockRuntime>>,
        Arc<AtomicUsize>,
    ) {
        let app = tauri::test::mock_app();
        let shown_count = Arc::new(AtomicUsize::new(0));
        let persisted = Arc::new(RwLock::new(initial_settings.clone()));
        let manager = Arc::new(NotificationManager {
            app_handle: app.handle().clone(),
            system_handler: SystemBackend::Mock {
                grant_permission,
                entered_show,
                release_show,
                shown_count: shown_count.clone(),
            },
            consent_manager: SettingsBackend::Memory(persisted),
            settings: Arc::new(RwLock::new(initial_settings)),
            initialized: Arc::new(RwLock::new(false)),
        });
        (app, manager, shown_count)
    }

    #[tokio::test]
    async fn initialize_updates_in_memory_system_permission_granted() {
        let mut initial = NotificationSettings::default();
        initial.consent_given = true;
        initial.system_permission_granted = false;
        initial.notification_preferences.show_recording_started = true;

        let (_app, manager, shown_count) = mock_manager(initial, true, None, None);

        assert!(!manager.get_settings().await.system_permission_granted);
        manager.initialize().await.unwrap();
        assert!(manager.get_settings().await.system_permission_granted);

        // First-launch notifications must not be silently suppressed after initialize().
        manager
            .show_recording_started(Some("Standup".to_string()))
            .await
            .unwrap();
        assert_eq!(shown_count.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn show_recording_started_before_initialize_does_not_self_deadlock() {
        let mut initial = NotificationSettings::default();
        initial.consent_given = true;
        initial.system_permission_granted = false;
        initial.notification_preferences.show_recording_started = true;

        let (_app, manager, shown_count) = mock_manager(initial, true, None, None);

        // Calling show_recording_started() before initialize() invokes initialize()
        // (which acquires settings.write()) inside show_notification(). Dropping the
        // settings.read() guard before show_notification() prevents a self-deadlock.
        tokio::time::timeout(
            Duration::from_secs(2),
            manager.show_recording_started(Some("Weekly Sync".to_string())),
        )
        .await
        .expect("show_recording_started must not deadlock when initializing")
        .unwrap();

        assert!(manager.get_settings().await.system_permission_granted);
        assert_eq!(shown_count.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn concurrent_show_recording_started_and_update_settings_never_deadlock() {
        let mut initial = NotificationSettings::default();
        initial.consent_given = true;
        initial.system_permission_granted = true;
        initial.notification_preferences.show_recording_started = true;

        let entered_show = Arc::new(Notify::new());
        let release_show = Arc::new(Notify::new());
        let (_app, manager, shown_count) = mock_manager(
            initial.clone(),
            true,
            Some(entered_show.clone()),
            Some(release_show.clone()),
        );
        manager.initialize().await.unwrap();

        let show_manager = manager.clone();
        let show_task = tokio::spawn(async move {
            show_manager
                .show_recording_started(Some("Concurrent Test".to_string()))
                .await
        });

        tokio::time::timeout(Duration::from_secs(2), entered_show.notified())
            .await
            .expect("show_recording_started should reach delivery");

        // While show_recording_started is awaiting delivery, update_settings must be
        // able to acquire the settings write lock immediately without deadlocking.
        let mut updated = initial;
        updated.notification_preferences.show_recording_started = false;
        tokio::time::timeout(Duration::from_secs(2), manager.update_settings(updated))
            .await
            .expect("update_settings must not block behind show_recording_started")
            .unwrap();

        release_show.notify_one();
        tokio::time::timeout(Duration::from_secs(2), show_task)
            .await
            .expect("show_recording_started task should complete")
            .unwrap()
            .unwrap();

        assert_eq!(shown_count.load(Ordering::SeqCst), 1);
        assert!(
            !manager
                .get_settings()
                .await
                .notification_preferences
                .show_recording_started
        );
    }
}
