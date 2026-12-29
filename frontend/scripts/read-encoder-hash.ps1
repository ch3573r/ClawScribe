param([Parameter(Mandatory)][string]$SourcePackage)

$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $false
# GNU sha256sum separates the digest and filename with a space and a mode
# marker. MSYS2 emits '*' for binary input. Text mode uses a second space.
$records = @(& tar -xOf $SourcePackage ./encoder.sha256)
if ($LASTEXITCODE -ne 0 -or $records.Count -ne 1 -or $records[0] -cnotmatch '^([a-fA-F0-9]{64}) [ *]ffmpeg[.]exe$') {
    throw 'Invalid encoder source archive.'
}
$Matches[1]
