<#
.SYNOPSIS
Runs the capture smoke: one real recording through the production start and
stop paths with known synthetic speech, checked and reported.

.DESCRIPTION
Builds the library tests and runs the ignored test
audio::capture_smoke::real_devices. It records from the Windows default
microphone and default output, plays German and English sentences to the
default output with Windows speech synthesis, stops, waits for the background
audio save and checks the result.

Everything the test writes stays in one new folder under the temporary folder,
clawscribe-capture-smoke-<random>: the report (capture-smoke-report.json), a
temporary library and the recording. The installed app, its data folder,
meeting library, credentials, autostart entry and shortcuts are not touched.
Delete the folder when you no longer need it; it holds what the microphone
picked up. Do not run it while the installed app is recording: the speech would
be recorded there too.

Needs a PC with a microphone and an output device, PowerShell 7 or Windows
PowerShell for the speech (PowerShell 7 also finds the voices of installed
language packs), the Rust toolchain, and the encoder and runtime staged under
frontend/src-tauri/binaries as for the native tests (build the app once). They
are copied beside the test executable. No downloads, no installs, no elevation.

.PARAMETER ModelFolder
A Parakeet model folder, named for example parakeet-tdt-0.6b-v3-int8. Its files
are linked (or copied) into the temporary folder for the run.

.PARAMETER Seconds
Recording length, 30 to 7200. The default is 75 (one pass of the script); 1800
is the long run, which repeats the script.

.PARAMETER Features
Optional Cargo features, for example windows-gpu. The default is a CPU build.
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)]
    [string]$ModelFolder,

    [ValidateRange(30, 7200)]
    [int]$Seconds = 75,

    [ValidateSet('windows-gpu', 'directml')]
    [string]$Features = ''
)

$ErrorActionPreference = 'Stop'

if (-not (Test-Path -LiteralPath $ModelFolder -PathType Container)) {
    throw 'The model folder does not exist.'
}
$model = (Resolve-Path -LiteralPath $ModelFolder).ProviderPath
$repoRoot = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
$manifest = Join-Path $repoRoot 'frontend/src-tauri/Cargo.toml'
$binaries = Join-Path $repoRoot 'frontend/src-tauri/binaries'
$stagedFfmpeg = Join-Path $binaries 'ffmpeg-x86_64-pc-windows-msvc.exe'
$runtime = Join-Path $binaries 'sherpa-onnx'
if (-not (Test-Path -LiteralPath $stagedFfmpeg -PathType Leaf)) {
    throw 'Missing staged ffmpeg; build the app first.'
}
$featureArgs = @()
if ($Features) { $featureArgs = @('--features', $Features) }
$test = 'audio::capture_smoke::real_devices'
$startedAt = Get-Date

# Inputs reach the test through the environment only, never a command line.
$saved = @{
    CARGO_INCREMENTAL = $env:CARGO_INCREMENTAL
    CLAWSCRIBE_CAPTURE_SMOKE_MODEL = $env:CLAWSCRIBE_CAPTURE_SMOKE_MODEL
    CLAWSCRIBE_CAPTURE_SMOKE_SECONDS = $env:CLAWSCRIBE_CAPTURE_SMOKE_SECONDS
    PATH = $env:PATH
}
$exitCode = 1
try {
    $env:CARGO_INCREMENTAL = '0'
    $buildOutput = & cargo test --locked --manifest-path $manifest @featureArgs --lib --no-run --message-format=json-render-diagnostics
    if ($LASTEXITCODE -ne 0) { throw 'The library tests did not build.' }
    $executables = @($buildOutput | ForEach-Object {
        if ($_ -match '^\s*\{') {
            $message = $_ | ConvertFrom-Json
            if ($message.reason -eq 'compiler-artifact' -and $message.profile.test -and $message.executable) {
                $message.executable
            }
        }
    } | Select-Object -Unique)
    if ($executables.Count -ne 1) { throw 'Expected exactly one library test executable.' }
    $testExecutable = (Resolve-Path -LiteralPath $executables[0]).Path
    $testDirectory = Split-Path -Parent $testExecutable

    # The same encoder and runtime DLLs the installed app ships beside itself.
    Copy-Item -LiteralPath $stagedFfmpeg -Destination (Join-Path $testDirectory 'ffmpeg.exe') -Force
    if (Test-Path -LiteralPath $runtime -PathType Container) {
        Get-ChildItem -LiteralPath $runtime -Filter '*.dll' -File | ForEach-Object {
            Copy-Item -LiteralPath $_.FullName -Destination (Join-Path $testDirectory $_.Name) -Force
        }
        $env:PATH = "$runtime;$($saved.PATH)"
    } else {
        Write-Host 'No staged sherpa-onnx runtime was found; the test uses the DLLs already beside it.'
    }

    $listed = & $testExecutable $test --exact --ignored --list
    if ($LASTEXITCODE -ne 0 -or -not ($listed -match "^$([regex]::Escape($test)): test$")) {
        throw 'The capture smoke test was not found in the library tests.'
    }

    $env:CLAWSCRIBE_CAPTURE_SMOKE_MODEL = $model
    $env:CLAWSCRIBE_CAPTURE_SMOKE_SECONDS = [string]$Seconds
    Write-Host "Capture smoke: recording for about $Seconds s. Keep the default output audible."
    & $testExecutable $test --exact --ignored --nocapture --test-threads=1
    $exitCode = $LASTEXITCODE
}
finally {
    foreach ($name in $saved.Keys) {
        if ($null -eq $saved[$name]) {
            Remove-Item -Path "Env:$name" -ErrorAction SilentlyContinue
        } else {
            Set-Item -Path "Env:$name" -Value $saved[$name]
        }
    }
}

$report = Get-ChildItem -LiteralPath ([System.IO.Path]::GetTempPath()) -Directory -Filter 'clawscribe-capture-smoke-*' |
    Where-Object { $_.Name -notlike 'clawscribe-capture-smoke-dry-*' -and $_.LastWriteTime -ge $startedAt } |
    Sort-Object LastWriteTime |
    Select-Object -Last 1 |
    ForEach-Object { Join-Path $_.FullName 'capture-smoke-report.json' } |
    Where-Object { Test-Path -LiteralPath $_ }
if ($report) {
    Write-Host "Report: $report"
} else {
    Write-Host 'No report was written. See the test output above.'
}
if ($exitCode -eq 0) {
    Write-Host 'Capture smoke passed.'
} else {
    Write-Host "Capture smoke failed (exit code $exitCode)."
}
exit $exitCode
