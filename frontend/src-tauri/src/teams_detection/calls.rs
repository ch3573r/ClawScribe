//! User-selected call detection. Only provider/window identifiers leave the detector.
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum Provider {
    Teams,
    Zoom,
    Webex,
    GoogleMeet,
}

impl Provider {
    /// Every provider in the order the settings list them.
    pub const ALL: [Provider; 4] = [
        Provider::Teams,
        Provider::Zoom,
        Provider::Webex,
        Provider::GoogleMeet,
    ];

    /// The name shown to the user.
    pub fn label(self) -> &'static str {
        match self {
            Provider::Teams => "Microsoft Teams",
            Provider::Zoom => "Zoom",
            Provider::Webex => "Webex",
            Provider::GoogleMeet => "Google Meet",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CallWindow {
    pub(crate) provider: Provider,
    pub(crate) window: String,
    pub(crate) key: String,
    // Only the core compares room identity. Never expose the address or its digest.
    #[serde(skip)]
    pub(crate) room_identity: Option<[u8; 32]>,
    #[serde(skip)]
    pub(crate) desktop_teams: bool,
}

#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CallScan {
    pub(crate) supported: bool,
    pub(crate) complete: bool,
    pub(crate) active: Vec<CallWindow>,
    pub(crate) ended: Vec<CallWindow>,
    pub(crate) open_windows: Vec<String>,
    #[serde(skip)]
    pub(crate) open_meet_rooms: Vec<(String, [u8; 32])>,
}

impl CallScan {
    fn browser_surface(
        &mut self,
        inspect_meet_tabs: bool,
        address: Option<&str>,
    ) -> Option<(Provider, String, Option<[u8; 32]>)> {
        let address = address.filter(|address| !address.trim().is_empty());
        if inspect_meet_tabs && address.is_none() {
            self.complete = false;
        }
        address.and_then(browser_surface)
    }
}

fn should_inspect_window(desktop: Option<Provider>, title: &str) -> bool {
    desktop.is_some() || title.contains("meet") || title.contains("teams")
}

#[tauri::command]
pub async fn get_call_detection_status(
    providers: Vec<Provider>,
    watched: Vec<String>,
) -> Result<CallScan, String> {
    scan(providers, watched).await
}

/// One scan of the selected providers, run off the async workers. Shared by the
/// settings check and the core's call monitor.
pub(crate) async fn scan(
    providers: Vec<Provider>,
    watched: Vec<String>,
) -> Result<CallScan, String> {
    scan_windows(providers, watched, false).await
}

pub(crate) async fn scan_join_baseline(provider: Provider) -> Result<CallScan, String> {
    scan_windows(vec![provider], vec![], provider == Provider::GoogleMeet).await
}

async fn scan_windows(
    providers: Vec<Provider>,
    watched: Vec<String>,
    inspect_meet_tabs: bool,
) -> Result<CallScan, String> {
    #[cfg(windows)]
    {
        tauri::async_runtime::spawn_blocking(move || {
            native::scan(&providers, &watched, inspect_meet_tabs)
        })
        .await
        .map_err(|_| "Could not check meeting windows.".to_string())
    }
    #[cfg(not(windows))]
    {
        let _ = (providers, watched, inspect_meet_tabs);
        Ok(CallScan::default())
    }
}

fn desktop_provider(exe: &str) -> Option<Provider> {
    match exe {
        "teams.exe" | "ms-teams.exe" | "msteams.exe" => Some(Provider::Teams),
        "zoom.exe" => Some(Provider::Zoom),
        "webex.exe" | "ciscocollabhost.exe" | "atmgr.exe" => Some(Provider::Webex),
        _ => None,
    }
}

pub(crate) fn teams_room(url: &url::Url) -> Option<[u8; 32]> {
    use sha2::{Digest, Sha256};
    if url.scheme() != "https"
        || !url.username().is_empty()
        || url.password().is_some()
        || url.port().is_some()
        || !matches!(
            url.host_str(),
            Some("teams.microsoft.com" | "teams.cloud.microsoft" | "teams.live.com")
        )
    {
        return None;
    }
    let path = url.path().trim_end_matches('/');
    let segments: Vec<_> = path.split('/').collect();
    let canonical = match segments.as_slice() {
        ["", "meet", id] if !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()) => {
            path.to_owned()
        }
        ["", "l", "meetup-join", thread, "0"] if !thread.is_empty() => {
            let mut bytes = thread.bytes();
            let mut decoded = String::with_capacity(thread.len());
            while let Some(byte) = bytes.next() {
                let value = if byte == b'%' {
                    let high = char::from(bytes.next()?).to_digit(16)?;
                    let low = char::from(bytes.next()?).to_digit(16)?;
                    (high * 16 + low) as u8
                } else {
                    byte
                };
                if !value.is_ascii_alphanumeric() && !b"-_.:@".contains(&value) {
                    return None;
                }
                decoded.push(char::from(value));
            }
            format!("/l/meetup-join/{decoded}/0")
        }
        _ => return None,
    };
    Some(Sha256::digest(format!("{}{canonical}", url.host_str()?)).into())
}

fn browser_surface(address: &str) -> Option<(Provider, String, Option<[u8; 32]>)> {
    let address = address.trim();
    let full = if address.contains("://") {
        address.to_owned()
    } else {
        format!("https://{address}")
    };
    let url = url::Url::parse(&full).ok()?;
    if url.scheme() != "https" || !url.username().is_empty() || url.password().is_some() {
        return None;
    }
    match url.host_str()? {
        "meet.google.com" => Some((
            Provider::GoogleMeet,
            url.path().strip_prefix('/')?.to_owned(),
            Some(meet_room(&url)?),
        )),
        "teams.microsoft.com" | "teams.cloud.microsoft" | "teams.live.com" => {
            Some((Provider::Teams, url.path().into(), teams_room(&url)))
        }
        _ => None,
    }
}

pub(crate) fn meet_room(url: &url::Url) -> Option<[u8; 32]> {
    use sha2::{Digest, Sha256};
    if url.scheme() != "https"
        || url.host_str() != Some("meet.google.com")
        || !url.username().is_empty()
        || url.password().is_some()
        || url.port().is_some()
    {
        return None;
    }
    let code = url.path().strip_prefix('/')?;
    let parts = code.split('-');
    (parts.clone().map(str::len).eq([3, 4, 3])
        && parts
            .flat_map(str::bytes)
            .all(|byte| byte.is_ascii_lowercase()))
    .then(|| Sha256::digest(format!("meet.google.com/{code}")).into())
}

// ── Call controls ─────────────────────────────────────────────────────────
//
// One search per inspected window returns the enabled, visible buttons whose
// names may matter; everything below decides from those names alone, so it is
// unit-tested without UI Automation.
//
// Names are compared after `normalize_control_name`: case folded, surrounding
// whitespace trimmed, inner whitespace collapsed and a trailing keyboard
// shortcut in parentheses removed ("Leave (Ctrl+Shift+H)" is "leave").
//
// English Teams labels were observed on Windows. The German labels below are
// UNTESTED: they are likely translations, not names read from a German Teams
// client. Confirm them with a read-only probe before relying on them.

/// Whether a window shows an active call, an ended one, or neither.
#[cfg_attr(not(windows), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ControlEvidence {
    InCall,
    Ended,
    Nothing,
}

/// A control name ready for comparison, and whether it carried a keyboard
/// shortcut suffix. Only a label with a shortcut is a call control on its own
/// when its text is as generic as "Leave".
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn normalize_control_name(name: &str) -> (String, bool) {
    let mut text = name.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut shortcut = false;
    if text.ends_with(')') {
        if let Some(open) = text.rfind('(') {
            let inside = &text[open + 1..text.len() - 1];
            if inside.contains('+') && inside.chars().count() <= 40 {
                text.truncate(open);
                shortcut = true;
            }
        }
    }
    (text.trim().to_lowercase(), shortcut)
}

/// Exact (normalised) names that show a call in Teams on their own.
#[cfg_attr(not(windows), allow(dead_code))]
const TEAMS_LEAVE: &[&str] = &[
    "leave call",
    "hang up",
    "leave meeting",
    // German, untested.
    "auflegen",
    "anruf verlassen",
    "besprechung verlassen",
    "meeting verlassen",
];
/// Generic names that need a keyboard shortcut or a microphone control beside
/// them. "Leave" next to "Mute mic" / "Unmute mic" was observed in the Teams
/// meeting window; "Verlassen" is the untested German counterpart.
#[cfg_attr(not(windows), allow(dead_code))]
const TEAMS_GENERIC_LEAVE: &[&str] = &["leave", "verlassen"];
#[cfg_attr(not(windows), allow(dead_code))]
const MEET_LEAVE: &[&str] = &[
    "leave call",
    // German, untested.
    "anruf verlassen",
    "anruf beenden",
];
#[cfg_attr(not(windows), allow(dead_code))]
const ZOOM_MEETING_LEAVE: &[&str] = &[
    "leave",
    "end",
    "leave meeting",
    "end meeting",
    "verlassen",
    "beenden",
    "meeting verlassen",
];
#[cfg_attr(not(windows), allow(dead_code))]
const OTHER_LEAVE: &[&str] = &[
    "leave meeting",
    "end meeting",
    "end meeting for all",
    "leave meeting or end meeting for all",
    "meeting verlassen",
    "meeting beenden",
];
#[cfg_attr(not(windows), allow(dead_code))]
const REJOIN: &[&str] = &[
    "rejoin",
    "rejoin meeting",
    "erneut teilnehmen",
    "wieder teilnehmen",
    // German, untested.
    "erneut beitreten",
    "wieder beitreten",
];

/// Lower-case fragments for the single UI Automation search of a window. A
/// button whose name contains none of them cannot change the decision.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn name_fragments(provider: Provider, watched: bool) -> Vec<&'static str> {
    let mut fragments = match provider {
        Provider::Teams => vec!["leave", "hang up", "mute", "verlassen", "auflegen", "stumm"],
        Provider::GoogleMeet => vec!["leave", "verlassen", "beenden"],
        Provider::Zoom | Provider::Webex => vec!["leave", "end", "verlassen", "beenden"],
    };
    if watched {
        fragments.extend(["rejoin", "teilnehmen", "beitreten"]);
    }
    fragments
}

/// A microphone mute or unmute control, in the compound forms Teams uses:
/// "Mute", "Mute mic", "Unmute microphone (Ctrl+Shift+M)" and German forms
/// such as "Mikrofon stummschalten" (the German ones are untested). A mute
/// control for something else, such as "Mute notifications", does not count.
#[cfg_attr(not(windows), allow(dead_code))]
fn is_microphone_mute(name: &str) -> bool {
    if matches!(
        name,
        "mute" | "unmute" | "stummschalten" | "stummschaltung aufheben"
    ) {
        return true;
    }
    let words: Vec<&str> = name
        .split(|ch: char| !ch.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .collect();
    let mutes = words.iter().any(|word| {
        matches!(*word, "mute" | "unmute" | "muted" | "unmuted") || word.starts_with("stumm")
    });
    let microphone = words
        .iter()
        .any(|word| word.starts_with("mic") || word.starts_with("mikro"));
    mutes && microphone
}

/// Decides a window from the names of its enabled, visible buttons. `watched`
/// is whether a call is being followed in this window; only then does a rejoin
/// control count as the end of it.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn classify_controls<'a>(
    provider: Provider,
    zoom_meeting_window: bool,
    names: impl IntoIterator<Item = &'a str>,
    watched: bool,
) -> ControlEvidence {
    let names: Vec<(String, bool)> = names.into_iter().map(normalize_control_name).collect();
    let any = |list: &[&str]| names.iter().any(|(name, _)| list.contains(&name.as_str()));
    let in_call = match provider {
        Provider::Teams => {
            any(TEAMS_LEAVE)
                || names.iter().any(|(name, shortcut)| {
                    *shortcut && TEAMS_GENERIC_LEAVE.contains(&name.as_str())
                })
                || (any(TEAMS_GENERIC_LEAVE)
                    && names.iter().any(|(name, _)| is_microphone_mute(name)))
        }
        Provider::GoogleMeet => any(MEET_LEAVE),
        Provider::Zoom if zoom_meeting_window => any(ZOOM_MEETING_LEAVE),
        Provider::Zoom | Provider::Webex => any(OTHER_LEAVE),
    };
    if in_call {
        ControlEvidence::InCall
    } else if watched && any(REJOIN) {
        ControlEvidence::Ended
    } else {
        ControlEvidence::Nothing
    }
}

/// The executable name in a full image path, lower case.
#[cfg_attr(not(windows), allow(dead_code))]
fn executable_name(path: &str) -> Option<String> {
    path.rsplit(['\\', '/'])
        .next()
        .filter(|name| !name.is_empty())
        .map(str::to_ascii_lowercase)
}

#[cfg(windows)]
mod native {
    use super::*;
    use std::{
        collections::HashMap,
        hash::{DefaultHasher, Hash, Hasher},
        time::{Duration, Instant},
    };
    use windows::{
        core::{Interface, PWSTR, VARIANT},
        Win32::{
            Foundation::{CloseHandle, BOOL, HANDLE, HWND, LPARAM},
            System::{
                Com::{
                    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER,
                    COINIT_MULTITHREADED,
                },
                StationsAndDesktops::{
                    CloseDesktop, GetUserObjectInformationW, OpenInputDesktop,
                    DESKTOP_CONTROL_FLAGS, DESKTOP_READOBJECTS, UOI_NAME,
                },
                Threading::{
                    OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32,
                    PROCESS_QUERY_LIMITED_INFORMATION,
                },
            },
            UI::{
                Accessibility::*,
                WindowsAndMessaging::{
                    EnumWindows, GetForegroundWindow, GetWindowTextW, GetWindowThreadProcessId,
                    IsWindowVisible,
                },
            },
        },
    };

    struct Apartment;
    impl Drop for Apartment {
        fn drop(&mut self) {
            unsafe { CoUninitialize() };
        }
    }

    fn interactive_desktop() -> bool {
        unsafe {
            let Ok(desktop) =
                OpenInputDesktop(DESKTOP_CONTROL_FLAGS(0), false, DESKTOP_READOBJECTS)
            else {
                return false;
            };
            let mut name = [0u16; 64];
            let ok = GetUserObjectInformationW(
                HANDLE(desktop.0),
                UOI_NAME,
                Some(name.as_mut_ptr().cast()),
                128,
                None,
            )
            .is_ok();
            let _ = CloseDesktop(desktop);
            ok && GetForegroundWindow().0 != 0
                && String::from_utf16_lossy(
                    &name[..name.iter().position(|v| *v == 0).unwrap_or(name.len())],
                )
                .eq_ignore_ascii_case("default")
        }
    }

    /// Top-level windows read per scan; far above what a desktop holds.
    const MAX_TOP_LEVEL_WINDOWS: usize = 8192;

    unsafe extern "system" fn collect(hwnd: HWND, data: LPARAM) -> BOOL {
        let list = &mut *(data.0 as *mut Vec<(HWND, u32)>);
        let mut pid = 0;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        list.push((hwnd, pid));
        BOOL::from(list.len() < MAX_TOP_LEVEL_WINDOWS)
    }

    /// The executable name of one process, without listing every process on
    /// the machine. Only processes that own a top-level window are asked.
    fn process_name(pid: u32) -> Option<String> {
        unsafe {
            let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, BOOL(0), pid).ok()?;
            let mut buffer = [0u16; 1024];
            let mut size = buffer.len() as u32;
            let read = QueryFullProcessImageNameW(
                handle,
                PROCESS_NAME_WIN32,
                PWSTR(buffer.as_mut_ptr()),
                &mut size,
            );
            let _ = CloseHandle(handle);
            read.ok()?;
            executable_name(&String::from_utf16_lossy(
                &buffer[..(size as usize).min(buffer.len())],
            ))
        }
    }

    fn any_text(
        api: &IUIAutomation,
        property: UIA_PROPERTY_ID,
        values: &[&str],
    ) -> Option<IUIAutomationCondition> {
        let mut condition: Option<IUIAutomationCondition> = None;
        for value in values {
            let next =
                unsafe { api.CreatePropertyCondition(property, &VARIANT::from(*value)) }.ok()?;
            condition = Some(match condition {
                Some(previous) => unsafe { api.CreateOrCondition(&previous, &next) }.ok()?,
                None => next,
            });
        }
        condition
    }

    fn address(api: &IUIAutomation, root: &IUIAutomationElement) -> Option<String> {
        // Limit reads to the browser's address control. Never enumerate form values.
        let class = any_text(api, UIA_ClassNamePropertyId, &["OmniboxViewViews"])?;
        let id = any_text(
            api,
            UIA_AutomationIdPropertyId,
            &["addressEditBox", "urlbar-input"],
        )?;
        let name = any_text(
            api,
            UIA_NamePropertyId,
            &[
                "Address and search bar",
                "Adress- und Suchleiste",
                "Address bar",
            ],
        )?;
        unsafe {
            let location = api.CreateOrCondition(&class, &id).ok()?;
            let location = api.CreateOrCondition(&location, &name).ok()?;
            let edit = api
                .CreatePropertyCondition(
                    UIA_ControlTypePropertyId,
                    &VARIANT::from(UIA_EditControlTypeId.0),
                )
                .ok()?;
            let location = api.CreateAndCondition(&edit, &location).ok()?;
            let element = root.FindFirst(TreeScope_Descendants, &location).ok()?;
            // A page can label a form control like the browser address bar.
            // Establish its ancestry before reading any ValuePattern.
            let walker = api.RawViewWalker().ok()?;
            let mut node = element.clone();
            let mut trusted = false;
            for _ in 0..32 {
                if node.CurrentControlType().ok()? == UIA_DocumentControlTypeId {
                    return None;
                }
                if api.CompareElements(&node, root).ok()?.as_bool() {
                    trusted = true;
                    break;
                }
                node = walker.GetParentElement(&node).ok()?;
            }
            if !trusted {
                return None;
            }
            let pattern = element
                .GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)
                .ok()?;
            Some(pattern.CurrentValue().ok()?.to_string())
        }
    }

    /// Buttons read per window; a call toolbar has far fewer.
    const MAX_BUTTONS: i32 = 512;

    /// A case-insensitive substring match on the name for any fragment. `None`
    /// when this Windows version cannot build such a condition.
    fn name_contains_any(
        api: &IUIAutomation,
        fragments: &[&str],
    ) -> Option<IUIAutomationCondition> {
        let flags = PropertyConditionFlags(
            PropertyConditionFlags_IgnoreCase.0 | PropertyConditionFlags_MatchSubstring.0,
        );
        let mut condition: Option<IUIAutomationCondition> = None;
        for fragment in fragments {
            let next = unsafe {
                api.CreatePropertyConditionEx(UIA_NamePropertyId, &VARIANT::from(*fragment), flags)
            }
            .ok()?;
            condition = Some(match condition {
                Some(previous) => unsafe { api.CreateOrCondition(&previous, &next) }.ok()?,
                None => next,
            });
        }
        condition
    }

    /// The names of the enabled, visible buttons in `root` that may decide the
    /// window, from ONE descendant search with the needed properties cached.
    /// `None` when the search failed, which leaves the window undecided.
    fn control_names(
        api: &IUIAutomation,
        root: &IUIAutomationElement,
        fragments: &[&str],
    ) -> Option<Vec<String>> {
        unsafe {
            let kind = api
                .CreatePropertyCondition(
                    UIA_ControlTypePropertyId,
                    &VARIANT::from(UIA_ButtonControlTypeId.0),
                )
                .ok()?;
            // Without substring conditions (older Windows) every button is
            // read; the decision is the same, only the result is larger.
            let condition = match name_contains_any(api, fragments) {
                Some(names) => api.CreateAndCondition(&kind, &names).ok()?,
                None => kind,
            };
            let cache = api.CreateCacheRequest().ok()?;
            for property in [
                UIA_NamePropertyId,
                UIA_IsEnabledPropertyId,
                UIA_IsOffscreenPropertyId,
            ] {
                cache.AddProperty(property).ok()?;
            }
            let found = root
                .FindAllBuildCache(TreeScope_Descendants, &condition, &cache)
                .ok()?;
            let count = found.Length().ok()?.min(MAX_BUTTONS);
            let mut names = Vec::new();
            for index in 0..count {
                let Ok(element) = found.GetElement(index) else {
                    continue;
                };
                let visible = element.CachedIsEnabled().is_ok_and(|v| v.as_bool())
                    && element.CachedIsOffscreen().is_ok_and(|v| !v.as_bool());
                if !visible {
                    continue;
                }
                if let Ok(name) = element.CachedName() {
                    names.push(name.to_string());
                }
            }
            Some(names)
        }
    }

    pub(super) fn scan(
        providers: &[Provider],
        watched: &[String],
        inspect_meet_tabs: bool,
    ) -> CallScan {
        let mut scan = CallScan {
            supported: true,
            ..Default::default()
        };
        if providers.is_empty() {
            return scan;
        }
        // A locked or inaccessible desktop is an unknown observation.
        if !interactive_desktop() || unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_err()
        {
            return scan;
        }
        let _apartment = Apartment;
        let Ok(api) = (unsafe {
            CoCreateInstance::<_, IUIAutomation>(&CUIAutomation8, None, CLSCTX_INPROC_SERVER)
        }) else {
            return scan;
        };
        let Ok(timed) = api.cast::<IUIAutomation2>() else {
            return scan;
        };
        if unsafe {
            timed
                .SetConnectionTimeout(300)
                .and_then(|_| timed.SetTransactionTimeout(400))
        }
        .is_err()
        {
            return scan;
        }
        let watched: std::collections::HashSet<(u32, isize)> = watched
            .iter()
            .filter_map(|key| {
                let (pid, hwnd) = key.split_once('-')?;
                Some((
                    pid.parse().ok()?,
                    usize::from_str_radix(hwnd, 16).ok()? as isize,
                ))
            })
            .collect();
        let mut all_windows: Vec<(HWND, u32)> = Vec::new();
        scan.complete =
            unsafe { EnumWindows(Some(collect), LPARAM(&mut all_windows as *mut _ as isize)) }
                .is_ok();
        // Look up only the processes that own a top-level window, once each,
        // instead of listing every process on the machine.
        let mut processes: HashMap<u32, Option<String>> = HashMap::new();
        for (_, pid) in &all_windows {
            processes.entry(*pid).or_insert_with(|| {
                process_name(*pid).filter(|exe| {
                    let browser = matches!(
                        exe.as_str(),
                        "msedge.exe" | "chrome.exe" | "firefox.exe" | "brave.exe"
                    );
                    desktop_provider(exe).is_some_and(|p| providers.contains(&p))
                        || (browser
                            && (providers.contains(&Provider::Teams)
                                || providers.contains(&Provider::GoogleMeet)))
                })
            });
        }
        let deadline = Instant::now() + Duration::from_secs(4);
        for (hwnd, pid) in all_windows {
            let exe = processes.get(&pid).and_then(Option::as_ref);
            let is_watched = watched.contains(&(pid, hwnd.0));
            if exe.is_none() && !is_watched {
                continue;
            }
            let window = format!("{pid}-{:x}", hwnd.0 as usize);
            scan.open_windows.push(window.clone());
            let Some(exe) = exe else {
                continue;
            };
            if !unsafe { IsWindowVisible(hwnd) }.as_bool() {
                continue;
            }
            let mut title = [0u16; 512];
            let count = unsafe { GetWindowTextW(hwnd, &mut title) };
            if count <= 0 {
                continue;
            }
            let title = String::from_utf16_lossy(&title[..count as usize]).to_lowercase();
            let desktop = desktop_provider(exe);
            if !should_inspect_window(desktop, &title) {
                continue;
            }
            if Instant::now() >= deadline {
                scan.complete = false;
                continue;
            }
            let Ok(root) = (unsafe { api.ElementFromHandle(hwnd) }) else {
                if inspect_meet_tabs && desktop.is_none() {
                    scan.complete = false;
                }
                continue;
            };
            let (provider, room, room_identity) = match desktop {
                Some(p) => (p, String::new(), None),
                None => {
                    let address = address(&api, &root);
                    let Some(surface) = scan.browser_surface(inspect_meet_tabs, address.as_deref())
                    else {
                        continue;
                    };
                    surface
                }
            };
            if !providers.contains(&provider) {
                continue;
            }
            if inspect_meet_tabs && provider == Provider::GoogleMeet {
                if let Some(room) = room_identity {
                    scan.open_meet_rooms.push((window.clone(), room));
                }
            }
            let mut hash = DefaultHasher::new();
            room.hash(&mut hash);
            let key = format!("{provider:?}-{window}-{:x}", hash.finish());
            let call = CallWindow {
                provider,
                window,
                key,
                room_identity,
                desktop_teams: desktop == Some(Provider::Teams),
            };
            // One descendant search per window; the rest is decided from the
            // buttons it returned. A rejoin control matters only for a window
            // whose call is being followed.
            let zoom_meeting = title == "zoom meeting" || title.starts_with("zoom meeting -");
            let fragments = name_fragments(provider, is_watched);
            let Some(names) = control_names(&api, &root, &fragments) else {
                continue;
            };
            match classify_controls(
                provider,
                zoom_meeting,
                names.iter().map(String::as_str),
                is_watched,
            ) {
                ControlEvidence::InCall => scan.active.push(call),
                ControlEvidence::Ended => scan.ended.push(call),
                ControlEvidence::Nothing => {}
            }
        }
        scan.complete &= interactive_desktop();
        scan
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decide(provider: Provider, names: &[&str], watched: bool) -> ControlEvidence {
        classify_controls(provider, false, names.iter().copied(), watched)
    }

    #[test]
    fn control_names_are_compared_case_folded_without_a_shortcut_suffix() {
        assert_eq!(
            normalize_control_name("  Leave   (Ctrl+Shift+H) "),
            ("leave".into(), true)
        );
        assert_eq!(
            normalize_control_name("Verlassen (Strg+Umschalt+H)"),
            ("verlassen".into(), true)
        );
        assert_eq!(
            normalize_control_name("LEAVE CALL"),
            ("leave call".into(), false)
        );
        // A parenthesis that is not a shortcut stays.
        assert_eq!(
            normalize_control_name("Leave (breakout room)"),
            ("leave (breakout room)".into(), false)
        );
        for name in [
            "Leave call",
            "leave call",
            "Hang up (Ctrl+Shift+H)",
            "Leave (Ctrl+Shift+H)",
            "LEAVE MEETING",
            "Auflegen",
            "Besprechung verlassen (Strg+Umschalt+H)",
            "Verlassen (Strg+Umschalt+H)",
        ] {
            assert_eq!(
                decide(Provider::Teams, &[name], false),
                ControlEvidence::InCall,
                "{name}"
            );
        }
    }

    #[test]
    fn a_generic_teams_leave_needs_a_microphone_control_beside_it() {
        assert_eq!(
            decide(Provider::Teams, &["Leave"], false),
            ControlEvidence::Nothing
        );
        assert_eq!(
            decide(Provider::Teams, &["Verlassen"], false),
            ControlEvidence::Nothing
        );
        for mute in [
            "Mute mic",
            "Unmute mic",
            "mute",
            "Unmute (Ctrl+Shift+M)",
            "Mute microphone",
            "Unmute microphone (Ctrl+Shift+M)",
            "Microphone: mute",
            "Stummschalten",
            "Stummschaltung aufheben",
            "Mikrofon stummschalten (Strg+Umschalt+M)",
            "Stummschaltung des Mikrofons aufheben",
        ] {
            assert_eq!(
                decide(Provider::Teams, &["Leave", mute], false),
                ControlEvidence::InCall,
                "{mute}"
            );
            assert_eq!(
                decide(Provider::Teams, &["Verlassen", mute], false),
                ControlEvidence::InCall,
                "{mute}"
            );
        }
        for other in [
            "Mute notifications",
            "Chat stummschalten",
            "Microphone settings",
        ] {
            assert_eq!(
                decide(Provider::Teams, &["Leave", other], false),
                ControlEvidence::Nothing,
                "{other}"
            );
        }
    }

    #[test]
    fn a_rejoin_control_ends_only_a_watched_call_and_never_outranks_an_active_one() {
        for rejoin in [
            "Rejoin",
            "rejoin meeting",
            "Erneut teilnehmen",
            "Wieder beitreten",
        ] {
            assert_eq!(
                decide(Provider::Teams, &[rejoin], true),
                ControlEvidence::Ended,
                "{rejoin}"
            );
            assert_eq!(
                decide(Provider::Teams, &[rejoin], false),
                ControlEvidence::Nothing,
                "{rejoin}"
            );
        }
        assert_eq!(
            decide(Provider::Teams, &["Rejoin", "Leave call"], true),
            ControlEvidence::InCall
        );
        assert_eq!(
            decide(Provider::GoogleMeet, &["Rejoin"], true),
            ControlEvidence::Ended
        );
    }

    #[test]
    fn other_providers_keep_their_own_lists() {
        assert_eq!(
            decide(Provider::GoogleMeet, &["Leave call (Ctrl+Alt+H)"], false),
            ControlEvidence::InCall
        );
        assert_eq!(
            decide(Provider::GoogleMeet, &["Leave"], false),
            ControlEvidence::Nothing
        );
        assert_eq!(
            classify_controls(Provider::Zoom, true, ["Leave"], false),
            ControlEvidence::InCall
        );
        // Outside a Zoom meeting window only the meeting-specific names count.
        assert_eq!(
            classify_controls(Provider::Zoom, false, ["Leave"], false),
            ControlEvidence::Nothing
        );
        assert_eq!(
            classify_controls(Provider::Zoom, false, ["End Meeting"], false),
            ControlEvidence::InCall
        );
        assert_eq!(
            decide(
                Provider::Webex,
                &["Leave meeting or End meeting for all"],
                false
            ),
            ControlEvidence::InCall
        );
        assert_eq!(decide(Provider::Teams, &[], true), ControlEvidence::Nothing);
    }

    #[test]
    fn the_single_search_asks_for_every_name_the_decision_reads() {
        // Every listed name must contain one of the fragments of its search,
        // or the search would never return it.
        let covered = |provider: Provider, watched: bool, name: &str| {
            name_fragments(provider, watched)
                .iter()
                .any(|fragment| name.contains(fragment))
        };
        for name in TEAMS_LEAVE.iter().chain(TEAMS_GENERIC_LEAVE) {
            assert!(covered(Provider::Teams, false, name), "{name}");
        }
        for name in [
            "mute mic",
            "mikrofon stummschalten",
            "stummschaltung aufheben",
        ] {
            assert!(covered(Provider::Teams, false, name), "{name}");
        }
        for provider in Provider::ALL {
            for name in REJOIN {
                assert!(covered(provider, true, name), "{provider:?} {name}");
            }
            assert!(!name_fragments(provider, false).contains(&"rejoin"));
        }
        for name in MEET_LEAVE {
            assert!(covered(Provider::GoogleMeet, false, name), "{name}");
        }
        for name in ZOOM_MEETING_LEAVE.iter().chain(OTHER_LEAVE) {
            assert!(covered(Provider::Zoom, false, name), "{name}");
            assert!(covered(Provider::Webex, false, name), "{name}");
        }
    }

    #[test]
    fn process_names_come_from_the_image_path() {
        assert_eq!(
            executable_name(r"C:\Program Files\WindowsApps\Example\ms-teams.exe").as_deref(),
            Some("ms-teams.exe")
        );
        assert_eq!(executable_name("MSEDGE.EXE").as_deref(), Some("msedge.exe"));
        assert_eq!(executable_name(r"C:\folder\"), None);
    }

    #[test]
    fn only_potential_meeting_titles_reach_browser_automation() {
        assert!(!should_inspect_window(None, "unrelated browser tab"));
        assert!(should_inspect_window(None, "meet - abc-defg-hij"));
        assert!(should_inspect_window(None, "microsoft teams"));
        assert!(should_inspect_window(
            Some(Provider::Zoom),
            "zoom workplace"
        ));
    }

    #[test]
    fn unreadable_candidate_address_makes_only_the_meet_baseline_incomplete() {
        let mut scan = CallScan {
            complete: true,
            ..Default::default()
        };
        assert!(scan.browser_surface(false, None).is_none());
        assert!(scan.complete);
        assert!(scan
            .browser_surface(true, Some("https://example.org/"))
            .is_none());
        assert!(scan.complete);
        assert!(scan.browser_surface(true, None).is_none());
        assert!(!scan.complete);
    }
    #[test]
    fn only_a_meeting_path_on_a_trusted_teams_origin_can_identify_a_room() {
        let room = |value: &str| teams_room(&url::Url::parse(value).unwrap());
        let meeting = room("https://teams.microsoft.com/meet/123456?p=synthetic");
        assert!(meeting.is_some());
        assert_eq!(meeting, room("https://teams.microsoft.com/meet/123456"));
        assert_ne!(meeting, room("https://teams.live.com/meet/123456"));
        assert_ne!(meeting, room("https://teams.microsoft.com/meet/789"));
        assert!(room(
            "https://teams.cloud.microsoft/l/meetup-join/19%3ameeting_example%40thread.v2/0"
        )
        .is_some());
        assert_eq!(
            room("https://teams.cloud.microsoft/l/meetup-join/19%3Ameeting_example%40thread.v2/0"),
            room("https://teams.cloud.microsoft/l/meetup-join/19:meeting_example@thread.v2/0?context=example")
        );
        for address in [
            "http://teams.microsoft.com/meet/123",
            "https://teams.microsoft.com.example.org/meet/123",
            "https://user@teams.microsoft.com/meet/123",
            "https://teams.microsoft.com:444/meet/123",
            "https://teams.microsoft.com/v2/",
            "https://teams.microsoft.com/meet/123/extra",
            "https://teams.microsoft.com/l/meetup-join/room%2Felsewhere/0",
            "https://teams.microsoft.com/l/meetup-join/room%zz/0",
        ] {
            assert!(room(address).is_none());
        }
    }

    #[test]
    fn browser_meeting_requires_a_provider_origin_and_meet_room() {
        assert!(matches!(
            browser_surface("meet.google.com/abc-defg-hij"),
            Some((Provider::GoogleMeet, _, _))
        ));
        for url in [
            "https://meet.google.com/landing",
            "https://meet.google.com.example.org/abc-defg-hij",
            "https://meet.google.com@example.org/abc-defg-hij",
            "http://meet.google.com/abc-defg-hij",
            "https://example.org/teams.microsoft.com",
        ] {
            assert!(browser_surface(url).is_none());
        }
        assert_eq!(desktop_provider("zoom-notes.exe"), None);
        assert_eq!(
            desktop_provider("ciscocollabhost.exe"),
            Some(Provider::Webex)
        );
    }
}
