# GitHub Actions Workflows

Use standard `ubuntu-24.04` for frontend validation and `windows-2025` for native jobs.

| Workflow | Trigger | Execution and output |
| --- | --- | --- |
| `clawscribe-windows-release.yml` | Manual or reusable call | Frontend checks, Windows installers and packaged-binary acceptance, with optional draft or publication. Can reuse successful native tests for the exact commit from a same-repository push or pull request, or from the merged pull request when its tree is identical. The local Vulkan SDK action reuses a matching SDK or stages it in a per-version folder. |
| `native-library-tests.yml` | Native changes on trusted PRs, every `main` or `release/**` push, or manual with a commit SHA | Runs alongside packaging for every release push and skips its duplicate PR event. On `main`, checks for changed native inputs and reuses a passing PR or release push result for an identical tree. Otherwise rebuilds the embedded frontend and runs the locked native check and Rust library suite with debug assertions. |
| `windows-candidate.yml` | `release/**` push or manual | One release workflow job checks the frontend, builds and validates the Windows GPU installers, and stages a draft. |
| `windows-native-loader-diagnostics.yml` | `release/**` push on loader paths or manual | Native Vulkan loader fixture and a manual read-only verification mode. |
| `provider-versions.yml` | Mondays at 07:17 UTC or manual | Compares the three managed Windows CLI versions with vendor metadata. A newer release or failed lookup fails the run for [maintainer review](../../docs/auth/provider-updates.md). |
| `pr-main-check.yml` | Trusted pull request, `main` push, or manual | Repository safety, version, offline provider version comparisons, frontend typecheck and helper tests |
| `release-readiness.yml` | Trusted pull request on document-test paths or manual | Isolated reference-document parser and child-process tests. |
| `summary-chunking-tests.yml` | Manual | Isolated chunker tests, knowledge validation, or optional local answer evaluation. |
| `windows-script-validation.yml` | Trusted pull request or `release/**` push on matching Windows script paths | PowerShell syntax, Vulkan SDK and VC++ runtime fixtures, and repository safety. New runs cancel superseded runs for the same ref. |

The app's library unit tests use Cargo's built-in test profile in `target/debug`.
Installer builds compile and link the optimized program with thin LTO. The
packaged-binary acceptance step runs its `--self-test` against the unpacked
installer. For release reuse, the native test job and its `Run the native library
tests` step must both have succeeded. On PRs and release pushes the parallel
helper job must also pass its source tests. Both workflows can restore
unchanged dependencies from a pinned, signature-verified ClawScribe setup.
Workflow dispatch runs are excluded because
the tested commit comes from an input the run lookup cannot verify.

Trusted pull requests use fresh VMs with no Actions cache or artifact uploads.
Test outputs expire with each VM. Only a requested draft or published release
retains installers. The opt-in manual provider evaluation requires a separate
guarded local machine. CI and releases work while it is disabled.

Follow [Windows releases](../../docs/windows-release.md) for prerequisites,
runner configuration, metered spending checks, release identity, updater signing,
and optional real-device capture checks.
