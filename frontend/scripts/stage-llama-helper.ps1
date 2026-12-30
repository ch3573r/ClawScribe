param([switch]$Restored)

$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true
. "$PSScriptRoot/configure-windows-portability.ps1"
# The application must keep its portable CPU settings even on a sidecar hit.
"RUSTFLAGS=$env:RUSTFLAGS" | Out-File -FilePath $env:GITHUB_ENV -Encoding utf8 -Append
"CMAKE_PROJECT_INCLUDE=$env:CMAKE_PROJECT_INCLUDE" | Out-File -FilePath $env:GITHUB_ENV -Encoding utf8 -Append
$target = 'x86_64-pc-windows-msvc'
$destination = "frontend/src-tauri/binaries/llama-helper-$target.exe"
if ($Restored) {
    if (!(Test-Path -LiteralPath $destination -PathType Leaf)) { throw 'Restored helper missing.' }
    return
}
cargo build -p llama-helper --release --locked --target $target
New-Item -ItemType Directory -Force -Path frontend/src-tauri/binaries | Out-Null
Copy-Item "target/$target/release/llama-helper.exe" $destination -Force
