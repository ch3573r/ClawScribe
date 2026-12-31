//! The only production route from a Codex installation to a process.
//! Discovery is offline. Never invoke a shell, a package manager or a PATH shim.
use super::{
    CODEX_APP_SERVER_MISSING, CODEX_RUNTIME_SHA256, CODEX_RUNTIME_SOURCE_URL, CODEX_RUNTIME_TARGET,
    CODEX_RUNTIME_VERSION,
};
use crate::local_path::{
    is_link, is_local_canonical, is_local_path_text, require_unlinked_directory,
};
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::{self, Read, Seek, Write};
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

const SOURCE_SHA256: &str = "a268036769577a16341c3adfa83671ad659d18e955f8293ef803ef8ada7774ed";
const MAX_DOWNLOAD: u64 = 220 * 1024 * 1024;
const MAX_EXPANDED: u64 = 600 * 1024 * 1024;
const UNSUPPORTED: &str = "The Codex runtime requires Windows x64.";
const INVALID_PACKAGE: &str = "The Codex package failed verification. Try installing again.";
const STORAGE_ERROR: &str = "Could not save Codex. Check local disk space and folder permissions.";
const DOWNLOAD_ERROR: &str =
    "Could not download Codex from npm. Check your connection and try again.";

// Relative to vendor/<target> in the source-pinned npm tarball. Voice is unused.
struct Pin {
    path: &'static str,
    size: u64,
    sha256: &'static str,
}

const FILES: &[Pin] = &[
    Pin {
        path: "bin/codex.exe",
        size: 412_357_936,
        sha256: CODEX_RUNTIME_SHA256,
    },
    Pin {
        path: "bin/codex-code-mode-host.exe",
        size: 68_006_704,
        sha256: "117cfe4509a3f0510c40962d47e8032203caf97e3406a9d516306e92118e8936",
    },
    Pin {
        path: "codex-resources/codex-command-runner.exe",
        size: 2_296_624,
        sha256: "5433b855171d9ee40a76636640fb85a8f036617b63326abfee1a0ad0278a8039",
    },
    Pin {
        path: "codex-resources/codex-windows-sandbox-setup.exe",
        size: 8_790_320,
        sha256: "21a047337c2225f5918a37814502984e69df983a3882f740da3787b9a381ca5d",
    },
    Pin {
        path: "codex-path/rg.exe",
        size: 4_074_496,
        sha256: "a140ac0ec5346e6aa59e13bdb09f001237632bafcede54c13b885e08efcecf64",
    },
    Pin {
        path: "codex-package.json",
        size: 206,
        sha256: "a43612822644c6a5cad5b18f870bea80be50bc0033eb1e8046ccf4f072d54884",
    },
];

const PREVIOUS_VERSION: &str = "0.169.0";
const PREVIOUS_FILES: &[Pin] = &[
    Pin {
        path: "bin/codex.exe",
        size: 382_529_840,
        sha256: "ce1945eb440b5481ed1233ebaf32b7056ee7e4e452fa62ffe1cbfb26103cdee0",
    },
    Pin {
        path: "bin/codex-code-mode-host.exe",
        size: 80_460_592,
        sha256: "a8da671dfabef13a370e0a06864586f52932b477f462afa3f0c51ae30d9207a2",
    },
    Pin {
        path: "codex-resources/codex-command-runner.exe",
        size: 8_932_144,
        sha256: "dbb8ac49c4b36d2de9977710b3400523f2336b7b326bcab7602108e88e0a69b0",
    },
    Pin {
        path: "codex-resources/codex-windows-sandbox-setup.exe",
        size: 19_557_168,
        sha256: "885a1eda0640970c5aa03be7f3c540dc6f406915f7df2e7fee4b6a5e0fe30765",
    },
    Pin {
        path: "codex-path/rg.exe",
        size: 4_218_880,
        sha256: "14231169855ec5205cf5a1b6f1db358ff4aed4247c86b69ce8aae647c77f6680",
    },
    Pin {
        path: "codex-package.json",
        size: 206,
        sha256: "30cea19ae5a74454ee5443c0bbfc6cc1f2c7626961b93d68a70452c7ddfded5d",
    },
];

// Newest first. The order also decides which verified copy runs.
const RELEASES: [(&str, &[Pin]); 2] = [
    (CODEX_RUNTIME_VERSION, FILES),
    (PREVIOUS_VERSION, PREVIOUS_FILES),
];

#[derive(Debug, Clone)]
pub(super) enum Source {
    Installed(Option<PathBuf>),
    #[cfg(test)]
    Fixture(PathBuf),
}

pub(super) struct Verified {
    pub binary: PathBuf,
    pub kind: &'static str,
    pub version: Option<String>,
    // Keep write/delete sharing disabled through process creation on Windows.
    _files: Vec<File>,
}

impl Source {
    pub async fn resolve(&self) -> Result<Verified, String> {
        let source = self.clone();
        tokio::task::spawn_blocking(move || match source {
            Self::Installed(local_data) => {
                if !cfg!(all(windows, target_arch = "x86_64")) {
                    return Err(UNSUPPORTED.to_string());
                }
                let managed = local_data.map(|dir| dir.join("codex-runtime"));
                resolve_installed(managed).ok_or_else(|| CODEX_APP_SERVER_MISSING.to_string())
            }
            #[cfg(test)]
            Self::Fixture(binary) => Ok(Verified {
                binary,
                kind: "local",
                version: None,
                _files: Vec::new(),
            }),
        })
        .await
        .map_err(|_| "Codex verification could not finish.")?
    }
}

fn local_path(path: &Path) -> bool {
    path.to_str().is_some_and(|text| {
        is_local_path_text(text)
            && !text.contains([';', '"'])
            && path.components().all(|part| match part {
                Component::ParentDir => false,
                Component::Normal(name) => {
                    let name = name.to_string_lossy();
                    !name.eq_ignore_ascii_case("WindowsApps")
                        && !name.ends_with(['.', ' '])
                        && !name.contains(':')
                }
                _ => true,
            })
    })
}

fn local_directory(path: &Path) -> bool {
    if !local_path(path) || require_unlinked_directory(path).is_err() {
        return false;
    }
    path.canonicalize().is_ok_and(|resolved| {
        is_local_canonical(&resolved)
            && local_path(&crate::database::meeting_files::plain_path(&resolved))
    })
}

fn target_dir(package: &Path) -> PathBuf {
    package.join("vendor").join(CODEX_RUNTIME_TARGET)
}

fn managed_root(local_data: &Path) -> PathBuf {
    local_data.join("codex-runtime").join(CODEX_RUNTIME_VERSION)
}

fn local_candidates() -> Vec<PathBuf> {
    let mut prefixes = Vec::new();
    if let Some(app_data) = dirs::data_dir() {
        prefixes.push(app_data.join("npm"));
    }
    if let Some(local) = dirs::data_local_dir() {
        prefixes.push(local.join("Programs/OpenAI/Codex"));
        prefixes.push(local.join("Programs/Codex"));
    }
    if let Some(program_files) = std::env::var_os("ProgramFiles") {
        prefixes.push(PathBuf::from(program_files).join("OpenAI/Codex"));
    }
    if let Some(home) = dirs::home_dir() {
        prefixes.push(home.join(".local/bin"));
    }
    if let Some(path) = std::env::var_os("PATH") {
        prefixes.extend(std::env::split_paths(&path));
    }
    candidate_roots(prefixes)
}

fn candidate_roots(prefixes: Vec<PathBuf>) -> Vec<PathBuf> {
    let mut result = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for prefix in prefixes {
        if !local_path(&prefix) || !seen.insert(super::codex_path_key(&prefix)) {
            continue;
        }
        // Native bin directory or an npm prefix containing only a script shim.
        if prefix
            .file_name()
            .is_some_and(|name| name.eq_ignore_ascii_case("bin"))
        {
            if let Some(root) = prefix.parent() {
                result.push(root.to_owned());
            }
        }
        result.push(prefix.clone());
        for suffix in [
            "",
            "node_modules/@openai/codex/node_modules/@openai/codex-win32-x64",
            "node_modules/@openai/codex-win32-x64",
            "node_modules/@openai/codex",
        ] {
            result.push(target_dir(&prefix.join(suffix)));
        }
    }
    result
}

fn resolve_installed(managed: Option<PathBuf>) -> Option<Verified> {
    if let Some(verified) = managed.and_then(|base| managed_installation(&base)) {
        return Some(verified);
    }
    #[cfg(windows)]
    for root in local_candidates() {
        for binary in [root.join("codex.exe"), root.join("bin/codex.exe")] {
            if let Some(file) = signed_cli(&binary) {
                let Ok(version) = package_version(&binary) else {
                    continue;
                };
                return Some(Verified {
                    binary,
                    kind: "local",
                    version,
                    _files: vec![file],
                });
            }
        }
    }
    None
}

// npm supplies a versioned layout. A standalone signed executable can lack
// that metadata. Authentication of the executable never depends on this file.
#[cfg(windows)]
fn package_version(binary: &Path) -> Result<Option<String>, ()> {
    let Some(bin) = binary.parent().filter(|dir| dir.ends_with("bin")) else {
        return Ok(None);
    };
    let Some(root) = bin.parent() else {
        return Ok(None);
    };
    let manifest = root.join("codex-package.json");
    if !manifest.try_exists().map_err(|_| ())? {
        return Ok(None);
    }
    let file = open_local_file(&manifest).ok_or(())?;
    let package: serde_json::Value = serde_json::from_reader(file.take(4096)).map_err(|_| ())?;
    let version = semver::Version::parse(package["version"].as_str().ok_or(())?).map_err(|_| ())?;
    if package["target"] != CODEX_RUNTIME_TARGET
        || version < semver::Version::parse("0.169.0").unwrap()
    {
        return Err(());
    }
    Ok(Some(version.to_string()))
}

fn managed_installation(base: &Path) -> Option<Verified> {
    RELEASES
        .into_iter()
        .find_map(|(version, pins)| resolve_managed(target_dir(&base.join(version)), pins, version))
}

pub(crate) fn maintenance(
    local_data: &Path,
    quick: bool,
) -> Option<crate::summary::cli_install::Maintenance> {
    inventory(&local_data.join("codex-runtime"), RELEASES, quick, || {
        resolve_installed(None).is_some()
    })
}

fn inventory(
    base: &Path,
    releases: [(&'static str, &'static [Pin]); 2],
    quick: bool,
    external: impl FnOnce() -> bool,
) -> Option<crate::summary::cli_install::Maintenance> {
    use crate::summary::cli_install::{ActiveSource, Maintenance};
    let (folders, complete) = managed_versions(base);
    // The automatic notice only compares file sizes. A manual review and every
    // execution still require all pinned files to verify.
    let installed = releases
        .into_iter()
        .find(|(version, pins)| {
            let root = target_dir(&base.join(version));
            if quick {
                sizes_match(&root, pins)
            } else {
                resolve_managed(root, pins, version).is_some()
            }
        })
        .map(|(version, _)| version.to_owned());
    if installed.is_none() && folders.is_empty() {
        return None;
    }
    // A verified managed copy runs first. Windows hashes an external CLI to
    // check its signature, so the startup check leaves that open.
    let active = if installed.is_some() {
        ActiveSource::Managed
    } else if !quick && external() {
        ActiveSource::External
    } else {
        ActiveSource::Unknown
    };
    let bytes = complete.then(|| folder_bytes(folders)).flatten();
    Maintenance::new(
        "codex",
        CODEX_RUNTIME_VERSION,
        installed,
        true,
        active,
        bytes,
    )
}

/// Every version folder ClawScribe created, including releases it no longer
/// knows. They are reported and never run. False when the list is incomplete.
fn managed_versions(base: &Path) -> (Vec<PathBuf>, bool) {
    if !local_directory(base) {
        return (Vec::new(), false);
    }
    crate::summary::cli_install::version_folders(base)
}

fn sizes_match(root: &Path, pins: &[Pin]) -> bool {
    pins.iter().all(|pin| {
        let path = root.join(pin.path);
        path.parent().is_some_and(local_directory)
            && path
                .symlink_metadata()
                .is_ok_and(|m| m.is_file() && !is_link(&m) && m.len() == pin.size)
    })
}

/// Links are not followed. A tree larger than any release has no known size.
fn folder_bytes(mut pending: Vec<PathBuf>) -> Option<u64> {
    const MAX_ENTRIES: usize = 4096;
    let (mut seen, mut total) = (0, 0u64);
    while let Some(folder) = pending.pop() {
        for entry in fs::read_dir(folder).ok()? {
            seen += 1;
            if seen > MAX_ENTRIES {
                return None;
            }
            let path = entry.ok()?.path();
            let meta = path.symlink_metadata().ok()?;
            if is_link(&meta) {
                continue;
            }
            if meta.is_dir() {
                pending.push(path);
            } else {
                total = total.saturating_add(meta.len());
            }
        }
    }
    Some(total)
}

/// Installing is only skipped for an external CLI while there is no managed
/// copy. Otherwise a repair of an obsolete copy would report success and
/// leave it in place.
fn external_is_enough(base: &Path, external: impl FnOnce() -> bool) -> bool {
    managed_versions(base).0.is_empty() && external()
}

fn resolve_managed(managed: PathBuf, pins: &[Pin], version: &str) -> Option<Verified> {
    // ClawScribe owns this versioned directory. Hold the verified files read-only
    // for the process lifetime, so repeat model and account checks skip ~500 MB.
    static CACHE: std::sync::Mutex<Option<Verified>> = std::sync::Mutex::new(None);
    let mut slot = CACHE.lock().ok()?;
    if let Some(cached) = slot
        .as_ref()
        .filter(|v| v.binary == managed.join(pins[0].path))
    {
        if let Some(handles) = reopen_locked(&managed, cached, pins) {
            return Some(Verified {
                binary: cached.binary.clone(),
                kind: cached.kind,
                version: cached.version.clone(),
                _files: handles,
            });
        }
    }
    let mut verified = discover(vec![], Some(managed.clone()), pins).or_else(|| {
        if slot
            .as_ref()
            .is_some_and(|v| v.binary == managed.join(pins[0].path))
        {
            *slot = None;
        }
        None
    })?;
    verified.version = Some(version.to_owned());
    *slot = Some(verified);
    let cached = slot.as_ref()?;
    Some(Verified {
        binary: cached.binary.clone(),
        kind: cached.kind,
        version: cached.version.clone(),
        _files: reopen_locked(&managed, cached, pins)?,
    })
}

fn reopen_locked(managed: &Path, cached: &Verified, pins: &[Pin]) -> Option<Vec<File>> {
    let mut handles = Vec::new();
    for (pin, original) in pins.iter().zip(&cached._files) {
        let reopened = open_local_file(&managed.join(pin.path))?;
        #[cfg(windows)]
        if !crate::summary::cli_install::same_file(original, &reopened) {
            return None;
        }
        handles.push(reopened);
    }
    Some(handles)
}

fn open_local_file(path: &Path) -> Option<File> {
    if !local_path(path) || !local_directory(path.parent()?) {
        return None;
    }
    let meta = path.symlink_metadata().ok()?;
    if is_link(&meta) || !meta.is_file() {
        return None;
    }
    let mut options = File::options();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.share_mode(1);
    }
    options.open(path).ok()
}

#[cfg(windows)]
fn signed_cli(path: &Path) -> Option<File> {
    use std::os::windows::{ffi::OsStrExt, io::AsRawHandle};
    use windows::{
        core::PCWSTR,
        Win32::{
            Foundation::{HANDLE, HWND},
            Security::{Cryptography::*, WinTrust::*},
        },
    };
    let file = open_local_file(path)?;
    for sibling in fs::read_dir(path.parent()?).ok()? {
        if sibling
            .ok()?
            .path()
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("dll"))
        {
            return None;
        }
    }
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut info = WINTRUST_FILE_INFO {
        cbStruct: size_of::<WINTRUST_FILE_INFO>() as u32,
        pcwszFilePath: PCWSTR(wide.as_ptr()),
        hFile: HANDLE(file.as_raw_handle() as isize),
        ..Default::default()
    };
    let mut action = WINTRUST_ACTION_GENERIC_VERIFY_V2;
    let mut data = WINTRUST_DATA {
        cbStruct: size_of::<WINTRUST_DATA>() as u32,
        dwUIChoice: WTD_UI_NONE,
        dwUnionChoice: WTD_CHOICE_FILE,
        Anonymous: WINTRUST_DATA_0 { pFile: &mut info },
        dwStateAction: WTD_STATEACTION_VERIFY,
        dwProvFlags: WTD_CACHE_ONLY_URL_RETRIEVAL,
        ..Default::default()
    };
    // SAFETY: file, wide and info outlive the verification. Read only the
    // verified leaf signer, while the trust state is live, then always close it.
    let valid = unsafe {
        let state = std::ptr::addr_of_mut!(data).cast();
        let ok = WinVerifyTrust(HWND::default(), &mut action, state) == 0;
        let publisher = || -> Option<String> {
            let prov = WTHelperProvDataFromStateData(data.hWVTStateData).as_mut()?;
            let signer = WTHelperGetProvSignerFromChain(prov, 0, false, 0).as_mut()?;
            let cert = WTHelperGetProvCertFromChain(signer, 0)
                .as_ref()?
                .pCert
                .as_ref()?;
            let mut name = [0u16; 128];
            let n = CertGetNameStringW(
                cert,
                CERT_NAME_ATTR_TYPE,
                0,
                Some(szOID_ORGANIZATION_NAME.as_ptr().cast()),
                Some(&mut name),
            );
            String::from_utf16(name.get(..n.checked_sub(1)? as usize)?).ok()
        };
        let approved = ok && publisher().as_deref() == Some("OpenAI OpCo, LLC");
        data.dwStateAction = WTD_STATEACTION_CLOSE;
        WinVerifyTrust(
            HWND::default(),
            &mut action,
            std::ptr::addr_of_mut!(data).cast(),
        );
        approved
    };
    valid.then_some(file)
}

#[cfg(windows)]
#[test]
#[ignore = "requires an installed, signed local Codex CLI"]
fn detect_real_local_cli_without_launching_it() {
    assert_eq!(resolve_installed(None).unwrap().kind, "local");
}

fn discover(local: Vec<PathBuf>, managed: Option<PathBuf>, pins: &[Pin]) -> Option<Verified> {
    let managed_key = managed.as_deref().map(super::codex_path_key);
    let mut seen = std::collections::HashSet::new();
    for candidate in local.into_iter().chain(managed) {
        let key = super::codex_path_key(&candidate);
        let kind = if managed_key.as_ref() == Some(&key) {
            "managed"
        } else {
            "local"
        };
        if !seen.insert(key) {
            continue;
        }
        if let Some(files) = verify(&candidate, pins) {
            return Some(Verified {
                binary: candidate.join(pins[0].path),
                kind,
                version: Some(CODEX_RUNTIME_VERSION.to_string()),
                _files: files,
            });
        }
    }
    None
}

fn verify(root: &Path, pins: &[Pin]) -> Option<Vec<File>> {
    if !local_directory(root) {
        return None;
    }
    // Never launch beside extra DLLs or expose unverified helpers on the child PATH.
    for dir in ["bin", "codex-path", "codex-resources"] {
        let folder = root.join(dir);
        if !local_directory(&folder) {
            return None;
        }
        for item in fs::read_dir(folder).ok()? {
            let item = item.ok()?;
            let relative = Path::new(dir).join(item.file_name());
            if !pins.iter().any(|pin| relative == Path::new(pin.path))
                && relative != Path::new("codex-resources/voice")
            {
                return None;
            }
        }
    }
    let mut files = Vec::new();
    for pin in pins {
        let path = root.join(pin.path);
        let meta = fs::symlink_metadata(&path).ok()?;
        if is_link(&meta) || !meta.is_file() || meta.len() != pin.size {
            return None;
        }
        let mut options = File::options();
        options.read(true);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            options.share_mode(1); // FILE_SHARE_READ
        }
        files.push(options.open(path).ok()?);
    }
    for (file, pin) in files.iter_mut().zip(pins) {
        let mut digest = Sha256::new();
        if io::copy(&mut file.take(pin.size + 1), &mut digest).ok()? != pin.size
            || format!("{:x}", digest.finalize()) != pin.sha256
        {
            return None;
        }
    }
    Some(files)
}

pub(super) fn install(local_data: PathBuf) -> Result<(), String> {
    static INSTALL: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _guard = INSTALL
        .try_lock()
        .map_err(|_| "A Codex install is already in progress.")?;
    if !cfg!(all(windows, target_arch = "x86_64")) {
        return Err(UNSUPPORTED.into());
    }
    let destination = managed_root(&local_data);
    let parent = destination.parent().ok_or(STORAGE_ERROR)?;
    // Settings may have been open while another installation finished.
    if resolve_managed(target_dir(&destination), FILES, CODEX_RUNTIME_VERSION).is_some()
        || external_is_enough(parent, || resolve_installed(None).is_some())
    {
        return Ok(());
    }
    ensure_directory(parent)?;
    let staging = tempfile::tempdir_in(parent).map_err(|_| STORAGE_ERROR)?;
    let mut archive = tempfile::tempfile_in(staging.path()).map_err(|_| STORAGE_ERROR)?;
    let client = reqwest::blocking::Client::builder()
        .https_only(true)
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(20))
        .timeout(Duration::from_secs(600))
        .build()
        .map_err(|_| DOWNLOAD_ERROR)?;
    let response = client
        .get(CODEX_RUNTIME_SOURCE_URL)
        .send()
        .map_err(|_| DOWNLOAD_ERROR)?;
    if response.status() != reqwest::StatusCode::OK {
        return Err(DOWNLOAD_ERROR.into());
    }
    if response
        .content_length()
        .is_some_and(|size| size > MAX_DOWNLOAD)
    {
        return Err(INVALID_PACKAGE.into());
    }
    store_download(response, &mut archive, MAX_DOWNLOAD, SOURCE_SHA256)?;
    let package = staging.path().join("package");
    let target = target_dir(&package);
    extract(archive, &target, FILES)?;
    verify(&target, FILES).ok_or(INVALID_PACKAGE)?;
    let previous = staging.path().join("previous");
    let result = activate(&package, &destination, &previous);
    if result.is_err() && previous.try_exists().unwrap_or(true) {
        // A failed rollback must not let TempDir remove the previous version.
        let _ = staging.keep();
    }
    result
}

fn ensure_directory(path: &Path) -> Result<(), String> {
    if !local_path(path) {
        return Err(STORAGE_ERROR.into());
    }
    for dir in path.ancestors().collect::<Vec<_>>().into_iter().rev() {
        match fs::symlink_metadata(dir) {
            Ok(meta) if meta.is_dir() && !is_link(&meta) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                fs::create_dir(dir).map_err(|_| STORAGE_ERROR)?;
            }
            _ => return Err(STORAGE_ERROR.into()),
        }
    }
    local_directory(path)
        .then_some(())
        .ok_or_else(|| STORAGE_ERROR.into())
}

fn store_download(
    mut source: impl Read,
    file: &mut File,
    limit: u64,
    expected: &str,
) -> Result<(), String> {
    let mut digest = Sha256::new();
    let mut total = 0;
    let mut buffer = [0; 64 * 1024];
    loop {
        let n = source.read(&mut buffer).map_err(|_| DOWNLOAD_ERROR)?;
        if n == 0 {
            break;
        }
        total += n as u64;
        if total > limit {
            return Err(INVALID_PACKAGE.into());
        }
        digest.update(&buffer[..n]);
        file.write_all(&buffer[..n]).map_err(|_| STORAGE_ERROR)?;
    }
    if format!("{:x}", digest.finalize()) != expected {
        return Err(INVALID_PACKAGE.into());
    }
    file.rewind().map_err(|_| STORAGE_ERROR.to_string())
}

fn extract(archive: impl Read, target: &Path, pins: &[Pin]) -> Result<(), String> {
    let decoded = flate2::read::GzDecoder::new(archive).take(MAX_EXPANDED);
    let mut tar = tar::Archive::new(decoded);
    let prefix = format!("package/vendor/{CODEX_RUNTIME_TARGET}/");
    let entries = tar.entries().map_err(|_| INVALID_PACKAGE)?;
    let mut count = 0;
    for (index, entry) in entries.enumerate() {
        let mut entry = entry.map_err(|_| INVALID_PACKAGE)?;
        if index >= 128 || !entry.header().entry_type().is_file() {
            return Err(INVALID_PACKAGE.into());
        }
        let bytes = entry.path_bytes();
        let name = std::str::from_utf8(&bytes).map_err(|_| INVALID_PACKAGE)?;
        let Some(relative) = name.strip_prefix(&prefix) else {
            continue;
        };
        let Some(pin) = pins.iter().find(|pin| pin.path == relative) else {
            continue;
        };
        if entry.size() != pin.size {
            return Err(INVALID_PACKAGE.into());
        }
        // Only constant paths reach disk. Never unpack tar paths, modes, links or metadata.
        let path = target.join(pin.path);
        fs::create_dir_all(path.parent().ok_or(STORAGE_ERROR)?).map_err(|_| STORAGE_ERROR)?;
        let mut file = File::create_new(path).map_err(|_| STORAGE_ERROR)?;
        if io::copy(&mut entry, &mut file).map_err(|_| STORAGE_ERROR)? != pin.size {
            return Err(INVALID_PACKAGE.into());
        }
        count += 1;
    }
    if count != pins.len() || tar.into_inner().limit() == 0 {
        return Err(INVALID_PACKAGE.into());
    }
    Ok(())
}

fn activate(package: &Path, destination: &Path, previous: &Path) -> Result<(), String> {
    // All three directories are on one volume. A partially extracted version
    // is never visible to discovery, even when repairing a damaged install.
    let replacing = match fs::symlink_metadata(destination) {
        Ok(meta) if meta.is_dir() && !is_link(&meta) => {
            fs::rename(destination, previous).map_err(|_| STORAGE_ERROR)?;
            true
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => false,
        _ => return Err(STORAGE_ERROR.into()),
    };
    if fs::rename(package, destination).is_err() {
        if replacing {
            fs::rename(previous, destination).map_err(|_| STORAGE_ERROR)?;
        }
        return Err(STORAGE_ERROR.into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::{write::GzEncoder, Compression};

    const ABC: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";

    fn pins() -> Vec<Pin> {
        FILES
            .iter()
            .map(|pin| Pin {
                path: pin.path,
                size: 3,
                sha256: ABC,
            })
            .collect()
    }

    fn fixture(root: &Path) {
        for pin in FILES {
            let path = root.join(pin.path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, b"abc").unwrap();
        }
    }

    #[test]
    fn startup_hints_never_authorize_an_incomplete_codex_installation() {
        let data = tempfile::tempdir().unwrap();
        let base = data.path().join("codex-runtime");
        let pins: &'static [Pin] = Box::leak(pins().into_boxed_slice());
        let releases = [(CODEX_RUNTIME_VERSION, pins), (PREVIOUS_VERSION, pins)];
        let entry = |quick, external| {
            serde_json::to_value(inventory(&base, releases, quick, || external).unwrap()).unwrap()
        };
        assert!(maintenance(data.path(), true).is_none());
        fs::create_dir_all(base.join(PREVIOUS_VERSION)).unwrap();
        let notice = entry(true, true);
        assert_eq!(notice["provider"], "codex");
        assert_eq!(notice["targetVersion"], CODEX_RUNTIME_VERSION);
        assert!(notice["installedVersion"].is_null());
        assert_eq!(notice["activeSource"], "unknown");
        assert_eq!(notice["managedBytes"], 0);

        fixture(&target_dir(&base.join(PREVIOUS_VERSION)));
        let previous = entry(false, true);
        assert_eq!(previous["installedVersion"], PREVIOUS_VERSION);
        assert_eq!(previous["activeSource"], "managed");

        // Same sizes, wrong content: a startup hint, but never verified.
        let current = target_dir(&base.join(CODEX_RUNTIME_VERSION));
        fixture(&current);
        fs::write(current.join("bin/codex.exe"), b"bad").unwrap();
        assert_eq!(entry(true, true)["installedVersion"], CODEX_RUNTIME_VERSION);
        assert_eq!(entry(false, true)["installedVersion"], PREVIOUS_VERSION);
        assert_eq!(
            entry(true, true)["managedBytes"],
            2 * 3 * FILES.len() as u64
        );
    }

    #[test]
    fn a_skipped_version_is_offered_for_repair_and_never_run() {
        let data = tempfile::tempdir().unwrap();
        let base = data.path().join("codex-runtime");
        fs::create_dir_all(base.join(".tmpdownload")).unwrap();
        assert!(maintenance(data.path(), true).is_none());
        assert!(external_is_enough(&base, || true));

        // A release older than both pins, left by a skipped app version.
        fixture(&target_dir(&base.join("0.150.0")));
        for (quick, external, active) in [
            (true, true, "unknown"),
            (false, true, "external"),
            (false, false, "unknown"),
        ] {
            let entry =
                serde_json::to_value(inventory(&base, RELEASES, quick, || external).unwrap())
                    .unwrap();
            assert!(entry["installedVersion"].is_null());
            assert_eq!(entry["activeSource"], active);
            assert_eq!(entry["managedBytes"], 3 * FILES.len() as u64);
        }
        assert!(managed_installation(&base).is_none());
        // The repair has to download even though an external CLI works.
        assert!(!external_is_enough(&base, || true));
    }

    #[test]
    fn cached_previous_release_is_never_reported_as_the_upgrade() {
        let dir = tempfile::tempdir().unwrap();
        let previous = target_dir(&dir.path().join(PREVIOUS_VERSION));
        let current = target_dir(&dir.path().join(CODEX_RUNTIME_VERSION));
        fixture(&previous);
        let pins = pins();
        assert_eq!(
            resolve_managed(previous.clone(), &pins, PREVIOUS_VERSION)
                .unwrap()
                .version
                .as_deref(),
            Some(PREVIOUS_VERSION)
        );
        assert!(resolve_managed(current.clone(), &pins, CODEX_RUNTIME_VERSION).is_none());
        assert!(resolve_managed(previous, &pins, PREVIOUS_VERSION).is_some());
        fixture(&current);
        assert_eq!(
            resolve_managed(current, &pins, CODEX_RUNTIME_VERSION)
                .unwrap()
                .version
                .as_deref(),
            Some(CODEX_RUNTIME_VERSION)
        );
    }

    #[test]
    #[ignore = "requires downloaded provider fixtures; no CLI is launched"]
    fn verify_release_cli_fixtures_codex_archive_and_payload() {
        let dir = PathBuf::from(std::env::var_os("CLAWSCRIBE_CLI_FIXTURES").unwrap());
        let temp = tempfile::tempdir().unwrap();
        let target = target_dir(temp.path());
        let mut archive = tempfile::tempfile().unwrap();
        store_download(
            File::open(dir.join("codex.tgz")).unwrap(),
            &mut archive,
            MAX_DOWNLOAD,
            SOURCE_SHA256,
        )
        .unwrap();
        extract(archive, &target, FILES).unwrap();
        assert!(verify(&target, FILES).is_some());
    }

    #[test]
    #[cfg(windows)]
    fn rejects_unsigned_cli_and_outdated_npm_layout() {
        let temp = tempfile::tempdir().unwrap();
        let binary = temp.path().join("bin/codex.exe");
        fs::create_dir(binary.parent().unwrap()).unwrap();
        fs::write(&binary, b"not a program").unwrap();
        assert!(signed_cli(&binary).is_none());
        let manifest = temp.path().join("codex-package.json");
        for (version, valid) in [("0.120.0", false), ("0.173.0", true)] {
            fs::write(
                &manifest,
                serde_json::json!({"target":CODEX_RUNTIME_TARGET,"version":version}).to_string(),
            )
            .unwrap();
            assert_eq!(package_version(&binary).is_ok(), valid);
        }
    }

    #[test]
    fn discovery_ignores_remote_relative_store_and_script_paths() {
        let temp = tempfile::tempdir().unwrap();
        let remote = temp.path().join("remote");
        crate::local_path::mark_remote_for_tests(&remote);
        let rejected = vec![
            PathBuf::from(""),
            PathBuf::from("bin"),
            PathBuf::from(r"\\host\share\bin"),
            PathBuf::from(r"\\?\C:\tools\bin"),
            temp.path().join("wInDoWsApPs/bin"),
            temp.path().join("../bin"),
            remote,
        ];
        assert!(candidate_roots(rejected).is_empty());
        for name in ["codex", "codex.cmd", "codex.ps1", "codex.exe"] {
            fs::write(temp.path().join(name), b"abc").unwrap();
        }
        let candidates = candidate_roots(vec![temp.path().to_owned()]);
        assert!(discover(candidates, None, &pins()).is_none());
    }

    #[test]
    fn verified_local_npm_and_native_bin_take_precedence_until_damaged() {
        let temp = tempfile::tempdir().unwrap();
        let prefix = temp.path().join("npm");
        let npm = prefix.join("node_modules/@openai/codex/node_modules/@openai/codex-win32-x64");
        let local = target_dir(&npm);
        let managed = target_dir(&managed_root(temp.path()));
        fixture(&local);
        fixture(&managed);
        for prefix in [prefix, local.join("bin")] {
            let found = discover(
                candidate_roots(vec![prefix]),
                Some(managed.clone()),
                &pins(),
            )
            .unwrap();
            assert_eq!(found.kind, "local");
            assert_eq!(found.binary, local.join("bin/codex.exe"));
        }
        fs::write(local.join("codex-path/rg.exe"), b"bad").unwrap();
        let fallback = discover(vec![local.clone()], Some(managed.clone()), &pins()).unwrap();
        assert_eq!(fallback.kind, "managed");
        drop(fallback);
        fs::write(managed.join("bin/codex.exe"), b"bad").unwrap();
        assert!(discover(vec![local], Some(managed), &pins()).is_none());
    }

    #[test]
    fn missing_helpers_and_extra_libraries_prevent_launch() {
        let temp = tempfile::tempdir().unwrap();
        fixture(temp.path());
        let helper = temp.path().join("bin/codex-code-mode-host.exe");
        fs::remove_file(&helper).unwrap();
        assert!(verify(temp.path(), &pins()).is_none());
        fs::write(helper, b"abc").unwrap();
        fs::write(temp.path().join("bin/extra.dll"), b"abc").unwrap();
        assert!(verify(temp.path(), &pins()).is_none());
    }

    #[test]
    fn download_checks_limit_and_hash_before_extraction() {
        let mut file = tempfile::tempfile().unwrap();
        assert!(store_download(&b"abcd"[..], &mut file, 3, ABC).is_err());
        assert_eq!(file.metadata().unwrap().len(), 0);
        assert!(store_download(&b"bad"[..], &mut file, 3, ABC).is_err());
        let mut file = tempfile::tempfile().unwrap();
        store_download(&b"abc"[..], &mut file, 3, ABC).unwrap();
        assert_eq!(file.stream_position().unwrap(), 0);
    }

    fn package(additional: &str, kind: tar::EntryType) -> Vec<u8> {
        let mut tar = tar::Builder::new(GzEncoder::new(Vec::new(), Compression::fast()));
        let mut append = |name: &str, kind| {
            let mut header = tar::Header::new_gnu();
            header.set_entry_type(kind);
            header.set_size(3);
            header.set_cksum();
            let path = format!("package/vendor/{CODEX_RUNTIME_TARGET}/{name}");
            tar.append_data(&mut header, path, &b"abc"[..]).unwrap();
        };
        for pin in FILES {
            append(pin.path, tar::EntryType::Regular);
        }
        append(additional, kind);
        tar.into_inner().unwrap().finish().unwrap()
    }

    #[test]
    fn extraction_only_writes_pinned_paths_and_rejects_duplicates_and_links() {
        let temp = tempfile::tempdir().unwrap();
        let target = temp.path().join("target");
        let archive = package("codex-resources/voice/example", tar::EntryType::Regular);
        extract(archive.as_slice(), &target, &pins()).unwrap();
        assert!(verify(&target, &pins()).is_some());
        assert!(!target.join("codex-resources/voice").exists());

        let duplicate = package("bin/codex.exe", tar::EntryType::Regular);
        assert!(extract(duplicate.as_slice(), &temp.path().join("dup"), &pins()).is_err());
        let link = package("link", tar::EntryType::Symlink);
        assert!(extract(link.as_slice(), &temp.path().join("link"), &pins()).is_err());
    }

    #[test]
    fn failed_activation_restores_the_previous_directory() {
        let temp = tempfile::tempdir().unwrap();
        let active = temp.path().join("active");
        let previous = temp.path().join("previous");
        let staged = temp.path().join("staged");
        fs::create_dir(&active).unwrap();
        fs::write(active.join("old"), b"old").unwrap();
        assert!(activate(&staged, &active, &previous).is_err());
        assert_eq!(fs::read(active.join("old")).unwrap(), b"old");
        fixture(&staged);
        activate(&staged, &active, &previous).unwrap();
        assert!(verify(&active, &pins()).is_some());
        assert!(!active.join("old").exists());
    }
}
