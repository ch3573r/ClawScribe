# Both installer entry points run this after pnpm install, before Tauri builds.
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true
$noticeFolder = Join-Path $PSScriptRoot '../../licenses'
$sourcePackage = Join-Path $noticeFolder 'encoder-source.tar'
if (-not (Test-Path -LiteralPath $sourcePackage -PathType Leaf)) {
    throw 'Build the encoder with frontend/scripts/build-encoder.sh in MSYS2 before packaging.'
}
$expectedHash = & (Join-Path $PSScriptRoot 'read-encoder-hash.ps1') -SourcePackage $sourcePackage
$encoder = Join-Path $PSScriptRoot '../src-tauri/binaries/ffmpeg-x86_64-pc-windows-msvc.exe'
if ((Get-FileHash -LiteralPath $encoder -Algorithm SHA256).Hash -ne $expectedHash) {
    throw 'The encoder does not match the included source archive.'
}

node (Join-Path $PSScriptRoot 'collect-notices.mjs')
if ((Get-Item -LiteralPath (Join-Path $noticeFolder 'dependencies.txt')).Length -eq 0) {
    throw 'Missing dependency notices.'
}
# Inherited by the subsequent Cargo build. A broken encoder must fail the
# build instead of triggering the development download in build/ffmpeg.rs.
$env:CLAWSCRIBE_SOURCE_ENCODER = '1'
