# Detecting calls on Windows

In **Settings → Recording → Call detection**, choose the meeting apps to
watch and select **Prompt me to record** or **Auto-start recording**. Use
**Check now** during a call to see which selected apps the detector
recognizes. Detection starts off on a new installation. An existing Teams
preference applies only to Teams until you select more apps. Automatic stopping
has its own switch and starts off.

To have call detection available after you sign in to Windows, turn on
**Start ClawScribe when I sign in to Windows** under **Settings → Preferences**.
This setting starts off. When enabled, ClawScribe opens in the system tray at
sign-in and uses your existing call detection settings. Open the main window
from the tray icon or by launching ClawScribe from the Start menu.

| Meeting app | Evidence used |
| --- | --- |
| Microsoft Teams | Teams desktop process or a Teams website in a supported browser, with active call controls. |
| Zoom | Zoom desktop process with a meeting-specific exit control, or a Zoom meeting window with its Leave or End button. |
| Webex | Webex desktop process with a leave- or end-meeting button. |
| Google Meet | A supported browser showing a Meet room URL with its leave-call button. |

ClawScribe uses Windows UI Automation locally. Browser detection checks the
address control in the browser interface before inspecting in-call controls.
Chrome, Edge, Brave and Firefox are eligible when their accessibility trees
expose these controls. Button names are compared without regard to case and
without a trailing keyboard shortcut such as "(Ctrl+Shift+H)". The English
Teams labels were observed on Windows. The German labels ("Auflegen",
"Besprechung verlassen", "Verlassen" next to a microphone control such as
"Mikrofon stummschalten") are untested translations: no German Teams client
has been checked, so call detection in a German Teams client is unconfirmed.
App updates, other interface languages, full-screen browser modes, or hidden
toolbars can prevent a match. The check reports provider names. It does not
save browser addresses or inspect the values of web forms.

While detection is enabled, ClawScribe checks about every 12 seconds. The
checks run in the application core, not in the window, so they keep their
schedule while the window is hidden in the tray. It requires a single
identified call before starting a recording and checks the evidence again when
you act on a prompt. Recording uses the selected audio devices, recording mode
and pending calendar title. A calendar selection is optional. Detection
requires no Microsoft sign-in.

With **Prompt me to record**, an actionable panel opens above other windows
while the currently focused app keeps keyboard focus. The same pending
question is available in ClawScribe and as **Record this ... call** in the tray
menu. It clears when the call ends, you answer, another recording starts, or
you change the detection settings. If an automatic start fails or the window
does not answer in time, for example because the saved microphone is not
connected yet, ClawScribe tries again on its own up to three times, after about
10, 20 and 40 seconds (at the next check after each wait), as long as the same
call is still the only one detected and nothing else is recording. Then the
same prompt returns as **Try again** with the title "Could not record the ...
call". A full disk, or a start you asked for yourself, goes to that prompt
straight away.

The settings are kept by the core as well as the window. The first time, the
ones saved by earlier versions are handed to the core, which then keeps its own.

## Joining a Teams invitation from Upcoming

On Home, **Join** opens the meeting link. **Join and record** opens a supported
Teams link from Microsoft 365 or iCalendar and watches for that invitation, including when
call detection is off. Once the link has opened, the request lasts until the
event ends, so waiting in the lobby is covered. Use **Cancel recording request**
on Home to withdraw it. Microsoft sign-out clears a Microsoft 365 request.
Starting a separate recording clears any outstanding request.

ClawScribe checks for active Teams calls before opening the link. An already
active call window is ineligible. A call in a window that was already open
requires confirmation. From 15 minutes before the event starts until it ends,
a new call window starts recording without a further prompt: a browser window
with the same Teams room, or, in the Teams desktop app, which does not expose
the room, the one new call (the click on **Join and record** is the consent).
Earlier, or for a window that was already open, confirm the event shown on
Home, in the recording prompt or in the tray. A different identified room or
several detected calls at once cannot start the requested recording. If the
initial check cannot finish, Teams still opens and ClawScribe offers manual
recording.

The native recorder rechecks the call and saves the selected invitation with
that session before opening the audio streams. It uses the saved audio devices
and recording mode. A separate **Use for next recording** choice stays available
for an ordinary start. Invitees remain unchecked until you review attendance.
A recording started through **Join and record** stops and saves on its own when
its call ends (three consecutive checks, as below), whatever the continuous
detection and automatic stop settings.

## When the call ends

**Stop and save when the detected call ends** applies to a recording started
automatically or through the detector's Record prompt while that switch was
on. Recordings started through **Join and record** always stop this way. After three consecutive completed checks confirm the tracked meeting
window closed or shows a rejoin control, ClawScribe runs its usual stop and
save flow. The same identified Teams room can continue in another window.
When Teams desktop does not expose a room ID, ClawScribe follows a single
active desktop Teams window if it sees no explicit end for the original call.
Back-to-back desktop calls can therefore share a recording if the detector
misses the transition. Use Stop to separate them when needed. After the
library save ClawScribe checks immediately for a new eligible call.

A hidden browser tab or missing toolbar is ambiguous. If the browser window
stays open on a different tab after a call ends, ClawScribe may keep recording
until you stop it manually. An unavailable or locked desktop and a failed
check reset the count. You can stop any recording yourself. Manually started
recordings stay under manual control. Switching detection or automatic
stopping off, deselecting the source, or reloading the application relinquishes
automatic stopping for the current recording, except for a recording started
through **Join and record**, which keeps it until the application reloads.

## Implementation and diagnostics

`get_call_detection_status` checks the selected providers off the UI thread.
It returns opaque call/window identifiers, in-call and ended observations,
and whether the scan completed. Each check looks up only the processes that own
a top-level window instead of listing every process, and searches each
candidate window's accessibility tree once for buttons whose names can matter
(a case-insensitive name filter, with names, enabled and on-screen state read in
the same request). The in-call, ended or neither decision is made from those
names. A rejoin control is looked for only in a window whose call is being
followed. Its CPU cost in Teams has not been measured. The core's monitor
(`teams_detection/monitor.rs`) uses the same scan, decides, and counts three
completed checks before a call is over. The window carries out the start,
because it knows the chosen devices and the calendar title, and reports the
session ID it got. The monitor binds the detected start to that session ID and
stops it itself when the call ends. The recorder checks both the detector
ownership and the ID under its stop guard before stopping capture. The usual
post-processing listener saves the stopped meeting on any page.

**Settings → Diagnostics → Teams detection status** remains available for
troubleshooting Teams window-title and process signals. Its compatibility
commands are `get_teams_detection_config` and `get_teams_detection_status`.
**Check for a call** uses the actual automation detector.

## Windows smoke checks

On the designated self-hosted machine, try a pre-join screen and an active call
for each selected provider. Check that prompt and automatic modes record once,
including from another ClawScribe page and with the window closed to the tray.
In prompt mode, answer once from the tray menu and once from the window. Check that switching browser tabs,
locking the desktop, and hiding call controls keep capture running. Leave
the call with automatic stopping on, then verify the saved microphone and
system audio, transcript, and a second recording. Repeat with a manually
started recording and with automatic stopping disabled.
