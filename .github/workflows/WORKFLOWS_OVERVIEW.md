# GitHub Actions Workflows

ClawScribe uses one designated local Windows x64 runner for every CI validation
job, application installer, and native Windows diagnostic. There is no hosted
fallback. Its `clawscribe` label and `CLAWSCRIBE_BUILD_RUNNER` repository variable
must identify that machine. The workflow verifies both the registered runner
name and Windows computer name before checking out code. Keep real machine names
in repository settings, never in committed files.

| Workflow | Trigger | Execution and output |
| --- | --- | --- |
| `clawscribe-windows-release.yml` | Manual or reusable call | Frontend checks, Windows installers and packaged-binary acceptance, with optional draft or publication. Can reuse successful native tests for the exact commit from a same-repository push or pull request, or from the merged pull request when its tree is identical. The local Vulkan SDK action reuses a matching SDK or stages it in a per-version folder. |
| `native-library-tests.yml` | Trusted pull request or `main` push on native paths, or manual with a commit SHA (optionally `provision-toolchain`) | Tests the pull request head and skips heads on `release/**`. A `main` push links the pull request's result when the merged tree is identical. Verifies the pinned toolchain, rebuilds the embedded frontend assets, runs the locked native check and runs the unoptimized Rust library suite with debug assertions. |
| `windows-candidate.yml` | `release/**` push or manual | One release workflow job checks the frontend, builds and validates the Windows GPU installers, and stages a draft. |
| `windows-native-loader-diagnostics.yml` | `release/**` push on loader paths or manual | Native Vulkan loader fixture and a manual read-only verification mode. |
| `pr-main-check.yml` | Trusted pull request, `main` push, or manual | Local Windows safety, version, frontend typecheck and helper tests |
| `release-readiness.yml` | Trusted pull request on document-test paths or manual | Isolated reference-document parser and child-process tests. |
| `summary-chunking-tests.yml` | Manual | Isolated chunker tests, knowledge validation, answer evaluation, or build storage inspection. |
| `windows-script-validation.yml` | Trusted pull request or `release/**` push on matching Windows script paths | PowerShell syntax, Vulkan SDK and VC++ runtime fixtures, and repository safety. New runs cancel superseded runs for the same ref. |

The app's library unit tests use Cargo's built-in test profile in `target/debug`.
Installer builds compile and link the optimized program with thin LTO. The
packaged-binary acceptance step runs its `--self-test` against the unpacked
installer. For release reuse, the native test job and its `Run the native library
tests` step must both have succeeded. Workflow dispatch runs are excluded because
the tested commit comes from an input the run lookup cannot verify.

Hosted validation is disabled as a cost policy, including for this public
repository. PR jobs are scheduled only for same-repository branches authored by
an owner, member, or collaborator. Forks and untrusted authors are skipped before
runner allocation. Maintainers must review external changes and transfer the
approved code to a trusted repository branch before local validation. Do not
use `pull_request_target` to execute PR code on the persistent runner.
Require repository-level approval for all external contributors' fork workflows
and do not approve those runs locally; a fork can edit its own job conditions.

The workflow policy tests reject hosted or unresolved runner selections and
require the identity guard independently in every local job before checkout.
Jobs wait when the designated runner is offline; there is no fallback.

The legacy DevTest, cross-platform, and standalone hosted installer workflows
have been retired. Disable their GitHub workflow entries and historical branch
automations that can still launch hosted builds. Do not rerun old hosted refs.

Test builds keep installers and verification metadata in the local checkout's
`frontend/src-tauri/target/release/bundle`. Copy outputs locally before another
build replaces them. Current workflows upload no Actions artifacts or caches.
Draft and published GitHub Release assets require an explicit release request.
Existing artifacts/caches from older workflows require expiration or deliberate
cleanup; removing an uploader does not delete stored resources.

Use **ClawScribe Windows Release** with `check-only=true` for native preflight,
or leave `publish` and `draft-release` false for local test installers. The normal
acceleration feature is `windows-gpu`. Keep build workflows disabled until the
local-only workflow revision and runner variable are configured, then enable only
the supported workflows. A queued job waits for the local runner to come online.

Follow [Windows releases](../../docs/windows-release.md) for prerequisites,
runner configuration, metered spending checks, release identity, updater signing,
and optional real-device capture checks.
