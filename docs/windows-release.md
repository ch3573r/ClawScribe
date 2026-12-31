# ClawScribe Windows Releases

The primary release target is the Windows x64 Tauri desktop app. Product name:
`ClawScribe`; identifier: `net.rismondo.openclaw.clawscribe`; installer publisher:
`Rismondo-Net`; MSI upgrade code: `8b6aff03-4baa-5d80-9239-e65d85c288d3`.
Installer targets are NSIS setup and MSI.

## Build Prerequisites

### CPU Portability Gate

The release and native-test scripts source `configure-windows-portability.ps1`.
Rust uses `x86-64-v2`; Whisper's native build keeps AVX2 but disables host-native
tuning and every AVX-512 variant through `portable-ggml.cmake`. Conflicting Rust
CPU overrides fail before compilation. Vulkan and DirectML remain separate
acceleration paths under `windows-gpu`.

The Windows Tauri `beforeBundleCommand` requires a portable release Whisper
CMake cache, which is what the installer links. The native-test helper requires
one in the profile that produced the test executable. Both use
`verify-windows-portability.mjs`. Before building, the native and release
workflows run the script with `--remove-stale` to remove incompatible Whisper
build outputs and their Cargo fingerprints from `debug` and `release` so the
affected build scripts rerun. Locally, run the same command from the repository
root or use a fresh Cargo target directory. This gate verifies build
configuration and does not replace testing on supported CPUs or the
dual-source recording smoke.

### Toolchain

Use Windows with Visual Studio Build Tools 2022 (Desktop development with C++),
a Windows SDK, WebView2, Rust stable/MSVC, Node.js 24.21.0, pnpm 10, PowerShell 7, and
CMake. The workflow pins LLVM 20.1.8 for bindgen compatibility and Vulkan SDK
1.4.309.0 for the `windows-gpu` and `vulkan` paths. Node is pinned to include the
isolated test-runner transport fix; keep process isolation and assertions enabled.
Set `LIBCLANG_PATH` to the
LLVM `bin` directory when needed. Use the versions declared by the checked-out
workflow rather than silently changing the native toolchain during a release.

Each standard `windows-2025` VM provisions the toolchain using
`frontend/scripts/ensure-native-toolchain.ps1` for native checks and the matching
release pins for packaging. Both need Rust with the MSVC target, LLVM 20.1.8,
Vulkan SDK 1.4.309.0 and a loadable Vulkan runtime. The SDK is
recognised by what it contains, never by its folder's name: the headers
(`vulkan_core.h`) must be 1.4.309, `Lib/vulkan-1.lib` must exist and, when
`Bin/vulkaninfoSDK.exe` is present, its file version must be 1.4.309.0. Matching
content is accepted in any folder, and wrong content is rejected even in a folder
named 1.4.309.0. The search covers per-version tool folders
(`CLAWSCRIBE_TOOLCHAIN_ROOT`, the runner tool cache and ProgramData), `VULKAN_SDK`
(process, machine and user) and the default SDK folder (`C:\VulkanSDK`, or
`CLAWSCRIBE_VULKAN_SDK_ROOT`); every candidate and its verdict is printed.

Every workflow that needs the SDK (release builds and, through them, the
candidate workflow, plus the knowledge validation and loader diagnostics) uses the
local `.github/actions/vulkan-sdk` action. It reuses a matching SDK, and otherwise
stages the pinned SDK in its own per-version folder,
`<toolchain root>/vulkan-sdk/<version>` (`CLAWSCRIBE_TOOLCHAIN_ROOT`, else the
runner tool cache, else ProgramData), where later runs find it by content. The
extraction action unpacks into whatever `VULKAN_SDK` names, so
`stage-vulkan-sdk.ps1` first points `VULKAN_SDK` (and `VULKAN_SDK_VERSION`, which
the action prefers over its input) at a fresh `.staging-*` folder, then requires
that the action really used it, that the content is the pinned SDK and that the
inherited SDK's identifying files are unchanged before renaming the folder into
place. An existing per-version folder with other content stops the run and is
never overwritten or deleted; remove it manually. Only the staging folder is ever
deleted, after checking its name, its parent and that it holds no link. The
runner's own SDK is never written.

The native tests install missing components on the disposable VM. The
workflow installs the signed Vulkan runtime only if the loader is missing.

To check a runner's toolchain without changing it, start **Windows Vulkan runtime
validation** manually with `verify-only` (any branch or commit; it needs no pull
request). It runs on the clean hosted image with read-only repository access and
only verifies: `ensure-native-toolchain.ps1`, the SDK search without installing
(the verdict for every candidate is printed and added to the job summary) and the
loader probe. A clean image without these pins will report them missing. It installs, extracts, stages, builds and tests nothing.

```powershell
rustup target add x86_64-pc-windows-msvc
cargo build -p llama-helper --release --locked --target x86_64-pc-windows-msvc
New-Item -ItemType Directory -Force frontend/src-tauri/binaries | Out-Null
Copy-Item target/x86_64-pc-windows-msvc/release/llama-helper.exe frontend/src-tauri/binaries/llama-helper-x86_64-pc-windows-msvc.exe -Force
```

Run those commands from the repository root. The local release script requires
this prebuilt helper; it does not compile it for you. It stages the sherpa
runtime. Optional provider tools are installed on request after setup. For installer builds, run
`bash frontend/scripts/build-encoder.sh` from the repository root in an MSYS2
UCRT64 shell with make, diffutils, mingw-w64-ucrt-x86_64-nasm and
mingw-w64-ucrt-x86_64-gcc. The release workflow uses the same recipe on a rebuild.
The script verifies the two upstream sources, builds and tests the encoder
with synthetic files and stages the source archive. The packaging script
requires its checksum to match the staged executable. It also collects
package notices from the locked Cargo graph and the frozen pnpm installation.
The development fallback encoder must never be shipped in its place.

Install the Visual Studio 2022 or 2026 C++ toolset's x64 redistributable files on the
build machine. The staging script resolves the installed toolset's
`VCToolsRedistDir` or uses `vswhere` to find Visual Studio and its versioned
`VC/Redist/MSVC` folders. A missing directory or DLL fails preflight and
packaging. The script checks each file's Microsoft Authenticode signature and
records its file version.

## Local Validation And Packaging

From `frontend/`:

```powershell
.\scripts\build-windows-release.ps1 -CheckOnly
.\scripts\build-windows-release.ps1
```

The default feature set is `windows-gpu`: Whisper Vulkan plus DirectML for the
supported ONNX/sherpa paths. `-Feature cpu`, `directml`, `vulkan`, `cuda`, and
`openblas` are explicit alternatives and need their own prerequisite checks.

The validation path runs locked Rust checking, frontend typechecking, frontend
tests, and the native library tests described below. Packaging
checks the frontend, builds installers, requires both
current-version formats, and writes build identity and SHA-256 checksums. A
failed native command must stop the script. These checks do not exercise a real
microphone, meeting application, or graphical installer interaction.

The local script resolves the Cargo target directory through `cargo metadata`;
its bundle root is `<cargo-target-directory>/release/bundle`. Do not assume the
member crate has its own target directory. The GitHub workflow normalizes its
artifacts into `frontend/src-tauri/target/release/bundle` before upload.

Use this release script for standalone Windows installers. It and the release
workflow apply the same Tauri config overlay, which maps the staged VC++ DLLs
to the installation root in both formats.

## Windows Runtime Prerequisite

### Microsoft Visual C++

Releases through 0.66.1 required the Microsoft Visual C++ 2015–2022 x64
Redistributable to be installed. Starting with 0.67.0, NSIS and MSI install
`msvcp140.dll`, `msvcp140_1.dll`, `vcruntime140.dll`,
`vcruntime140_1.dll`, and `vcomp140.dll` beside the ClawScribe executable and
its top-level sidecars. The first four come from `x64/Microsoft.VC143.CRT`.
OpenMP's `vcomp140.dll`, required by the local summary helper, comes from
`x64/Microsoft.VC143.OpenMP`. Windows 10 and 11 supply the Universal CRT.
Both installers ship the signed DLLs directly, so VC++ setup needs no download
or elevation.

### Vulkan

The `windows-gpu` and `vulkan` builds delay-load `vulkan-1.dll`
(`/DELAYLOAD:vulkan-1.dll`, set in `frontend/src-tauri/build.rs`), so the
loader is not in the executable's normal import table and the app starts on a
PC without it. Before Whisper can load a model, a supervised child checks the
System32 Vulkan loader and enumerates at least one device with Whisper's Vulkan
backend. The first check can take up to 15 seconds. A missing device or a
probe crash keeps Whisper unavailable until restart. After a timeout or start
failure, ClawScribe can retry twice, at least 30 seconds apart. If the loader or
driver is unavailable, Home and Settings report that Whisper cannot start.
Parakeet and Nemotron remain available. To confirm a build,
`dumpbin /imports clawscribe.exe` must list `vulkan-1.dll` only under the delay-load section.

To use Whisper on such a PC, install or update the supported GPU driver and
restart ClawScribe. Whisper requires both the loader and a compatible device.
The installer does not install a GPU driver or the Vulkan runtime for you.

Extracting the Vulkan SDK supplies headers, libraries, and build tools; it does
not run its bundled `Helpers/VulkanRT.exe`. The release workflow explicitly
runs the signed runtime installer and verifies the loader before building.
This supplies the build machine's loader prerequisite; it does not establish
GPU availability or performance.

From the repository root in **64-bit PowerShell 7**, probe without installing:

```powershell
.\frontend\scripts\ensure-windows-vulkan-runtime.ps1
```

On a development/build machine with the pinned SDK staged and `VULKAN_SDK` set,
opt in to installation (administrative permission may be required):

```powershell
.\frontend\scripts\ensure-windows-vulkan-runtime.ps1 -InstallFromSdk
```

The helper requires a valid LunarG Authenticode signature, checks the installer's
exit code, and verifies the loader export. Native-test invocation itself only
probes and never installs prerequisites implicitly. Installing a loader does
not establish a compatible GPU, successful inference, or live audio capture.

## Native Windows Unit Tests

From the repository root, after staging the required sidecars:

```powershell
.\frontend\scripts\stage-sherpa-runtime.ps1 -TauriRoot frontend/src-tauri -Runtime directml
.\frontend\scripts\test-windows-native.ps1 -Features windows-gpu
```

The app build must first stage `frontend/src-tauri/binaries/ffmpeg-x86_64-pc-windows-msvc.exe`.
The test helper fails immediately if that file is missing, then copies it beside
the test executable as `ffmpeg.exe`. Recording tests use this build-staged encoder
without relying on PATH or downloading an encoder at test time.
The Windows app also requires its bundled encoder beside the executable.
A missing encoder is fixed by repairing the ClawScribe installation.

The helper builds the app library tests in Cargo's built-in test profile under
`target/debug`, with optimization disabled and debug assertions enabled. It
disables incremental code generation and uses line-table debug information for
that compilation. Code that exists only in an optimized build (the branches
behind `cfg(not(debug_assertions))`, and wrapping instead of panicking integer
overflow) is therefore exercised by the installer build and the packaged
acceptance, not by these tests. It loads the same staged sherpa/ONNX DLL set used by the
installer and rejects missing DLLs, zero matched tests, and failing results.
Required suites cover summary providers and sidecar exchanges, meeting memory and source invalidation,
audio cancellation and model switching,
transcript preservation and paging, credentials, Microsoft export persistence,
and updater selection. It also runs the local summary helper protocol, sampling,
and stop-sequence tests in the release profile. Recording suites cover partial
audio finalization, checkpoint fallback, capture gaps, transcript snapshot
failures, duplicate saves, outcome migrations and acceleration selection. Tests
run serially where they share native resources.
It does not perform live capture, GUI interaction, or model-quality benchmarking.
The workflow runs the full non-ignored library suite in the runner's service session.
It also runs the ignored Hosted Whisper FFmpeg fixture explicitly and records
the compile, suite and fixture times in the job log and step summary.
Tests that require a real audio output device are explicitly ignored; run those
with `--ignored --exact` in an interactive session with the required hardware.

### Capture smoke

For audio changes, run the capture smoke on a Windows PC with a microphone and
an output device, from the repository root:

```powershell
.\scripts\capture-smoke.ps1 -ModelFolder <Parakeet model folder> [-Seconds 1800]
```

It builds the library tests, places the staged encoder and runtime DLLs beside
the test executable as the native tests do (build the app once first), and runs
the ignored test `audio::capture_smoke::real_devices`. A mock app with
its own temporary data folder, library and recordings folder starts a live
recording of the default microphone and default output through the production
start path. Windows speech synthesis plays fixed German and English sentences,
with short replies and pauses of a few seconds, to the default output (about
75 seconds; a longer run repeats them). The test stops through the production
Stop, waits for the background audio save and prints one report, also written as
`capture-smoke-report.json` in a `clawscribe-capture-smoke-*` folder under the
temporary folder. It fails when the recording does not start, Stop does not
return in time, the audio file is missing or more than one second shorter than
the recorded length, the raw capture remains after a saved file, the meeting is
missing from the temporary library, or one second or more of audio was lost.
Recognised sentences are reported without failing. Device names appear only as
hashed labels. It does not touch the installed app, its data folder, meeting
library, credentials, autostart or shortcuts; delete the temporary folder after
reading the report. Its dry mode, `dry_run_without_devices`, runs the same checks
on the synthetic fixture in the normal suite.

Trusted pull requests and pushes to `main` that touch native code, build
inputs or the native workflow run **Native library tests**
(`native-library-tests.yml`). Pull request runs test the head commit. When a merge
leaves `main` with exactly the tree its pull request tested, the run on `main` links
that result instead of repeating the suite, and a release build of the merge commit
accepts it too. A different tree, a direct push or a failed lookup runs the suite.

Every `release/**` push, including a packaging-only retry, starts native tests
on a separate Windows runner while **Stage Windows release candidate** builds
installers. The duplicate PR event skips the native job. After packaging,
the release runner looks for a passing result. If the other job is still
running, failed, or has no eligible result, the release runner executes
the suite itself. Packaged acceptance always checks the actual installers.

On regular PRs, changes limited to resource preparation or packaged
acceptance use **Windows script validation**. Encoder hash reader changes
also run the native workflow because it verifies restored source archives.
The script job checks a Git Bash checksum archive with the PowerShell reader. On `main`, a short
Git comparison skips compilation when no native inputs changed. A missing
base or a failed comparison runs the suite. A release merge can reuse its
branch's successful push when the PR head and merged tree match.

The native job uses the release preflight's own staging
and test entry point, `build-windows-release.ps1 -Feature windows-gpu -CheckOnly
-NativeOnly`: locked cargo check, sidecar and runtime staging, then every
required group above. `-NativeOnly` skips the frontend typecheck and tests,
which **Validation Check** already covers. It still installs the frontend
dependencies from the lockfile and rebuilds the exported frontend assets
(`frontend/out`, which the native build embeds) from the checked-out commit,
after deleting the old folder, so a stale build left on the runner is never
compiled in.

`self_test::tests` runs in the full library suite. Besides unit tests of the
command line, the profile isolation checks, the bundled-template list and the
package-layout checks, it runs the same code as the packaged self-test on a
temporary profile, with no encoder and no packaged executable: it builds a
database from the older migrations (once from the legacy schema and once from a
recent schema seeded with non-secret rows), upgrades it through the production
open path, imports a synthetic WAV and transcript, produces a summary through the
provider path against a loopback stub, closes the database and reopens it. The
package layout, packaged encoder and interrupted-recording recovery need the
packaged executable and are covered only by the release-time acceptance below.

The job checks free space before compiling.
`limit-native-test-cache.ps1` keeps the two newest `app_lib-*` test executables
in each of `debug/deps` and `release/deps`. It checks for links before removing
older executables and their `.pdb` and `.d` files. It fails early with a plain
message when the volume that holds the Cargo target folder, or the checkout's
volume, has less than 12 GiB free (network and removable volumes are refused).
Libraries, models, sidecars, installers and source are not touched. The release
workflow runs the same script before it builds installers and after its own
native tests. Nothing is uploaded to Actions
storage or cache. Manual dispatch requires an immutable commit SHA, like the
other manual validation.

## Packaged-Binary Acceptance

The installer build produces the optimized program with thin LTO. After the
installers and native tests, `frontend/scripts/test-packaged-acceptance.ps1`
runs the packaged program's `--self-test` before build metadata is written. It
requires a GitHub-hosted runner and performs these checks.

1. unpacks the NSIS and MSI payloads into new temporary folders with 7-Zip.
   Before running ClawScribe, it checks that the five x64 VC++ DLLs are beside
   the application in both packages and audits normal and delay-loaded VC++
   imports across every native payload file, including the runtime DLLs.
   The MSI check reads the cabinet file names and install directories from the
   Windows Installer database. No installer is run;
2. runs the packaged executable twice, in two separate processes, as
   `--self-test run <profile>` and `--self-test verify <profile>`. The profile is
   a new folder inside the temporary folder. The run phase refuses a profile that
   is not new or empty (so a stale marker or planted file is never reused), is a
   link, is not absolute, or overlaps the application's own data folders, and
   marks the folder with a random run id. The verify phase refuses a folder
   without that exact marker, a folder that contains any link, and saved state
   with another run id or a path outside the profile; it never creates a missing
   database. Reports and state are written only as new files. The database is
   opened through an isolated path that skips the credential-store step;
3. runs the executable against unsafe input and requires the exact exit code and
   an untouched folder: a command line without a phase or profile, an unknown
   phase, an extra argument (all exit code 2), a relative path, a non-empty
   folder, a folder with only a stale marker, an unmarked folder for verify, a
   forged marker and a profile that contains a junction (all exit code 4, with
   nothing written through the junction). Exit codes are 0 passed, 1 a check
   failed, 2 unusable command line, 3 runtime or report setup failed, 4 profile
   folder refused;
4. deletes everything it created, only after checking the folder name and that it
   holds no links. `-KeepWork` keeps it for inspection. A cleanup failure is
   reported after, and never replaces, the first failure.

The Actions log and summary hold fixed check names, pass or fail, exit codes
(a crash shows its hexadecimal code even with no report), counts, and the
packaged filenames involved in missing VC++ imports. Absolute paths and the
application's output stay out of the log. The work folder must be on a fixed
local drive with 3 GiB free.

The self-test is a headless mode of the shipped executable (`self_test.rs`). It
starts before any window, plugin, single-instance guard or logger, so it never
opens the interface, forwards to a running copy, or reads the user's own
profile, credential store, settings, templates or providers. It needs no
network. A failed check fails the release build; each check is printed and
recorded in `self-test-report-<phase>.json` inside the profile.

What it checks (all against synthetic data):

| Check | What is exercised |
| --- | --- |
| `package_layout`, `packaged_encoder` | Sidecars, runtime libraries (DirectML in DirectML and Windows GPU builds), every bundled summary template (equal to this build's copy and parseable), and the application license and notices sit where the installer puts them, and the packaged encoder runs. The check never falls back to a PATH or downloaded encoder. The resource locations follow `tauri.conf.json`; the first acceptance run on the runner confirms them against a real unpacked installer. |
| `migration_upgrade` | A database built from the older migrations with synthetic meetings, one migration stamped with the other line-ending checksum, then opened through the production path without the credential-store step: pre-migration backup written, drift repaired, every embedded migration applied, the newest tables and columns present, legacy rows intact, integrity check passes. |
| `recording_recovery` | A synthetic interrupted recording (capture chunks, marker, snapshot) is found by the recovery scan and recovered to compressed audio by the packaged encoder, then decoded and checked for length and level. |
| `import_fixture` | A synthetic WAV and the recovered compressed audio are validated and decoded; an imported meeting with transcript lines is saved. |
| `summary_stub` | The production summary path (provider call, prompt assembly, output checks) runs against an offline loopback stub, and the result is saved. |
| `state_saved` | The state the second process reopens was written as a new file. |
| `persistence_reopen`, `database_integrity`, `recovered_audio_persisted` | In a second process: the legacy meeting, imported transcript and summary survived, migrations are complete, the integrity check passes and the recovered audio (a path inside the profile) still decodes. |

What it does not check, and what therefore remains manual (see the acceptance
list below): microphone and system-audio capture, device changes and sleep/wake,
speech models and transcription quality (no model is installed on the runner),
import through a transcription engine, real summary providers and note quality,
the graphical interface and keyboard behaviour, running the installer
(interaction, upgrade over an existing installation, Windows security prompts),
the updater, and long sessions on the target notebook. Passing it does not
establish stable readiness.

To rerun it against existing installers on the runner (set
`EXPECTED_BUILD_RUNNER` to the configured name first):

```powershell
.\frontend\scripts\test-packaged-acceptance.ps1 -Installer "<NSIS setup path>" -MsiInstaller "<MSI path>"
```

## Reusing signed Windows dependencies

On fresh hosted runners, `frontend/scripts/restore-windows-dependencies.mjs`
checks llama-helper, Sherpa DirectML and the encoder independently. The pin
identifies an existing ClawScribe x64 setup by release version and SHA-256.
CI fetches that setup and its signature from the current repository, checks the
digest and the updater signature against the app's public key, then extracts
only the matching files with 7-Zip. It never runs the installer. No additional
releases, Actions artifacts or cache uploads are needed.

- Helper inputs include the helper tree, workspace build settings, Rust pin,
  portable CPU settings and lockfile except the app's own version number.
- DirectML uses the versioned Sherpa staging directory only when its build
  script and crate declarations match. CPU builds keep their normal staging.
- FFmpeg travels with its original corresponding source and toolchain notices.
  CI verifies the executable against the archive and runs the same license,
  codec and segmentation checks as a fresh build. Packaging checks the pair
  again before bundling and regenerates dependency notices for the current app.

Changed inputs or an unavailable release use the normal build path. A digest,
signature or source mismatch fails the job. The restore step reports each
decision. `BUILD-METRICS.json` records which dependencies came from the pin.
Local builds remain independent of this download.

To refresh the pin after a signed release, verify the release assets and
review the tagged build recipes, toolchain and dependency versions. Compare
them with the current tree, including any changes to workflow build flags.
Use `node frontend/scripts/restore-windows-dependencies.mjs --fingerprints`
at the repository root to compute the input hashes. Update the version,
installer digest, Sherpa version and hashes together only for equivalent
inputs. Leave a changed component ineligible until a reviewed release
contains its rebuilt files. Verify a fresh restore and the source path.

## GitHub Actions

**Native library tests** runs on trusted pull request heads, native
changes pushed to `main` and all `release/**` pushes. Release branches use the push
result instead of running the same job for the pull request.

**ClawScribe Windows Release** is the manual/reusable build workflow. Use standard GitHub-hosted runners for public CI. Frontend validation runs
on Ubuntu and native checks and packaging run on Windows. Do not select paid
runners or upload Actions caches or artifacts. Preserve trusted PR conditions.
Only manual local-provider QA may target a separately enabled, guarded machine.
Jobs check runner type and public visibility before checkout. Keep external
fork workflow approvals enabled. The optional answer evaluation needs both
`CLAWSCRIBE_LOCAL_QA=true` and an isolated runner identified by
`CLAWSCRIBE_BUILD_RUNNER`. Leave it disabled when no such machine is available.

Restrict the `windows-release` environment to main and reviewed release refs.
The build must match the dispatch commit. Keep the existing updater key and
never place signing material in a pull request or upload it as an artifact.

Important inputs:

| Input | Meaning |
| --- | --- |
| `build-ref` | Optional exact SHA of the dispatched ref. A mismatch fails before signing. |
| `feature` | `windows-gpu` for the normal Windows GPU build. |
| `check-only` | Validate without producing installers. |
| `publish` | Publish to the stable release channel after automated checks pass. |
| `draft-release` | Stage unpublished release assets for verification. Mutually exclusive with `publish`. |

Normal test builds leave both `publish` and `draft-release` false. Outputs expire with the VM.
Draft builds upload to an explicitly requested draft GitHub Release instead.
**Summary chunking regression tests** runs only on manual dispatch. The same
workflow provides knowledge validation and optional local provider evaluation.
Stable builds publish release assets and advance the `latest` update channel.
The workflow tests the encoder's MP3 segmentation and timestamps
and verifies the archive against the executable after building or restoring it.
It then stages the helper, verifies icons, runs frontend
checks and creates both installers. Native tests and packaged acceptance
must pass before staging release assets. A `windows-gpu`
build can reuse **Native library tests** from a successful same-repository push
or pull request for the exact build commit, provided the job and its `Run the
native library tests` step both passed. Trusted PRs and release pushes also
require a successful **Local summary helper tests** job and its **Run helper
tests from source** step. This compiles and tests the helper on a second
standard Windows runner while the app builds. Main, manual validation and
release fallback runs keep the helper tests inline. Dispatch runs are excluded because the API cannot
verify the commit supplied as an input. `BUILD-METRICS.json` links a reused
run. Without an eligible result, the release runs the suite. Check-only runs
and synthetic MAI measurements always run their own tests.

**Stage Windows release candidate** runs on `release/**` pushes and can be run
manually. Its single `stage` job calls the Windows release workflow to typecheck
and test the frontend, build and validate Windows GPU installers, and stage a
draft. A new push cancels the previous run on that ref.

**Release readiness** runs the isolated reference-document parser and
child-process tests on manual dispatch or a trusted pull request that touches
the document modules, the test harness or the workflow. The path filter also
includes `knowledge/document_contract_tests.rs`, which the harness compiles, and
`frontend/src-tauri/migrations/**`, which its tests embed with SQLx.

**Windows script validation** uses the same path filters for trusted pull
requests and `release/**` pushes. A new run cancels a superseded run for the
same ref. **Windows Vulkan runtime validation** runs on `release/**` pushes
that touch the loader script or its workflow, and on manual dispatch.

Only run workflows from refs with the current runner policy.

### GitHub Storage And Spending

The current workflows do not upload Actions artifacts or caches. Source archives
are available from GitHub by commit, so readiness checks do not upload duplicate
source archives. Existing artifacts and caches from earlier runs remain until
expiration or deliberate cleanup; changing a workflow does not delete them.
Release assets remain the explicitly requested distribution path.

Check the account and organization billing pages separately. Set metered-product
budgets to zero with usage blocking when no overage is intended, and inspect
Actions storage, Codespaces (including stopped instances and prebuilds), Packages,
Git LFS, larger runners, AI-credit budgets, and paid subscriptions. An online local
runner does not establish that unrelated GitHub products are free. Account billing
and some resource inventories require permissions beyond repository access.

See [GitHub Actions billing](https://docs.github.com/en/billing/concepts/product-billing/github-actions)
and [budgets and alerts](https://docs.github.com/en/billing/concepts/budgets-and-alerts)
for current allowances and blocking behavior.

## Release Identity And Notes

Land implementation changes before metadata-only release preparation. Keep the
application version aligned in `frontend/package.json`,
`frontend/src-tauri/Cargo.toml`, `frontend/src-tauri/tauri.conf.json`, and the
application entry in the workspace `Cargo.lock`. Do not upgrade dependencies as
an incidental release step.

Use a `## <source-version>` section in `CHANGELOG.md`. The workflow extracts that
section into release notes. Notes must describe changes since the previous
published tag, not everything in the product. Distinguish prompt changes from
measured model quality, helper tests from native integration tests, and updater
signatures from Authenticode signing. Record remaining validation explicitly.

An existing version tag on a different commit is a stop condition. Never move
an already published tag or replace its installers with a different build under
the same version. Keep `BUILD-METADATA.txt` tied to the actual build commit. If
subsequent documentation changes are not rebuilt, identify the documentation
commit separately instead of relabeling the binaries.

## Artifacts And Signing

For source version 0.75.0-preview.2, installer filenames are:

```text
ClawScribe_0.75.0_x64-setup.exe
ClawScribe_0.75.0_x64_en-US.msi
```

Published installers include detached Tauri updater signatures (`.sig`).
Release bundles also include `SHA256SUMS.txt`, `BUILD-METADATA.txt`, and
`BUILD-METRICS.json`; updater-capable releases include `latest.json` containing
the NSIS URL and its Tauri signature. Verify that the assets exist and are
nonempty, their checksums match, and metadata identifies the expected commit
and version before publication. A workflow status is not a substitute for
checking the uploaded assets.

`BUILD-METADATA.txt` records the file version of each staged VC++ DLL. The DLLs
retain their Microsoft Authenticode signatures.

Both the local script and workflow write bundle-relative checksum paths,
including `nsis/` and `msi/` directory prefixes. For a flat download from GitHub,
place the installers in the subdirectories named by the checksum entries, or
verify each downloaded asset against its corresponding hash explicitly. Run
the following from the directory matching those entries:

```powershell
Get-Content .\SHA256SUMS.txt | ForEach-Object {
    $parts = $_ -split '\s+', 2
    if ($parts.Count -ne 2) { throw 'Malformed checksum entry' }
    $actual = (Get-FileHash -Algorithm SHA256 -LiteralPath $parts[1]).Hash.ToLowerInvariant()
    if ($actual -ne $parts[0]) { throw "Checksum mismatch: $($parts[1])" }
}
```

To check a staged draft end to end, download its assets into one directory and
run the release verifier from the repository root. Find the draft's numeric
release id with `gh api repos/<owner>/<repo>/releases`; the tag endpoint hides
drafts.

```powershell
node scripts/verify-release-assets.mjs --dir <assets> --version <x.y.z> --commit <full commit sha> --repo <owner>/<repo> --release-id <id>
```

It confirms that the expected assets are present, that `SHA256SUMS.txt` and the
digests GitHub reports match the files, that `BUILD-METADATA.txt` and
`latest.json` name the version and commit, and that both installer signatures
verify against the updater public key pinned in `tauri.conf.json`. It prints
every check and exits nonzero if any fails. Omit `--release-id` to verify the
local files only. Passing the verifier does not replace the acceptance checks
below.

Use the full source version for `--version`, including any prerelease suffix.
The release tag retains that suffix. Installer filenames and the filename in
`latest.json` use the numeric runtime version: installed preview updaters derive
that exact filename when discovering candidates. The verifier rejects a
suffixed-only layout even when its checksums and signatures are valid. It also
checks the numeric installer/runtime version in build metadata and `latest.json`.
Existing suffixed public download aliases may remain only when their bytes are
identical to the canonical installer or signature. The supplied GitHub release must
use the corresponding `v<source-version>` tag. Signature verification also
requires the Minisign trusted-comment prefix accepted by installed updaters.

Authenticode and updater signing are separate. `DIGICERT_KEYPAIR_ALIAS` enables
the optional DigiCert signing script. Without it, installers are not
Authenticode-signed and Windows may display an unknown-publisher/SmartScreen
warning. Do not describe an updater-signed installer as Authenticode-signed.
Never bypass an unexpected signature or checksum mismatch.

Tauri updater signatures require `TAURI_SIGNING_PRIVATE_KEY`; draft/stable
staging that generates updater metadata fails when the expected signature is
missing. Do not publish an empty signature to work around that failure.

## Repository transfer

The bridge checks `Rismondo-Net/ClawScribe` first and retries failed checks
against `ch3573r/ClawScribe`. A successful check with no update is final.
Preview API redirects are disabled. The installer must match the release tag,
numeric version and Windows setup name at one of these two exact locations.
When the destination serves an old manifest, the app downloads the matching
asset there and still verifies its signature. An available stable update
survives a failed preview check.

Ship this bridge from the original repository before transfer. Preserve the
updater key, app identifier and MSI upgrade code. Keep the old URL free for
GitHub redirects. Older clients that miss the bridge may require a manual
installation. Test discovery and signature verification on both channels
before and after the move. Keep the repository public.

## Update Channels

Stable releases are the default. The app checks the latest non-draft,
non-prerelease release's `latest.json`. Users can enable **Include prereleases**
in Settings > General > Updates or About. The Tauri-owned `updater.json` store
persists the channel for both manual and automatic checks. When automatic
checks are enabled, the main webview checks shortly after launch and retries
hourly while the app is running, including while hidden in the tray. Successful
checks are cached for 24 hours and concurrent requests share one check per
channel. Installation requires a user action.

The preview channel considers the stable update and the newest eligible Windows
x64 release in GitHub's 100 most recent release entries. It compares the
full source version compiled into the app against the full release tag using
semantic version precedence. The higher of the installed version and any
available stable release is the minimum a preview must beat. Drafts,
incomplete asset uploads, empty assets, and releases without the Windows setup
and updater manifest are excluded. Discovery uses GitHub's public API without
credentials, with bounded response size and timeouts. Rate limits and network
failures are shown for manual checks and remain retryable.

The Rust checker owns endpoint selection. It validates preview manifest identity
and installer location, then returns a Tauri updater resource to the shared UI
service. The dialog installs that exact checked release without a second stable
check. Both channels use the existing pinned updater public key and Tauri's
signature verification. Changing channels invalidates cached and in-flight
results; leaving previews never downgrades an installed build. The native
application downloads and signature-checks the installer itself (at most 1 GiB,
held in memory, never handed to the page) and keeps the verified bytes until the
install step, so a page reload cannot change what is installed. An update can
install once recording, transcription, speaker detection, indexing, summaries,
saved answers and Microsoft 365 or Confluence exports finish. Work can start
during the download. ClawScribe flushes pending meeting title and summary edits
after the download and waits for the core to acknowledge them. A failed save or
newly active job stops installation. The native hand-off checks for pending
drafts again while holding the same exclusion as meeting writes.
The exclusion is held by the native
application for the whole installer hand-off and released if the installer
fails, so it cannot be stranded by a reload. Device security policy still applies
to the installer; selecting a channel does not bypass Windows security blocks.

To distribute a preview, stage a draft, verify its assets, then publish it as a
GitHub prerelease without marking it latest. The workflow's direct `publish`
path remains the stable channel.

The release workflow verifies the numeric installer names, manifest URL,
checksums and pinned-key signatures before uploading a draft or stable release.
Check discovery against the installed client's rules, not only the manifest's
version. A newer valid manifest can still be invisible if the required installer
filename is absent from the public release feed.

Public prereleases remain outside the stable channel. Apps released before the
opt-in feature need a stable update or manual installation to gain it. Do not
promote a candidate to stable solely because it compiled.

For example, `0.75.0-preview.1` can update to `0.75.0-preview.2`, then to
`0.75.0` stable. Each build has its own tag and signed installer. The numeric
Windows version, setup filename and `latest.json` version stay at `0.75.0`.
The URL must name the exact tag selected from the feed. Keep the Cargo package
version intact when setting the numeric Tauri installer version.

Use a higher numeric version than the last published stable release. Older
clients that compare only numeric versions need a numeric bump or a manual
installation to cross into this update scheme. Windows deployment tools that
compare only MSI ProductVersion cannot distinguish these previews. Use the
in-app NSIS updater or deploy the intended package explicitly.

<a id="required-real-device-acceptance"></a>

## Optional real-device checks

These checks are recommended for audio changes, not a publication gate.
Native tests, packaged acceptance, updater signing and artifact integrity checks
remain required. Public prereleases do not advance the stable updater.

None of the items below is covered by the scripted packaged-binary acceptance or
the native library tests; they need a person, real devices and the target
notebook. Record each as passed, failed or not run for the exact build. Item 4
and the two-hour comparison in item 6 are separate, long checks.

Use a separate test profile or a backed-up installation; do not delete meeting
data to test installation. Record the application commit, engine/model, Windows
version, audio devices, and result without publishing private meeting content.

For a VC++ packaging change, install and launch each format on a clean Windows
machine or VM without the system-wide VC++ Redistributable. Keep the normal
WebView2 and GPU loader prerequisites available. Exercise the local summary
helper as well as the main app.

1. Install the candidate. Start a recording that captures microphone and remote
   system audio. Verify both sources in the saved playback, stop cleanly, and
   start a second recording. Test the active `cpal`
   revision in `Cargo.lock`; a mock or unit test does not verify device capture.
   The [installed dual-source harness](installed-capture-smoke.md) exercises
   this short capture on isolated virtual endpoints and records the exact build,
   both saved-audio markers and Stop timings.
2. Verify retained meeting files, transcript playback, speaker-label editing,
   visible save failure/retry behavior, keyboard focus, scaling, and live-follow
   interruption/recovery. Test upgrade without losing existing meetings.
3. Generate notes from the recording using the intended provider. Check factual
   decisions/actions against the transcript, including names, negation, numbers,
   uncertain points, and missing owners/deadlines. Do not require invented action
   items when none were agreed.
4. Run a sustained Teams/Webex session on the target notebook with its normal
   workload. Observe RAM, transcription backlog, CPU contention, and stop time;
   include device changes, sleep/wake, and failure recovery in acceptance testing.
   Run the [capture health and call ownership scenarios](installed-capture-smoke.md#capture-health-and-call-ownership)
   on that exact candidate.
5. For the meeting-memory preview, use an isolated profile with invented English
   and German meetings. Check keyword retrieval offline before any model
   download, semantic fallback and downloaded-model retrieval, and visible
   provider-failure/retry behavior. Verify explicit scope and legacy history,
   grouped/range and preceding-question citations, a source beyond the first
   transcript page, same-meeting repeat navigation, missing/stale/historical
   sources, keyboard focus, dark/light/accent and narrow layouts, and saved-audio
   playback at the verified offset. These installed checks remain pending when
   only helper and native resolver evidence is available; they do not block a
   clearly labeled preview under the policy above or establish stable readiness.
6. For the Live assistance preview, verify off-default remembered transcript
   sharing and independent document consent/selection, audio-only and Built-in
   AI guidance, finalized timestamps and incomplete status, provider failure,
   Cancel, navigation, repeated Stop and a second recording. Confirm temporary
   replies disappear at first Stop and cannot enter the next session. Compare
   a release-like two-hour microphone/system-audio recording with assistance
   enabled to a comparable disabled baseline, recording engine/model/language/
   backend, memory trend, transcription elapsed time/backlog, search/answer
   times, Stop timing, saved playback and second start. Accept only with no
   assistance-induced capture gaps or unbounded memory and no Stop wait on
   assistance backlog. Exact-build installed and two-hour checks remain pending
   when only fixture/helper/native tests exist.

Optional hosted-provider verification is documented in
[hosted-transcription-smoke.md](hosted-transcription-smoke.md).
