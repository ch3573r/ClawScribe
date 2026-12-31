use crate::local_path::{comparable_text, is_link, is_local_path_text, require_unlinked_directory};
use sha2::{Digest, Sha256, Sha512};
use std::{
    fs::File,
    io::{Read, Write},
    path::{Path, PathBuf},
    time::Duration,
};

/// Only pinned native releases. No command, URL or destination comes from the webview.
#[derive(Clone, Copy)]
pub(crate) struct Tool {
    version: &'static str,
    legacy: bool,
    name: &'static str,
    url: &'static str,
    bytes: u64,
    digest: &'static str,
}

// downloads.claude.ai/claude-code-releases/2.1.352/manifest.json
const PREVIOUS_CLAUDE: Tool = Tool {
    version: "2.1.352",
    legacy: true,
    name: "claude.exe",
    url: "https://downloads.claude.ai/claude-code-releases/2.1.352/win32-x64/claude.exe",
    bytes: 321807008,
    digest: "4302cbd6697cfa9e0d91c268092968c0b1b0b4e4a3865000d87e0d8c8381a7e7",
};
// Google Antigravity CLI windows_amd64 release manifest.
const PREVIOUS_AGY: Tool = Tool {
    version: "1.6.5",
    legacy: true,
    name: "agy.exe",
    url: "https://storage.googleapis.com/antigravity-public/antigravity-cli/1.6.5-6320729260687360/windows-x64/cli_windows_x64.exe",
    bytes: 334714944,
    digest: "4d119ea447aa8a49693c73126df61e3b33bd99b55c0535f745818f50e9e956ea3e2d9e2f730e9194c25a78892401715ba82d3c52bf13b13f9a0a341fc67e7eb3",
};

pub(crate) const CLAUDE: Tool = Tool {
    name: "claude.exe",
    version: "2.1.358",
    legacy: false,
    url: "https://downloads.claude.ai/claude-code-releases/2.1.358/win32-x64/claude.exe",
    bytes: 328540832,
    digest: "3aa9da6362ba934b2fd096415918aab8281aa8c9d0fd03341477de9fbfaf5454",
};
pub(crate) const AGY: Tool = Tool {
    name: "agy.exe",
    version: "1.6.6",
    legacy: false,
    url: "https://storage.googleapis.com/antigravity-public/antigravity-cli/1.6.6-5246849309868032/windows-x64/cli_windows_x64.exe",
    bytes: 335930880,
    digest: "d523075eb4d32d77123586ede7f22d1d806977f969ce946b13233463a182ac24a8530e1c5e320192fb5db1845870a292454eca1788b095656fd32d7af5026f1b",
};

#[cfg(windows)]
pub(crate) fn same_file(a: &File, b: &File) -> bool {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::{Foundation::HANDLE, Storage::FileSystem::*};
    fn id(file: &File) -> Option<(u32, u32, u32)> {
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        // SAFETY: the File owns the live handle and info is writable.
        unsafe { GetFileInformationByHandle(HANDLE(file.as_raw_handle() as isize), &mut info) }
            .ok()?;
        Some((
            info.dwVolumeSerialNumber,
            info.nFileIndexHigh,
            info.nFileIndexLow,
        ))
    }
    id(a).is_some_and(|x| Some(x) == id(b))
}

/// Folders directly below a ClawScribe-owned root that are named like a
/// release. Bounded, and links are left out. False when the list is incomplete.
pub(super) fn version_folders(root: &Path) -> (Vec<PathBuf>, bool) {
    const MAX_ENTRIES: usize = 256;
    let mut folders = Vec::new();
    if require_unlinked_directory(root).is_err() {
        return (folders, false);
    }
    let Ok(entries) = std::fs::read_dir(root) else {
        return (folders, false);
    };
    let mut complete = true;
    for (index, entry) in entries.enumerate() {
        if index >= MAX_ENTRIES {
            return (folders, false);
        }
        let Ok(entry) = entry else {
            complete = false;
            continue;
        };
        let path = entry.path();
        if entry
            .file_name()
            .to_str()
            .is_some_and(|name| semver::Version::parse(name).is_ok())
            && path
                .symlink_metadata()
                .is_ok_and(|meta| meta.is_dir() && !is_link(&meta))
        {
            folders.push(path);
        }
    }
    (folders, complete)
}

fn local_base() -> Option<PathBuf> {
    if !cfg!(all(windows, target_arch = "x86_64")) {
        return None;
    }
    dirs::data_local_dir().filter(|base| base.to_str().is_some_and(is_local_path_text))
}

impl Tool {
    pub(crate) fn path(&self) -> Option<PathBuf> {
        Some(self.path_in(&local_base()?))
    }

    fn path_in(&self, base: &Path) -> PathBuf {
        let tools = base.join("ClawScribe/tools");
        if self.legacy {
            tools.join(self.name)
        } else {
            tools.join(self.version).join(self.name)
        }
    }

    fn previous(&self) -> Tool {
        match self.name {
            "claude.exe" => PREVIOUS_CLAUDE,
            "agy.exe" => PREVIOUS_AGY,
            _ => unreachable!(),
        }
    }

    pub(super) fn is_managed(&self, path: &Path) -> bool {
        local_base().is_some_and(|base| self.is_managed_in(&base, path))
    }

    // A previous Program path or PATH entry may select a superseded copy.
    // Recognize its layout even when Windows returns a verbatim path, then
    // use normal managed discovery so only a verified release can run.
    fn is_managed_in(&self, base: &Path, path: &Path) -> bool {
        let tools = base.join("ClawScribe/tools");
        let path = comparable_text(&path.to_string_lossy());
        let matches_layout = |root: &Path| {
            let root = comparable_text(&root.to_string_lossy());
            let Some(relative) = path.strip_prefix(&root).and_then(|p| p.strip_prefix('/')) else {
                return false;
            };
            relative == self.name
                || relative.split_once('/').is_some_and(|(version, name)| {
                    name == self.name && semver::Version::parse(version).is_ok()
                })
        };
        // Windows expands 8.3 names when discovery canonicalizes the program.
        // Compare both spellings of our own root without probing the candidate.
        matches_layout(&tools)
            || (cfg!(windows)
                && require_unlinked_directory(&tools).is_ok()
                && tools.canonicalize().is_ok_and(|root| matches_layout(&root)))
    }

    pub(super) fn resolve(&self, candidate: Option<PathBuf>) -> Option<PathBuf> {
        candidate
            .filter(|path| !self.is_managed(path))
            .or_else(|| self.installed())
    }

    /// Every copy ClawScribe may have installed: the unversioned file of early
    /// releases and one per version folder, whatever the current pins are.
    /// Copies without a pin are reported and never run.
    fn copies_in(&self, base: &Path) -> (Vec<(PathBuf, std::fs::Metadata)>, bool) {
        let tools = base.join("ClawScribe/tools");
        if require_unlinked_directory(&tools).is_err() {
            return (Vec::new(), false);
        }
        let (folders, complete) = version_folders(&tools);
        let copies = std::iter::once(tools)
            .chain(folders)
            .filter_map(|folder| {
                let path = folder.join(self.name);
                let meta = path.symlink_metadata().ok()?;
                Some((path, meta))
            })
            .collect();
        (copies, complete)
    }

    /// `external` finds the program that takes precedence over managed copies.
    /// An error means that the program in use cannot be established.
    fn maintenance_in(
        &self,
        base: &Path,
        provider: &'static str,
        quick: bool,
        external: impl FnOnce() -> Result<Option<PathBuf>, String>,
    ) -> Option<Maintenance> {
        let (mut copies, complete) = self.copies_in(base);
        let installed = [*self, self.previous()]
            .iter()
            .find(|t| {
                let path = t.path_in(base);
                if quick {
                    path.parent()
                        .is_some_and(|d| require_unlinked_directory(d).is_ok())
                        && path
                            .symlink_metadata()
                            .is_ok_and(|m| m.is_file() && !is_link(&m) && m.len() == t.bytes)
                } else {
                    t.verify_at(path).is_some()
                }
            })
            .map(|t| t.version.to_string());
        let exists = !copies.is_empty();
        if !exists && installed.is_none() {
            return None;
        }
        copies.retain(|(_, meta)| meta.is_file() && !is_link(meta));
        let bytes = complete.then(|| {
            copies
                .iter()
                .fold(0u64, |total, (_, meta)| total.saturating_add(meta.len()))
        });
        let active = match external() {
            Ok(Some(path)) if !self.is_managed_in(base, &path) => ActiveSource::External,
            Ok(_) if installed.is_some() => ActiveSource::Managed,
            Err(error)
                if error == super::antigravity_provider::INVALID_PROGRAM
                    || error == super::claude_code_provider::INVALID_PROGRAM =>
            {
                ActiveSource::InvalidPath
            }
            _ => ActiveSource::Unknown,
        };
        Maintenance::new(provider, self.version, installed, exists, active, bytes)
    }

    fn verified(&self) -> Option<PathBuf> {
        self.verify_at(self.path()?)
    }

    pub(crate) fn installed(&self) -> Option<PathBuf> {
        self.verified().or_else(|| self.previous().verified())
    }

    fn verify_at(&self, path: PathBuf) -> Option<PathBuf> {
        require_unlinked_directory(path.parent()?).ok()?;
        let meta = path.symlink_metadata().ok()?;
        if !meta.is_file() || is_link(&meta) || meta.len() != self.bytes {
            return None;
        }
        let mut options = File::options();
        options.read(true);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            options.share_mode(1);
        }
        let mut file = options.open(&path).ok()?;
        // Keep only verified managed files open. Recheck if the path is replaced.
        static LOCKED: std::sync::Mutex<Vec<(&str, File)>> = std::sync::Mutex::new(Vec::new());
        let mut cache = LOCKED.lock().ok()?;
        #[cfg(windows)]
        if cache
            .iter()
            .any(|(digest, f)| *digest == self.digest && same_file(f, &file))
        {
            return Some(path);
        }
        let actual = if self.digest.len() == 64 {
            let mut sha = Sha256::new();
            std::io::copy(&mut file, &mut sha).ok()?;
            format!("{:x}", sha.finalize())
        } else {
            let mut sha = Sha512::new();
            std::io::copy(&mut file, &mut sha).ok()?;
            format!("{:x}", sha.finalize())
        };
        if actual != self.digest {
            return None;
        }
        cache.retain(|(digest, _)| *digest != self.digest);
        cache.push((self.digest, file));
        Some(path)
    }

    fn install(&self) -> Result<(), String> {
        let path = self
            .path()
            .ok_or("Installation requires Windows x64 and a local profile.")?;
        if self.verified().is_some() {
            return Ok(());
        }
        let folder = path.parent().ok_or("Missing tools directory.")?;
        let tools = folder.parent().ok_or("Missing tools directory.")?;
        let base = tools
            .parent()
            .and_then(Path::parent)
            .ok_or("Missing local profile.")?;
        require_unlinked_directory(base)?;
        for dir in [tools.parent().unwrap(), tools, folder] {
            if !dir
                .try_exists()
                .map_err(|_| "Cannot open the tools folder.")?
            {
                std::fs::create_dir(dir).map_err(|_| "Cannot create the tools folder.")?;
            }
            require_unlinked_directory(dir)?;
        }
        let response = reqwest::blocking::Client::builder()
            .https_only(true)
            .connect_timeout(Duration::from_secs(20))
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(600))
            .build()
            .map_err(|_| "Cannot prepare the download.")?
            .get(self.url)
            .send()
            .map_err(|_| "Download failed. Check your connection and try again.")?;
        if !response.status().is_success() {
            return Err("The provider download is unavailable. Try again later.".into());
        }
        self.save(response, &path)
    }

    fn save(&self, mut source: impl Read, path: &Path) -> Result<(), String> {
        let mut file =
            tempfile::NamedTempFile::new_in(path.parent().ok_or("Missing tools directory.")?)
                .map_err(|_| "Cannot create the temporary download.")?;
        let mut size = 0u64;
        let mut sha256 = Sha256::new();
        let mut sha512 = Sha512::new();
        let mut buffer = [0; 65536];
        loop {
            let count = source
                .read(&mut buffer)
                .map_err(|_| "The download was interrupted.")?;
            if count == 0 {
                break;
            }
            size += count as u64;
            if size > self.bytes {
                return Err("Unexpected download size.".into());
            }
            let data = &buffer[..count];
            if self.digest.len() == 64 {
                sha256.update(data);
            } else {
                sha512.update(data);
            }
            file.write_all(data)
                .map_err(|_| "Cannot save the download. Check free disk space.")?;
        }
        let digest = if self.digest.len() == 64 {
            format!("{:x}", sha256.finalize())
        } else {
            format!("{:x}", sha512.finalize())
        };
        if size != self.bytes || digest != self.digest {
            return Err("The download failed verification. Nothing was installed.".into());
        }
        file.as_file()
            .sync_all()
            .map_err(|_| "Cannot finish saving the download.")?;
        file.persist(path)
            .map_err(|_| "Close the managed command-line tool and try again.")?;
        Ok(())
    }
}

/// The copy the provider would run next, by its real precedence.
#[derive(serde::Serialize, Debug, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(crate) enum ActiveSource {
    Managed,
    External,
    InvalidPath,
    Unknown,
}

#[derive(serde::Serialize, Debug)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Maintenance {
    provider: &'static str,
    target_version: &'static str,
    installed_version: Option<String>,
    active_source: ActiveSource,
    /// Disk space of all managed copies. Left out when it cannot be established.
    #[serde(skip_serializing_if = "Option::is_none")]
    managed_bytes: Option<u64>,
}

impl Maintenance {
    pub(crate) fn new(
        provider: &'static str,
        target_version: &'static str,
        installed_version: Option<String>,
        exists: bool,
        active_source: ActiveSource,
        managed_bytes: Option<u64>,
    ) -> Option<Self> {
        (exists || installed_version.is_some()).then_some(Self {
            provider,
            target_version,
            installed_version,
            active_source,
            managed_bytes,
        })
    }
}

// Offline inventory only. Never run a CLI, probe accounts or use the network.
// `quick` runs at startup and reads file metadata without hashing. PATH is only
// inspected for providers with a managed copy.
#[tauri::command]
pub(crate) async fn managed_provider_versions<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    quick: bool,
) -> Result<Vec<Maintenance>, String> {
    use tauri::Manager;
    if !cfg!(all(windows, target_arch = "x86_64")) {
        return Ok(vec![]);
    }
    let data = app.path().app_local_data_dir().ok();
    tokio::task::spawn_blocking(move || {
        let base = local_base();
        [
            data.as_deref()
                .and_then(|path| super::codex_provider::runtime::maintenance(path, quick)),
            base.as_deref().and_then(|base| {
                CLAUDE.maintenance_in(base, "claude", quick, || {
                    super::claude_code_provider::external_program(&app)
                })
            }),
            base.as_deref().and_then(|base| {
                AGY.maintenance_in(base, "antigravity", quick, || {
                    super::antigravity_provider::external_program(&app)
                })
            }),
        ]
        .into_iter()
        .flatten()
        .collect()
    })
    .await
    .map_err(|_| "Could not check provider versions.".into())
}

/// Quote the resolved executable for the external provider's sign-in command.
pub(super) fn powershell_program(program: &Path) -> String {
    let program = crate::database::meeting_files::plain_path(program);
    let mut path = String::new();
    for ch in program.to_string_lossy().chars() {
        path.push(ch);
        // PowerShell also ends a single-quoted string at typographic quotes.
        if matches!(ch, '\'' | '\u{2018}'..='\u{201b}') {
            path.push(ch);
        }
    }
    format!("& '{path}'")
}

fn select_tool(provider: &str) -> Result<Tool, String> {
    match provider {
        "claude" => Ok(CLAUDE),
        "antigravity" => Ok(AGY),
        _ => Err("Unsupported provider.".into()),
    }
}

// Sign-in stays in the vendor's console. No command line, program path, token
// or callback URL crosses the webview boundary.
#[tauri::command]
pub async fn sign_in_managed_cli(provider: String) -> Result<(), String> {
    let tool = select_tool(&provider)?;
    static CLAUDE_LOGIN: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    static AGY_LOGIN: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let claude = provider == "claude";
    let lock = if claude { &CLAUDE_LOGIN } else { &AGY_LOGIN };
    let guard = lock
        .try_lock()
        .map_err(|_| "A sign-in window is already open.")?;
    let (mut child, scratch) = tokio::task::spawn_blocking(move || {
        let exe = tool
            .installed()
            .ok_or("Check the managed installation and try again.")?;
        let prefix = if claude {
            super::cli_scratch::CLAUDE_CODE_PREFIX
        } else {
            super::cli_scratch::ANTIGRAVITY_PREFIX
        };
        let scratch =
            super::cli_scratch::create(prefix).map_err(|_| "Could not prepare sign-in.")?;
        let mut command = login_command(claude, &exe, scratch.path())?;
        let child = command
            .spawn()
            .map_err(|_| "Could not open the sign-in window.")?;
        Ok::<_, String>((child, scratch))
    })
    .await
    .map_err(|_| "Could not start sign-in.")??;
    let _guard = guard;
    let _scratch = scratch;
    match tokio::time::timeout(Duration::from_secs(600), child.wait()).await {
        Ok(Ok(status)) if status.success() => Ok(()),
        Ok(_) => Err("Sign-in did not finish. Check again or retry.".into()),
        Err(_) => {
            let _ = child.kill().await;
            Err("Sign-in timed out. Try again.".into())
        }
    }
}

fn login_command(
    claude: bool,
    exe: &Path,
    scratch: &Path,
) -> Result<tokio::process::Command, String> {
    let mut command = tokio::process::Command::new(exe);
    command.kill_on_drop(true);
    if claude {
        command.current_dir(scratch).env_clear();
        for key in [
            "SystemRoot",
            "WINDIR",
            "SystemDrive",
            "USERPROFILE",
            "HOME",
            "APPDATA",
            "LOCALAPPDATA",
            "ProgramData",
            "TEMP",
            "TMP",
            "PATH",
            "PATHEXT",
            "COMSPEC",
            "HTTPS_PROXY",
            "HTTP_PROXY",
            "NO_PROXY",
            "ALL_PROXY",
            "SSL_CERT_DIR",
            "SSL_CERT_FILE",
            "NODE_EXTRA_CA_CERTS",
            "CLAUDE_CONFIG_DIR",
        ] {
            if let Some(value) = std::env::var_os(key) {
                command.env(key, value);
            }
        }
        command
            .args(["auth", "login"])
            .env("DISABLE_AUTOUPDATER", "1");
    } else {
        super::antigravity_provider::prepare_session(&mut command, scratch)?;
        command.arg("login");
    }
    #[cfg(windows)]
    command.creation_flags(0x00000010); // CREATE_NEW_CONSOLE
    Ok(command)
}

#[tauri::command]
pub async fn install_provider_cli(provider: String) -> Result<(), String> {
    static INSTALL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let tool = select_tool(&provider)?;
    let guard = INSTALL
        .try_lock()
        .map_err(|_| "Another installation is running.")?;
    tokio::task::spawn_blocking(move || {
        let _guard = guard;
        tool.install()
    })
    .await
    .map_err(|_| "Could not install this provider.")?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn login_uses_only_fixed_vendor_commands_and_isolates_antigravity() {
        let dir = tempfile::tempdir().unwrap();
        for (claude, name, args) in [
            (true, "claude.exe", vec!["auth", "login"]),
            (false, "agy.exe", vec!["login"]),
        ] {
            let cmd = login_command(claude, Path::new(name), dir.path()).unwrap();
            let cmd = cmd.as_std();
            assert_eq!(cmd.get_program(), name);
            assert_eq!(cmd.get_args().collect::<Vec<_>>(), args);
            let env: std::collections::HashMap<_, _> = cmd
                .get_envs()
                .filter_map(|(k, v)| v.map(|v| (k.to_string_lossy().to_string(), v)))
                .collect();
            assert!(!env.contains_key("ANTHROPIC_API_KEY"));
            if claude {
                assert_eq!(env["DISABLE_AUTOUPDATER"], "1");
            } else {
                assert_eq!(Path::new(env["USERPROFILE"]), dir.path().join("home"));
                assert_eq!(env["AGY_CLI_DISABLE_AUTO_UPDATE"], "true");
            }
        }
    }

    #[test]
    fn download_pins_and_upgrade_paths_are_consistent() {
        assert_eq!(CLAUDE.digest.len(), 64);
        assert_eq!(AGY.digest.len(), 128);
        assert!(select_tool("codex").is_err());
        assert!(select_tool("custom").is_err());
        for tool in [CLAUDE, AGY] {
            let old = tool.previous();
            assert!(
                semver::Version::parse(tool.version).unwrap()
                    > semver::Version::parse(old.version).unwrap()
            );
            assert!(tool.url.contains(tool.version));
            let root = Path::new("fixture");
            assert_eq!(
                old.path_in(root),
                root.join("ClawScribe/tools").join(tool.name)
            );
            assert_ne!(tool.path_in(root), old.path_in(root));
        }
    }

    fn entry(
        tool: Tool,
        base: &Path,
        quick: bool,
        external: Result<Option<PathBuf>, String>,
    ) -> Option<serde_json::Value> {
        tool.maintenance_in(base, "claude", quick, || external)
            .map(|entry| serde_json::to_value(entry).unwrap())
    }

    fn put(path: &Path, content: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    }

    #[test]
    fn copies_from_skipped_releases_are_offered_for_repair_after_any_pin_change() {
        for tool in [CLAUDE, AGY] {
            // The unversioned file must be found by layout, not through a pin.
            for folder in ["", "0.0.1"] {
                let dir = tempfile::tempdir().unwrap();
                let tools = dir.path().join("ClawScribe/tools");
                std::fs::create_dir_all(tools.join("1.0.0")).unwrap();
                put(&tools.join("not-a-version").join(tool.name), "other");
                assert!(entry(tool, dir.path(), true, Ok(None)).is_none());
                let path = tools.join(folder).join(tool.name);
                put(&path, "obsolete");
                let configured = path.canonicalize().unwrap();
                assert!(tool.is_managed_in(dir.path(), &configured));
                for quick in [true, false] {
                    let found =
                        entry(tool, dir.path(), quick, Ok(Some(configured.clone()))).unwrap();
                    assert!(found["installedVersion"].is_null());
                    assert_eq!(found["targetVersion"], tool.version);
                    // It is never run, so no copy is in use.
                    assert_eq!(found["activeSource"], "unknown");
                    assert_eq!(found["managedBytes"], 8);
                }
            }
        }
    }

    #[test]
    fn active_source_follows_the_program_that_takes_precedence() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        let tool = Tool {
            bytes: 3,
            digest: "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
            ..CLAUDE
        };
        let current = tool.path_in(base);
        let outside = base.join("outside/claude.exe");
        put(&current, "abc");
        put(&outside, "abc");
        for quick in [true, false] {
            let active =
                |external| entry(tool, base, quick, external).unwrap()["activeSource"].clone();
            assert_eq!(active(Ok(None)), "managed");
            assert_eq!(active(Ok(Some(outside.clone()))), "external");
            assert_eq!(active(Err("unreadable".into())), "unknown");
            assert_eq!(
                active(Err(
                    crate::summary::claude_code_provider::INVALID_PROGRAM.into()
                )),
                "invalidPath"
            );
            // A saved path arrives in its canonical spelling.
            assert_eq!(active(Ok(Some(current.canonicalize().unwrap()))), "managed");
        }
        // Without a verified copy an external program is still the one in use.
        let damaged = Tool { bytes: 4, ..tool };
        let found = entry(damaged, base, true, Ok(Some(outside))).unwrap();
        assert!(found["installedVersion"].is_null());
        assert_eq!(found["activeSource"], "external");
    }

    #[test]
    #[ignore = "requires downloaded provider fixtures; no CLI is launched"]
    fn verify_release_cli_fixtures_native_executables() {
        let dir = PathBuf::from(std::env::var_os("CLAWSCRIBE_CLI_FIXTURES").unwrap());
        for tool in [CLAUDE, AGY] {
            let path = dir.join(tool.name);
            assert_eq!(tool.verify_at(path.clone()), Some(path));
        }
    }

    #[test]
    fn only_a_complete_verified_download_can_replace_a_tool() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tool.exe");
        for digest in ["ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
            "ddaf35a193617abacc417349ae20413112e6fa4e89a97ea20a9eeee64b55d39a2192992a274fc1a836ba3c23a3feebbd454d4423643ce80e2a9ac94fa54ca49f"] {
            let tool = Tool {bytes:3, digest, ..CLAUDE};
            std::fs::write(&path, "original").unwrap();
            for data in ["", "ab", "bad", "abcd"] {
                assert!(tool.save(data.as_bytes(), &path).is_err());
                assert_eq!(std::fs::read(&path).unwrap(), b"original");
            }
            tool.save("abc".as_bytes(), &path).unwrap();
            assert_eq!(std::fs::read(&path).unwrap(), b"abc");
            assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
        }
    }
}
