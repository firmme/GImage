$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
. (Join-Path $PSScriptRoot 'update-sha256.ps1')
. (Join-Path $PSScriptRoot 'update-zip.ps1')
Add-Type -AssemblyName System.IO.Compression
Add-Type -AssemblyName System.IO.Compression.FileSystem
$test = Join-Path ([IO.Path]::GetTempPath()) ('gimage-zip-test-' + [guid]::NewGuid().ToString('N'))
[void][IO.Directory]::CreateDirectory($test)
$entry = 'GImage-1.2.3-win64/gimage.exe'
# A syntactically valid minimal PE header. Nothing in these tests is executed.
[byte[]]$pe = [byte[]]::new(128)
$pe[0] = 0x4D; $pe[1] = 0x5A; $pe[60] = 64
$pe[64] = 0x50; $pe[65] = 0x45; $pe[68] = 0x64; $pe[69] = 0x86
$pe[86] = 2; $pe[88] = 0x0B; $pe[89] = 2
function New-Fixture([string]$name, [string[]]$entries, [byte[]]$data) {
    $path = Join-Path $test "$name.zip"
    $zip = [IO.Compression.ZipFile]::Open($path, [IO.Compression.ZipArchiveMode]::Create)
    try {
        foreach ($name in $entries) {
            $item = $zip.CreateEntry($name)
            $stream = $item.Open()
            try { $stream.Write($data, 0, $data.Length) } finally { $stream.Dispose() }
        }
    } finally { $zip.Dispose() }
    $path
}
function Must-Fail([scriptblock]$operation, [string]$message) {
    try { & $operation } catch {
        if ($_.Exception.Message -like "*$message*") { return }
        throw
    }
    throw "Expected rejection: $message"
}
try {
    $outside = (Split-Path $test -Leaf) + '-unexpected.txt'
    $valid = New-Fixture 'valid' @($entry, "../$outside") $pe
    $digest = Get-UpdateSha256 $valid
    $size = (Get-Item -LiteralPath $valid).Length
    Confirm-UpdateZip $valid $size $digest
    Must-Fail { Confirm-UpdateZip $valid ($size - 1) $digest } 'does not match'
    Must-Fail { Confirm-UpdateZip $valid $size ('0' * 64) } 'does not match'
    $exe = Join-Path $test 'staged.exe'
    Expand-UpdateExecutable $valid $exe $entry
    if ([Convert]::ToBase64String([IO.File]::ReadAllBytes($exe)) -ne [Convert]::ToBase64String($pe)) { throw 'Extracted bytes do not match.' }
    if (Test-Path -LiteralPath (Join-Path (Split-Path $test -Parent) $outside)) { throw 'An unrelated ZIP entry was extracted.' }
    $duplicate = New-Fixture 'duplicate' @($entry, $entry.ToUpperInvariant()) $pe
    Must-Fail { Expand-UpdateExecutable $duplicate $exe $entry } 'exactly one executable'
    $wrongPath = New-Fixture 'wrong-path' @('gimage.exe') $pe
    Must-Fail { Expand-UpdateExecutable $wrongPath $exe $entry } 'exactly one executable'
    $pe[68] = 0x4C; $pe[69] = 0x01
    $x86 = New-Fixture 'x86' @($entry) $pe
    Must-Fail { Expand-UpdateExecutable $x86 (Join-Path $test 'x86.exe') $entry } 'not Windows x64'
    # Simulate a transient request failure, a short read, then a complete response.
    $script:attempts = 0
    function Open-UpdateResponse([string]$url, [int]$timeout) {
        $script:attempts++
        if ($script:attempts -eq 1) { throw [Net.WebException]::new('simulated timeout', [Net.WebExceptionStatus]::Timeout) }
        $body = if ($script:attempts -eq 2) { [byte[]]@(1,2) } else { [byte[]]@(1,2,3) }
        $mock = [pscustomobject]@{ Stream = [IO.MemoryStream]::new([byte[]]$body) }
        $mock | Add-Member ScriptMethod GetResponseStream { $this.Stream }
        $mock | Add-Member ScriptMethod Dispose { $this.Stream.Dispose() }
        $mock
    }
    $destination = Join-Path $test 'retried.zip'
    Save-UpdateZip 'https://example.invalid/update.zip' $destination 3
    if ($script:attempts -ne 3 -or ([IO.FileInfo]::new($destination)).Length -ne 3) { throw 'Transient transfer was not retried correctly.' }
    'Windows ZIP updater tests passed.'
} finally {
    foreach ($file in [IO.Directory]::GetFiles($test)) { [IO.File]::Delete($file) }
    [IO.Directory]::Delete($test)
}
