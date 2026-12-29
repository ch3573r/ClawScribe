//! Channel selection stays local; downloads and signature verification remain
//! owned by Tauri's updater. Never accept an endpoint supplied by the webview.
use semver::Version;
use serde::{Deserialize, Serialize};
use std::{sync::Mutex, time::Duration};
use tauri::{ipc::Channel, AppHandle, Manager, ResourceId, Runtime, Webview};
use tauri_plugin_store::StoreExt;
use tauri_plugin_updater::{Update, UpdaterExt};

// Prefer the destination as soon as the transfer completes. Before then, the
// original repository serves both channels. Never follow a feed's Location.
#[derive(Clone, Copy, Debug)]
struct ReleaseSource {
    stable: &'static str,
    api: &'static str,
    downloads: &'static str,
}

const ORGANIZATION: ReleaseSource = ReleaseSource {
    stable: "https://github.com/Rismondo-Net/ClawScribe/releases/latest/download/latest.json",
    api: "https://api.github.com/repos/Rismondo-Net/ClawScribe/releases?per_page=100",
    downloads: "https://github.com/Rismondo-Net/ClawScribe/releases/download/",
};
const ORIGINAL: ReleaseSource = ReleaseSource {
    stable: "https://github.com/ch3573r/ClawScribe/releases/latest/download/latest.json",
    api: "https://api.github.com/repos/ch3573r/ClawScribe/releases?per_page=100",
    downloads: "https://github.com/ch3573r/ClawScribe/releases/download/",
};
const INVALID_MANIFEST: &str =
    "The release metadata does not match its installer. Try again after the release is corrected.";
const MAX_RELEASE_BYTES: usize = 4 * 1024 * 1024;
static PREFERENCE_LOCK: Mutex<()> = Mutex::new(());

// Queued imports, summaries, saved answers and outbound deliveries can run beside
// each other and beside audio work. They share this gate; installation needs
// the exclusive side plus the native job slot (recording, transcription, import,
// library backup). Rust owns every permit below. Nothing is parked in a
// webview resource, so a page reload can neither strand nor release one.
static WORK_INSTALL_GATE: tokio::sync::RwLock<()> = tokio::sync::RwLock::const_new(());
const BUSY_MESSAGE: &str = "Wait for recording, transcription, imports, summaries, answers, or exports to finish before installing.";
const AUDIO_SAVING_MESSAGE: &str =
    "The audio of the last recording is still being saved. Install the update when saving has finished.";

/// Admission for durable or outbound work that an installer restart would cut off.
pub(crate) fn admit_work() -> Result<tokio::sync::RwLockReadGuard<'static, ()>, String> {
    WORK_INSTALL_GATE
        .try_read()
        .map_err(|_| "ClawScribe is installing an update. Try again after it restarts.".into())
}

struct UpdateInstallPermit {
    _work: tokio::sync::RwLockWriteGuard<'static, ()>,
    _native: tokio::sync::OwnedSemaphorePermit,
}

impl UpdateInstallPermit {
    fn acquire() -> Result<Self, String> {
        let work = WORK_INSTALL_GATE.try_write().map_err(|_| BUSY_MESSAGE)?;
        let native = crate::audio::inference::claim_job().map_err(|_| BUSY_MESSAGE)?;
        // Stop frees the slot before the audio is encoded. The restart would
        // cut that save off, so it counts as running work.
        if crate::audio::background_save::is_saving() {
            return Err(AUDIO_SAVING_MESSAGE.into());
        }
        Ok(Self {
            _work: work,
            _native: native,
        })
    }
}

// The installer is bounded in memory and tied to the exact checked release.
const MAX_INSTALLER_BYTES: u64 = 1024 * 1024 * 1024;
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(300);
// Staged bytes are cleared if unused for this long; a newer download resets the timer.
const STAGED_TTL: Duration = Duration::from_secs(30 * 60);

struct StagedUpdate {
    rid: ResourceId,
    update: Update,
    bytes: Vec<u8>,
}

// The generation covers the download in flight as well as its retained bytes.
struct UpdateStage<T> {
    generation: u64,
    installer: Option<T>,
}

impl<T> UpdateStage<T> {
    const fn new() -> Self {
        Self {
            generation: 0,
            installer: None,
        }
    }

    fn invalidate(&mut self) -> u64 {
        self.installer = None;
        self.generation = self.generation.wrapping_add(1);
        self.generation
    }

    fn publish(&mut self, generation: u64, installer: T) -> Result<(), String> {
        if generation != self.generation {
            return Err("The selected update changed. Check for updates again.".into());
        }
        self.installer = Some(installer);
        Ok(())
    }

    fn expire(&mut self, generation: u64) {
        if self.generation == generation {
            self.installer = None;
        }
    }
}

static STAGED: Mutex<UpdateStage<StagedUpdate>> = Mutex::new(UpdateStage::new());
static DOWNLOAD_FLIGHT: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn staged() -> std::sync::MutexGuard<'static, UpdateStage<StagedUpdate>> {
    STAGED
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn over_installer_cap(content_length: Option<u64>, received: u64) -> bool {
    content_length.is_some_and(|length| length > MAX_INSTALLER_BYTES)
        || received > MAX_INSTALLER_BYTES
}

fn bytes_exceed_install_cap(len: usize) -> bool {
    len as u64 > MAX_INSTALLER_BYTES
}

fn installer_path<'a>(url: &'a str, version: &str) -> Option<(&'a str, &'a str)> {
    let path = url
        .strip_prefix(ORGANIZATION.downloads)
        .or_else(|| url.strip_prefix(ORIGINAL.downloads))?;
    let (tag, name) = path.split_once('/')?;
    (runtime_version(tag)?.to_string() == version
        && name == format!("ClawScribe_{version}_x64-setup.exe"))
    .then_some((tag, name))
}

fn install_error(error: &tauri_plugin_updater::Error) -> String {
    use tauri_plugin_updater::Error;
    match error {
        Error::Io(io) if io.kind() == std::io::ErrorKind::PermissionDenied || io.raw_os_error() == Some(5) => {
            "Windows blocked the installer. Ask your administrator to review the device security policy.".into()
        }
        Error::Minisign(_) | Error::Base64(_) | Error::SignatureUtf8(_) => {
            "The update signature could not be verified. Try again later.".into()
        }
        Error::Reqwest(_) | Error::Network(_) => {
            "The update could not be downloaded. Check your connection and try again.".into()
        }
        _ => "The update could not be installed. Try again.".into(),
    }
}

#[derive(Clone, Debug, Serialize)]
#[serde(tag = "event", content = "data")]
pub enum DownloadEvent {
    #[serde(rename_all = "camelCase")]
    Started { content_length: Option<u64> },
    #[serde(rename_all = "camelCase")]
    Progress { chunk_length: usize },
}

/// Downloads and signature-verifies the checked update without blocking other
/// work. The verified bytes stay in Rust until [`install_app_update`].
#[tauri::command]
pub async fn download_app_update<R: Runtime>(
    webview: Webview<R>,
    rid: ResourceId,
    on_event: Channel<DownloadEvent>,
) -> Result<(), String> {
    let _flight = DOWNLOAD_FLIGHT
        .try_lock()
        .map_err(|_| "An update download is already running. Wait for it to finish.")?;
    // A temporarily busy install can be retried against the same checked release.
    let generation = {
        let mut stage = staged();
        if stage.installer.as_ref().is_some_and(|item| item.rid == rid) {
            return Ok(());
        }
        stage.invalidate()
    };
    // Fail early instead of downloading a large installer that cannot be used.
    drop(UpdateInstallPermit::acquire()?);
    let update = webview
        .resources_table()
        .get::<Update>(rid)
        .map_err(|_| "The selected update is no longer available. Check for updates again.")?;
    if installer_path(update.download_url.as_str(), &update.version).is_none() {
        return Err(INVALID_MANIFEST.into());
    }
    let mut update = (*update).clone();
    update.timeout = Some(DOWNLOAD_TIMEOUT);

    let over = std::sync::Arc::new(tokio::sync::Notify::new());
    let signal = over.clone();
    let (mut received, mut first) = (0u64, true);
    let download = update.download(
        move |chunk_length, content_length| {
            if first {
                first = false;
                let _ = on_event.send(DownloadEvent::Started { content_length });
            }
            received = received.saturating_add(chunk_length as u64);
            if over_installer_cap(content_length, received) {
                signal.notify_one();
                return;
            }
            let _ = on_event.send(DownloadEvent::Progress { chunk_length });
        },
        || {},
    );
    // Dropping the download future stops reading and frees its buffer.
    let bytes = tokio::select! {
        result = download => result.map_err(|error| install_error(&error))?,
        _ = over.notified() => return Err("The update download is larger than expected and was stopped.".into()),
    };
    if bytes_exceed_install_cap(bytes.len()) {
        return Err("The update download is larger than expected and was stopped.".into());
    }
    staged().publish(generation, StagedUpdate { rid, update, bytes })?;
    // Expire the staged bytes after STAGED_TTL so the heap cannot hold 1 GiB
    // indefinitely after a page reload. The generation key ensures a stale timer
    // does not discard bytes from a newer download.
    tokio::spawn(async move {
        tokio::time::sleep(STAGED_TTL).await;
        staged().expire(generation);
    });
    Ok(())
}

/// Installs the exact bytes staged for `rid`. The permit lives on this task, so
/// it covers the whole installer hand-off, survives a page reload, and is
/// released when the installer fails; on success the installer ends the process.
#[tauri::command]
pub async fn install_app_update(
    rid: ResourceId,
    edits: tauri::State<'_, crate::summary::edit_exit::SummaryEditsState>,
) -> Result<(), String> {
    let permit = UpdateInstallPermit::acquire()?;
    edits.ensure_saved_for_update()?;
    let staged = staged()
        .installer
        .take_if(|installer| installer.rid == rid)
        .ok_or("The downloaded update is no longer available. Check for updates again.")?;
    tauri::async_runtime::spawn_blocking(move || {
        let _permit = permit;
        staged
            .update
            .install(&staged.bytes)
            .map_err(|error| install_error(&error))
    })
    .await
    .map_err(|_| "The installer stopped unexpectedly. Try again.".to_string())?
}

#[tauri::command]
pub fn discard_app_update(rid: ResourceId) {
    // The webview may stop before hand-off if saving meeting edits fails.
    let _ = staged().installer.take_if(|installer| installer.rid == rid);
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum UpdateChannel {
    #[default]
    Stable,
    Preview,
}

fn saved_channel(value: Option<serde_json::Value>) -> UpdateChannel {
    value
        .and_then(|value| serde_json::from_value(value).ok())
        .unwrap_or_default()
}

#[tauri::command]
pub fn get_update_channel<R: Runtime>(app: AppHandle<R>) -> Result<UpdateChannel, String> {
    let _guard = PREFERENCE_LOCK
        .lock()
        .map_err(|_| "Update preference is unavailable.")?;
    let store = app
        .store_builder("updater.json")
        .disable_auto_save()
        .build()
        .map_err(|_| "Could not read update preferences.")?;
    Ok(saved_channel(store.get("channel")))
}

#[tauri::command]
pub fn set_update_channel<R: Runtime>(
    app: AppHandle<R>,
    channel: UpdateChannel,
) -> Result<(), String> {
    let _guard = PREFERENCE_LOCK
        .lock()
        .map_err(|_| "Update preference is unavailable.")?;
    let store = app
        .store_builder("updater.json")
        .disable_auto_save()
        .build()
        .map_err(|_| "Could not read update preferences.")?;
    let previous = store.get("channel");
    store.set("channel", serde_json::json!(channel));
    if store.save().is_err() {
        if let Some(value) = previous {
            store.set("channel", value);
        } else {
            store.delete("channel");
        }
        return Err("Could not save the update channel. Your previous choice is unchanged.".into());
    }
    staged().invalidate();
    Ok(())
}

#[derive(Deserialize)]
struct ReleaseAsset {
    name: String,
    browser_download_url: String,
    size: u64,
    state: String,
}

#[derive(Deserialize)]
struct GithubRelease {
    tag_name: String,
    draft: bool,
    prerelease: bool,
    assets: Vec<ReleaseAsset>,
}

#[derive(Debug)]
struct Candidate {
    version: Version,
    tag_version: Version,
    tag: String,
    prerelease: bool,
}

fn parse_release_tag(tag: &str) -> Option<Version> {
    Version::parse(tag.strip_prefix('v').unwrap_or(tag)).ok()
}

fn numeric_version(version: &Version) -> Version {
    // ProductVersion, installer names and legacy manifests omit the suffix.
    // Only use this form for artifact identity, never for preview ordering.
    Version::new(version.major, version.minor, version.patch)
}

fn runtime_version(tag: &str) -> Option<Version> {
    parse_release_tag(tag).map(|version| numeric_version(&version))
}

// The packaging workflow strips prerelease labels from Tauri's version.
// The compiled crate still identifies the exact installed release.
#[tauri::command]
pub fn get_release_version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

fn newer_release(installed: &Version, manifest: &Version, tag: Option<&Version>) -> bool {
    let offered = tag.unwrap_or(manifest);
    numeric_version(offered) == *manifest && offered.cmp_precedence(installed).is_gt()
}

fn newest_candidate(
    source: ReleaseSource,
    releases: Vec<GithubRelease>,
    floor: &Version,
) -> Option<Candidate> {
    releases
        .into_iter()
        .filter_map(|release| {
            if release.draft {
                return None;
            }
            let tag_version = parse_release_tag(&release.tag_name)?;
            let version = numeric_version(&tag_version);
            // Older public previews sometimes had bare numeric tags. Those
            // cannot prove a later preview of an already-installed version.
            if (!release.prerelease && !tag_version.pre.is_empty())
                || (release.prerelease
                    && tag_version.pre.is_empty()
                    && version == numeric_version(floor))
                || !newer_release(floor, &version, Some(&tag_version))
            {
                return None;
            }
            let root = format!("{}{}/", source.downloads, release.tag_name);
            let manifest_url = format!("{root}latest.json");
            let installer_name = format!("ClawScribe_{version}_x64-setup.exe");
            let installer_url = format!("{root}{installer_name}");
            let has_asset = |name: &str, url: &str| {
                release.assets.iter().any(|asset| {
                    asset.name == name
                        && asset.browser_download_url == url
                        && asset.size > 0
                        && asset.state == "uploaded"
                })
            };
            if !has_asset("latest.json", &manifest_url)
                || !has_asset(&installer_name, &installer_url)
            {
                return None;
            }
            Some(Candidate {
                version,
                tag_version,
                tag: release.tag_name,
                prerelease: release.prerelease,
            })
        })
        .max_by(|a, b| {
            a.version
                .cmp(&b.version)
                .then_with(|| b.prerelease.cmp(&a.prerelease))
                .then_with(|| a.tag_version.cmp_precedence(&b.tag_version))
                .then_with(|| a.tag.cmp(&b.tag))
        })
}

async fn with_source_fallback<T, F: std::future::Future<Output = Result<T, String>>>(
    mut check: impl FnMut(ReleaseSource) -> F,
) -> Result<T, String> {
    // A successful check with no update is authoritative. Retry failures
    // explicitly, including invalid JSON that can stop Tauri's endpoint loop.
    match check(ORGANIZATION).await {
        Ok(result) => Ok(result),
        Err(_) => check(ORIGINAL).await,
    }
}

async fn preview_releases(
    client: &reqwest::Client,
    source: ReleaseSource,
) -> Result<(ReleaseSource, Vec<GithubRelease>), String> {
    let mut response = client
        .get(source.api)
        .header("Accept", "application/vnd.github+json")
        .header("X-GitHub-Api-Version", "2022-11-28")
        .send()
        .await
        .map_err(|_| "Could not reach preview releases. Check your connection and try again.")?;
    if response.status() == reqwest::StatusCode::FORBIDDEN
        || response.status() == reqwest::StatusCode::TOO_MANY_REQUESTS
    {
        return Err(
            "GitHub limited preview update checks. Try again later or select stable releases."
                .into(),
        );
    }
    if !response.status().is_success() {
        return Err("Preview releases are unavailable. Try again later.".into());
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| "Could not read preview releases.")?
    {
        if bytes.len().saturating_add(chunk.len()) > MAX_RELEASE_BYTES {
            return Err("The preview release listing is too large.".into());
        }
        bytes.extend_from_slice(&chunk);
    }
    let releases = serde_json::from_slice(&bytes)
        .map_err(|_| "GitHub returned an invalid preview release listing.")?;
    Ok((source, releases))
}

async fn preview_candidate(floor: &Version) -> Result<Option<(ReleaseSource, Candidate)>, String> {
    let client = reqwest::Client::builder()
        .user_agent("ClawScribe-Updater")
        .timeout(Duration::from_secs(20))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|_| "Could not initialize update discovery.")?;
    let (source, releases) =
        with_source_fallback(|source| preview_releases(&client, source)).await?;
    Ok(newest_candidate(source, releases, floor).map(|candidate| (source, candidate)))
}

fn validate_manifest(
    source: ReleaseSource,
    candidate: Option<&Candidate>,
    version: &str,
    url: &str,
    signature: &str,
    raw: &serde_json::Value,
) -> Result<url::Url, String> {
    // Compare the original string too: URL parsing can silently remove dot
    // segments, a default port, or whitespace from an unexpected path.
    let platform = match raw.get("platforms") {
        Some(platforms) => &platforms["windows-x86_64"],
        None => raw,
    };
    let (tag, name) = installer_path(url, version).ok_or(INVALID_MANIFEST)?;
    if platform["url"].as_str() != Some(url)
        || signature.trim().is_empty()
        || (candidate.is_none() && tag.strip_prefix('v').unwrap_or(tag) != version)
        || candidate.is_some_and(|candidate| {
            version != candidate.version.to_string() || tag != candidate.tag
        })
    {
        return Err(INVALID_MANIFEST.into());
    }
    // GitHub moves the assets but cannot rewrite previously published JSON.
    // Upgrade old installer links when the destination serves the manifest.
    // Never rewrite a new link back to the original owner on fallback.
    let root = if url.starts_with(ORGANIZATION.downloads) {
        ORGANIZATION.downloads
    } else {
        source.downloads
    };
    format!("{root}{tag}/{name}")
        .parse()
        .map_err(|_| INVALID_MANIFEST.into())
}

struct CheckedUpdate {
    resource: Update,
    release_version: Version,
}

async fn check_manifest<R: Runtime>(
    webview: &Webview<R>,
    source: ReleaseSource,
    candidate: Option<&Candidate>,
    installed: &Version,
) -> Result<Option<CheckedUpdate>, String> {
    // Candidate tags have passed semver parsing and both asset checks. No
    // address from the feed, webview or a redirect becomes a new endpoint.
    let endpoint = match candidate {
        Some(release) => format!("{}{}/latest.json", source.downloads, release.tag),
        None => source.stable.to_owned(),
    };
    let current = installed.clone();
    let tag = candidate.map(|release| release.tag_version.clone());
    let updater = webview
        .updater_builder()
        .timeout(Duration::from_secs(25))
        .configure_client(|client| client.https_only(true))
        .version_comparator(move |_, release| {
            newer_release(&current, &release.version, tag.as_ref())
        })
        .endpoints(vec![endpoint
            .parse()
            .map_err(|_| "Invalid release address.")?])
        .map_err(|_| "Invalid release address.")?
        .build()
        .map_err(|_| "Could not initialize the updater.")?;
    let update = updater.check().await.map_err(|_| {
        if candidate.is_some() {
            "Could not verify the preview release metadata. Try again later."
        } else {
            "Could not check stable updates. Check your connection and try again."
        }
    })?;
    let Some(mut update) = update else {
        return Ok(None);
    };
    update.download_url = validate_manifest(
        source,
        candidate,
        &update.version,
        update.download_url.as_str(),
        &update.signature,
        &update.raw_json,
    )?;
    let release_version = match candidate {
        Some(release) => release.tag_version.clone(),
        None => Version::parse(&update.version).map_err(|_| INVALID_MANIFEST)?,
    };
    Ok(Some(CheckedUpdate {
        resource: update,
        release_version,
    }))
}

async fn check_preview<R: Runtime>(
    webview: &Webview<R>,
    floor: &Version,
) -> Result<Option<(CheckedUpdate, bool)>, String> {
    let Some((source, candidate)) = preview_candidate(floor).await? else {
        return Ok(None);
    };
    let update = check_manifest(webview, source, Some(&candidate), floor)
        .await?
        .ok_or("The preview release version does not match its tag.")?;
    Ok(Some((update, candidate.prerelease)))
}

fn select_update<T>(
    stable: Option<T>,
    preview: Result<Option<(T, bool)>, String>,
) -> Result<Option<(T, bool)>, String> {
    match preview {
        Ok(Some(update)) => Ok(Some(update)),
        // Without an actual stable update, keep the error visible and retryable.
        Err(error) if stable.is_none() => Err(error),
        _ => Ok(stable.map(|update| (update, false))),
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateMetadata {
    rid: ResourceId,
    current_version: String,
    version: String,
    date: Option<String>,
    body: Option<String>,
    raw_json: serde_json::Value,
    prerelease: bool,
}

#[derive(Serialize)]
pub struct UpdateCheck {
    channel: UpdateChannel,
    update: Option<UpdateMetadata>,
}

#[tauri::command]
pub async fn check_app_update<R: Runtime>(webview: Webview<R>) -> Result<UpdateCheck, String> {
    staged().invalidate();
    let app = webview.app_handle();
    let channel = get_update_channel(app.clone())?;
    let installed =
        Version::parse(get_release_version()).map_err(|_| "Invalid application version.")?;
    let stable =
        with_source_fallback(|source| check_manifest(&webview, source, None, &installed)).await?;
    let preview = if channel == UpdateChannel::Preview {
        let floor = stable
            .as_ref()
            .map(|update| &update.release_version)
            .unwrap_or(&installed);
        check_preview(&webview, floor).await
    } else {
        Ok(None)
    };
    let update = select_update(stable, preview)?;
    if get_update_channel(app.clone())? != channel {
        return Err("The update channel changed. Check for updates again.".into());
    }
    let update = update.map(|(checked, prerelease)| {
        let update = checked.resource;
        let metadata = UpdateMetadata {
            current_version: installed.to_string(),
            version: checked.release_version.to_string(),
            date: update
                .raw_json
                .get("pub_date")
                .and_then(|value| value.as_str())
                .map(str::to_owned),
            body: update.body.clone(),
            raw_json: update.raw_json.clone(),
            prerelease,
            // Keep the plugin's Update resource in Rust; the caller passes this
            // rid back to download_app_update and install_app_update.
            rid: webview.resources_table().add(update),
        };
        metadata
    });
    Ok(UpdateCheck { channel, update })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[tokio::test]
    async fn install_excludes_summary_and_native_jobs_until_released() {
        use crate::audio::inference::{claim_job, GLOBAL_JOB_TEST_LOCK};
        use crate::summary::SummaryService;

        let _serial = GLOBAL_JOB_TEST_LOCK.lock().await;
        let meeting = "update-admission";
        let summary = SummaryService::register_job(meeting, "openai").unwrap();
        assert!(UpdateInstallPermit::acquire().is_err());
        drop(summary);

        let recording = claim_job().unwrap();
        assert!(UpdateInstallPermit::acquire().is_err());
        assert!(SummaryService::register_job(meeting, "openai").is_ok());
        drop(recording);

        let update = UpdateInstallPermit::acquire().unwrap();
        assert!(SummaryService::register_job(meeting, "openai").is_err());
        assert!(claim_job().is_err());
        drop(update);
        assert!(claim_job().is_ok());
        assert!(SummaryService::register_job(meeting, "openai").is_ok());
    }

    #[test]
    fn post_download_bytes_cap_uses_same_boundary_as_streaming_cap() {
        // Both caps must draw the line at exactly MAX_INSTALLER_BYTES bytes.
        // Test through the production helpers so the boundary lives in one place.
        assert!(!bytes_exceed_install_cap(MAX_INSTALLER_BYTES as usize));
        assert!(bytes_exceed_install_cap(MAX_INSTALLER_BYTES as usize + 1));
        assert!(!over_installer_cap(None, MAX_INSTALLER_BYTES));
        assert!(over_installer_cap(None, MAX_INSTALLER_BYTES + 1));
    }

    #[test]
    fn generation_expiry_does_not_clear_a_newer_download() {
        let mut slot = UpdateStage::new();
        let first = slot.invalidate();
        let current = slot.invalidate();
        assert!(slot.publish(first, vec![1]).is_err());
        slot.publish(current, vec![2]).unwrap();
        slot.expire(first);
        assert_eq!(slot.installer, Some(vec![2]));
        slot.expire(current);
        assert!(slot.installer.is_none());
    }

    #[test]
    fn installer_download_is_bounded_and_limited_to_release_assets() {
        assert!(!over_installer_cap(
            Some(MAX_INSTALLER_BYTES),
            MAX_INSTALLER_BYTES
        ));
        assert!(over_installer_cap(Some(MAX_INSTALLER_BYTES + 1), 0));
        assert!(over_installer_cap(None, MAX_INSTALLER_BYTES + 1));
        for source in [ORIGINAL, ORGANIZATION] {
            let root = source.downloads;
            let name = "ClawScribe_1.2.3_x64-setup.exe";
            let url = format!("{root}v1.2.3/{name}");
            assert!(installer_path(&url, "1.2.3").is_some());
            for invalid in [
                format!("{root}v1.2.4/{name}"),
                format!("{root}v1.2.3/../v1.2.3/{name}"),
                format!("{root}v1.2.3/%2e%2e/{name}"),
                format!("{root}v1.2.3/ClawScribe_1.2.4_x64-setup.exe"),
                format!("{url}/other"),
                format!("{url}?download=1"),
                format!("{url}#fragment"),
                url.replace("https:", "http:"),
                url.replace("github.com", "github.com.example.com"),
                url.replace("github.com", "user@github.com"),
                url.replace("ClawScribe/", "ClawScribe-fork/"),
            ] {
                assert!(installer_path(&invalid, "1.2.3").is_none(), "{invalid}");
            }
        }
    }

    #[tokio::test]
    async fn transfer_uses_original_only_if_destination_fails() {
        let mut attempts = Vec::new();
        let before = with_source_fallback(|source| {
            attempts.push(source.api);
            std::future::ready(if source.api == ORIGINAL.api {
                Ok(Some("update"))
            } else {
                Err("missing".into())
            })
        })
        .await;
        assert_eq!(before, Ok(Some("update")));
        assert_eq!(attempts, [ORGANIZATION.api, ORIGINAL.api]);

        attempts.clear();
        let after = with_source_fallback(|source| {
            attempts.push(source.stable);
            std::future::ready(Ok(None::<()>))
        })
        .await;
        assert_eq!(after, Ok(None));
        assert_eq!(attempts, [ORGANIZATION.stable]);

        let failed =
            with_source_fallback(|_| std::future::ready(Err::<(), _>("offline".into()))).await;
        assert_eq!(failed, Err("offline".into()));
    }

    #[test]
    fn preview_failure_only_falls_back_to_an_available_stable_update() {
        assert_eq!(
            select_update(Some(2), Err("unavailable".into())),
            Ok(Some((2, false)))
        );
        assert_eq!(
            select_update::<u8>(None, Err("unavailable".into())),
            Err("unavailable".into())
        );
        assert_eq!(
            select_update(Some(2), Ok(Some((3, true)))),
            Ok(Some((3, true)))
        );
        assert_eq!(select_update(Some(2), Ok(None)), Ok(Some((2, false))));
    }

    #[tokio::test]
    async fn work_admission_waits_for_install_permit_and_never_outlives_it() {
        use crate::audio::inference::GLOBAL_JOB_TEST_LOCK;

        let _serial = GLOBAL_JOB_TEST_LOCK.lock().await;
        let work = admit_work().unwrap();
        assert!(UpdateInstallPermit::acquire().is_err());
        drop(work);
        // A failed installer drops its permit, so no job is stranded.
        let permit = UpdateInstallPermit::acquire().unwrap();
        assert!(admit_work().is_err());
        drop(permit);
        assert!(admit_work().is_ok());
        assert!(UpdateInstallPermit::acquire().is_ok());
    }

    fn release(tag: &str, prerelease: bool) -> GithubRelease {
        release_from(ORIGINAL, tag, prerelease)
    }

    fn release_from(source: ReleaseSource, tag: &str, prerelease: bool) -> GithubRelease {
        let version = runtime_version(tag).unwrap();
        let installer = format!("ClawScribe_{version}_x64-setup.exe");
        let assets = ["latest.json", &installer].map(|name| {
            json!({
                "name": name, "browser_download_url": format!("{}{tag}/{name}", source.downloads),
                "size": 100, "state": "uploaded"
            })
        });
        serde_json::from_value(json!({
            "tag_name": tag, "prerelease": prerelease, "draft": false,
            "assets": assets
        }))
        .unwrap()
    }

    #[test]
    fn preview_requires_explicit_valid_preference() {
        for value in [
            None,
            Some(json!(true)),
            Some(json!("beta")),
            Some(json!("stable")),
        ] {
            assert_eq!(saved_channel(value), UpdateChannel::Stable);
        }
        assert_eq!(
            saved_channel(Some(json!("preview"))),
            UpdateChannel::Preview
        );
        assert!(serde_json::from_value::<UpdateChannel>(json!("unknown")).is_err());
    }

    #[test]
    fn selects_newest_runtime_version_instead_of_feed_or_lexical_order() {
        let candidate = newest_candidate(
            ORIGINAL,
            vec![
                release("v0.5.9", true),
                release("v0.5.10", true),
                release("v0.5.8", false),
            ],
            &Version::new(0, 5, 7),
        )
        .unwrap();
        assert_eq!(candidate.version, Version::new(0, 5, 10));
        assert!(candidate.prerelease);
    }

    #[test]
    fn includes_newer_stable_and_prefers_stable_for_equal_runtime_versions() {
        let candidate = newest_candidate(
            ORIGINAL,
            vec![release("v0.5.10-beta.1", true), release("v0.5.10", false)],
            &Version::new(0, 5, 9),
        )
        .unwrap();
        assert!(!candidate.prerelease);
        assert_eq!(candidate.tag, "v0.5.10");
    }

    #[test]
    fn compares_preview_numbers_for_equal_runtime_versions() {
        let candidate = newest_candidate(
            ORIGINAL,
            vec![
                release("v0.68.2-preview.10", true),
                release("v0.68.2-preview.9", true),
            ],
            &Version::new(0, 68, 1),
        )
        .unwrap();
        assert_eq!(candidate.tag, "v0.68.2-preview.10");
        assert_eq!(candidate.version, Version::new(0, 68, 2));
    }

    #[test]
    fn preview_revisions_and_stable_upgrade_with_the_same_windows_product_version() {
        let v = |s: &str| Version::parse(s).unwrap();
        let runtime = v("0.75.0");
        let first = v("0.75.0-preview.1");
        let second = v("0.75.0-preview.2");
        for source in [ORIGINAL, ORGANIZATION] {
            let tag = "v0.75.0-preview.2";
            let releases = || vec![release_from(source, tag, true)];
            let next = newest_candidate(source, releases(), &first).unwrap();
            assert_eq!(next.tag_version, second);
            assert_eq!(next.version, runtime);
            assert!(newer_release(&first, &runtime, Some(&next.tag_version)));
            let url = format!("{}{tag}/ClawScribe_0.75.0_x64-setup.exe", source.downloads);
            let raw = json!({"url": url});
            assert!(validate_manifest(source, Some(&next), "0.75.0", &url, "signed", &raw).is_ok());
            assert!(validate_manifest(source, None, "0.75.0", &url, "signed", &raw).is_err());
            for floor in [&second, &v("0.75.0-preview.10"), &runtime, &v("0.76.0")] {
                assert!(newest_candidate(source, releases(), floor).is_none());
            }
        }
        assert!(newer_release(&second, &runtime, None));
        assert!(!newer_release(&runtime, &runtime, None));
        assert!(!newer_release(&first, &v("0.75.1"), Some(&second)));
        assert!(!newer_release(
            &first,
            &runtime,
            Some(&v("0.75.0-preview.1+rebuild"))
        ));
        assert!(!newer_release(&second, &v("0.74.0"), None));
    }

    #[test]
    fn stable_and_legacy_numeric_previews_never_reinstall_or_downgrade() {
        let current = Version::parse("0.5.10-preview.1").unwrap();
        assert!(newest_candidate(ORIGINAL, vec![release("v0.5.10", true)], &current).is_none());
        assert!(newest_candidate(
            ORIGINAL,
            vec![
                release("v0.5.9", false),
                release("v0.5.10-beta.2", true),
                release("v0.5.10", false)
            ],
            &Version::new(0, 5, 10)
        )
        .is_none());
    }

    #[test]
    fn skips_drafts_incomplete_uploads_and_foreign_assets() {
        let mut draft = release("v0.5.15", true);
        draft.draft = true;
        let mut incomplete = release("v0.5.14", true);
        incomplete.assets.pop();
        let mut empty = release("v0.5.13", true);
        empty.assets[0].size = 0;
        let mut uploading = release("v0.5.12", true);
        uploading.assets[1].state = "new".into();
        let mut foreign = release("v0.5.11", true);
        foreign.assets[0].browser_download_url = "https://example.com/latest.json".into();
        let candidate = newest_candidate(
            ORIGINAL,
            vec![
                draft,
                incomplete,
                empty,
                uploading,
                foreign,
                release("v0.5.10", true),
            ],
            &Version::new(0, 5, 9),
        )
        .unwrap();
        assert_eq!(candidate.version, Version::new(0, 5, 10));
    }

    #[test]
    fn transferred_release_accepts_an_original_manifest_only_for_the_same_asset() {
        let tag = "v0.5.10-preview.1";
        let floor = Version::new(0, 5, 9);
        let release = release_from(ORGANIZATION, tag, true);
        let candidate = newest_candidate(ORGANIZATION, vec![release], &floor).unwrap();
        let path = format!("{tag}/ClawScribe_0.5.10_x64-setup.exe");
        let old_url = format!("{}{path}", ORIGINAL.downloads);
        let new_url = format!("{}{path}", ORGANIZATION.downloads);
        let validate = |version: &str, url: &str, signature: &str| {
            validate_manifest(
                ORGANIZATION,
                Some(&candidate),
                version,
                url,
                signature,
                &json!({"platforms": {"windows-x86_64": {"url": url}}}),
            )
        };
        for url in [&old_url, &new_url] {
            assert_eq!(validate("0.5.10", url, "signed").unwrap().as_str(), new_url);
        }
        let wrong_tag = old_url.replace("preview.1", "preview.2");
        assert!(validate("0.5.10", &wrong_tag, "signed").is_err());
        assert!(validate("0.5.11", &old_url, "signed").is_err());
        assert!(validate("0.5.10", "https://example.com/setup.exe", "signed").is_err());
        assert!(validate("0.5.10", &old_url, " ").is_err());
    }

    #[test]
    fn stable_installer_links_only_move_to_the_organization() {
        let path = "v1.2.3/ClawScribe_1.2.3_x64-setup.exe";
        for (source, published, expected) in [
            (ORIGINAL, ORIGINAL, ORIGINAL),
            (ORGANIZATION, ORIGINAL, ORGANIZATION),
            (ORGANIZATION, ORGANIZATION, ORGANIZATION),
            (ORIGINAL, ORGANIZATION, ORGANIZATION),
        ] {
            let url = format!("{}{path}", published.downloads);
            let raw = json!({"platforms": {"windows-x86_64": {"url": url}}});
            let resolved = validate_manifest(source, None, "1.2.3", &url, "signed", &raw).unwrap();
            assert_eq!(resolved.as_str(), format!("{}{path}", expected.downloads));
        }
    }

    #[test]
    fn stable_manifest_rejects_normalized_paths_and_mismatched_versions() {
        let path = "v1.2.3/ClawScribe_1.2.3_x64-setup.exe";
        let url = format!("{}{path}", ORIGINAL.downloads);
        let validate = |version: &str, raw_url: &str| {
            validate_manifest(
                ORGANIZATION,
                None,
                version,
                &url,
                "signed",
                &json!({"url": raw_url}),
            )
        };
        assert!(validate("1.2.3", &url).is_ok());
        assert!(validate("1.2.4", &url).is_err());
        let traversal = format!("{}extra/%2e%2e/{path}", ORIGINAL.downloads);
        assert!(validate("1.2.3", &traversal).is_err());
    }

    #[test]
    fn feed_requires_both_assets_at_the_exact_source_and_tag() {
        let floor = Version::new(1, 0, 0);
        let tag = "v1.2.3";
        let mut mixed = release_from(ORGANIZATION, tag, true);
        mixed.assets[0].browser_download_url = format!("{}{tag}/latest.json", ORIGINAL.downloads);
        let mut traversal = release_from(ORGANIZATION, tag, true);
        traversal.assets[0].browser_download_url =
            format!("{}{tag}/../{tag}/latest.json", ORGANIZATION.downloads);
        assert!(newest_candidate(ORGANIZATION, vec![mixed, traversal], &floor).is_none());
    }

    #[test]
    fn rejects_invalid_tags_and_path_components() {
        for tag in [
            "nightly",
            "v0.5",
            "v0.5.10/other",
            "v0.5.10?query=1",
            "v0.5.10#fragment",
        ] {
            assert!(runtime_version(tag).is_none());
        }
    }

    #[tokio::test]
    #[ignore = "Reads the public GitHub release feed and updater manifest"]
    async fn public_preview_feed_and_manifest_are_compatible() {
        let (source, candidate) = preview_candidate(&Version::new(0, 0, 0))
            .await
            .unwrap()
            .expect("A published Windows release must be discoverable");
        let raw: serde_json::Value = reqwest::Client::builder()
            .timeout(Duration::from_secs(25))
            .https_only(true)
            .build()
            .unwrap()
            .get(format!("{}{}/latest.json", source.downloads, candidate.tag))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        let manifest: tauri_plugin_updater::RemoteRelease =
            serde_json::from_value(raw.clone()).unwrap();
        validate_manifest(
            source,
            Some(&candidate),
            &manifest.version.to_string(),
            manifest.download_url("windows-x86_64").unwrap().as_str(),
            manifest.signature("windows-x86_64").unwrap(),
            &raw,
        )
        .unwrap();
    }
}
