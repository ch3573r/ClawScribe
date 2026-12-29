use crate::local_path::{is_link, is_local_path_text, require_unlinked_directory};
use sha2::{Digest, Sha256, Sha512};
use std::{
    fs::File,
    io::{Read, Write},
    path::{Path, PathBuf},
    time::Duration,
};

/// Only pinned native releases. No command, URL or destination comes from the webview.
pub(crate) struct Tool {
    name: &'static str,
    url: &'static str,
    bytes: u64,
    digest: &'static str,
}

// downloads.claude.ai/claude-code-releases/2.1.352/manifest.json
pub(crate) const CLAUDE: Tool = Tool {
    name: "claude.exe",
    url: "https://downloads.claude.ai/claude-code-releases/2.1.352/win32-x64/claude.exe",
    bytes: 321807008,
    digest: "4302cbd6697cfa9e0d91c268092968c0b1b0b4e4a3865000d87e0d8c8381a7e7",
};
// Google Antigravity CLI windows_amd64 release manifest.
pub(crate) const AGY: Tool = Tool {
    name: "agy.exe",
    url: "https://storage.googleapis.com/antigravity-public/antigravity-cli/1.6.5-6320729260687360/windows-x64/cli_windows_x64.exe",
    bytes: 334714944,
    digest: "4d119ea447aa8a49693c73126df61e3b33bd99b55c0535f745818f50e9e956ea3e2d9e2f730e9194c25a78892401715ba82d3c52bf13b13f9a0a341fc67e7eb3",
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

impl Tool {
    pub(crate) fn path(&self) -> Option<PathBuf> {
        if !cfg!(all(windows, target_arch = "x86_64")) {
            return None;
        }
        let base = dirs::data_local_dir()?;
        is_local_path_text(base.to_str()?).then(|| base.join("ClawScribe/tools").join(self.name))
    }

    pub(crate) fn installed(&self) -> Option<PathBuf> {
        let path = self.path()?;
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
        let folder = path.parent().ok_or("Missing tools directory.")?;
        let base = folder
            .parent()
            .and_then(Path::parent)
            .ok_or("Missing local profile.")?;
        require_unlinked_directory(base)?;
        for dir in [folder.parent().unwrap(), folder] {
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

#[tauri::command]
pub async fn install_provider_cli(provider: String) -> Result<(), String> {
    static INSTALL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let tool = match provider.as_str() {
        "claude" => CLAUDE,
        "antigravity" => AGY,
        _ => return Err("Unsupported provider.".into()),
    };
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
    fn download_pins_have_full_length() {
        assert_eq!(CLAUDE.digest.len(), 64);
        assert_eq!(AGY.digest.len(), 128);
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
