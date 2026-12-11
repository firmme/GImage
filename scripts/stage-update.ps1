$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
$zip = Join-Path $env:GIMAGE_UPDATE_DIRECTORY 'update.zip'
$replacement = Join-Path $env:GIMAGE_UPDATE_DIRECTORY 'replacement.exe'
try {
    try {
        Save-UpdateZip $env:GIMAGE_UPDATE_URL $zip ([long]$env:GIMAGE_UPDATE_SIZE)
    } catch { Write-Error $_ -ErrorAction Continue; exit 11 }
    try {
        Confirm-UpdateZip $zip ([long]$env:GIMAGE_UPDATE_SIZE) $env:GIMAGE_UPDATE_SHA256
    } catch { Write-Error $_ -ErrorAction Continue; exit 12 }
    try {
        Expand-UpdateExecutable $zip $replacement $env:GIMAGE_UPDATE_ENTRY
        Get-UpdateSha256 $replacement
    } catch { Write-Error $_ -ErrorAction Continue; exit 13 }
} finally {
    if ([IO.File]::Exists($zip)) { [IO.File]::Delete($zip) }
}
