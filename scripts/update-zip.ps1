# Common routines used by Windows update staging and its tests.
function Save-UpdateZip([string]$url, [string]$path, [long]$size) {
    $timer = [Diagnostics.Stopwatch]::StartNew()
    for ($attempt = 1; $attempt -le 3; $attempt++) {
        $complete = $false
        try {
            $response = Open-UpdateResponse $url 20000
            try {
                $inputStream = $response.GetResponseStream()
                $outputStream = [IO.File]::Open($path, [IO.FileMode]::CreateNew)
                try {
                    $buffer = [byte[]]::new(65536)
                    while (($count = $inputStream.Read($buffer, 0, $buffer.Length)) -gt 0) {
                        if ($timer.Elapsed.TotalSeconds -gt 300) {
                            throw 'Update download exceeded its five-minute time limit.'
                        }
                        if ($outputStream.Length + $count -gt $size) {
                            throw 'Update download exceeded the published size.'
                        }
                        $outputStream.Write($buffer, 0, $count)
                    }
                    if ($outputStream.Length -ne $size) {
                        throw [Net.WebException]::new('Update download was incomplete.', [Net.WebExceptionStatus]::ReceiveFailure)
                    }
                } finally { $outputStream.Dispose() }
            } finally { $response.Dispose() }
            if ($timer.Elapsed.TotalSeconds -gt 300) {
                throw 'Update download exceeded its five-minute time limit.'
            }
            $complete = $true
            return
        } catch {
            # PowerShell wraps exceptions thrown by .NET method calls.
            $cause = $_.Exception
            while ($cause.InnerException -and $cause -isnot [Net.WebException] -and $cause -isnot [IO.IOException]) {
                $cause = $cause.InnerException
            }
            $networkFailure = $false
            if ($cause -is [Net.WebException]) {
                if ($cause.Response) {
                    try { $networkFailure = [int]$cause.Response.StatusCode -in @(408, 429, 500, 502, 503, 504) }
                    finally { $cause.Response.Dispose() }
                } else {
                    $networkFailure = $cause.Status -in @('Timeout', 'ConnectFailure', 'ReceiveFailure', 'SendFailure', 'ConnectionClosed', 'KeepAliveFailure', 'NameResolutionFailure', 'ProxyNameResolutionFailure')
                }
            } elseif ($cause -is [IO.IOException] -and $cause.InnerException -is [Net.Sockets.SocketException]) {
                $networkFailure = $true
            }
            if (!$networkFailure -or $attempt -eq 3 -or $timer.Elapsed.TotalSeconds -gt 280) { throw }
            Start-Sleep -Seconds $attempt
        } finally {
            if (!$complete -and [IO.File]::Exists($path)) { [IO.File]::Delete($path) }
        }
    }
}

function Confirm-UpdateZip([string]$source, [long]$size, [string]$sha256) {
    if (([IO.FileInfo]::new($source)).Length -ne $size -or (Get-UpdateSha256 $source) -ine $sha256) {
        throw 'Update ZIP size or SHA-256 does not match the published asset.'
    }
}

function Expand-UpdateExecutable([string]$source, [string]$destination, [string]$expectedEntry) {
    $maximum = 100MB
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    $zip = [IO.Compression.ZipFile]::OpenRead($source)
    try {
        # Never extract to an archive-supplied path. Only the single executable
        # in package.ps1's layout is copied; all other entries are ignored.
        $matches = @($zip.Entries | Where-Object { $_.FullName -ieq $expectedEntry })
        if ($matches.Count -ne 1 -or $matches[0].FullName -cne $expectedEntry) {
            throw 'Update ZIP must contain exactly one executable at the expected path.'
        }
        $entry = $matches[0]
        if ($entry.Length -lt 64 -or $entry.Length -gt $maximum) {
            throw 'Update executable has an invalid size.'
        }
        $inputStream = $entry.Open()
        try {
            $outputStream = [IO.File]::Open($destination, [IO.FileMode]::CreateNew, [IO.FileAccess]::ReadWrite)
            try {
                $buffer = [byte[]]::new(65536)
                while (($count = $inputStream.Read($buffer, 0, $buffer.Length)) -gt 0) {
                    if ($outputStream.Length + $count -gt $entry.Length) { throw 'ZIP entry exceeded its declared size.' }
                    $outputStream.Write($buffer, 0, $count)
                }
                if ($outputStream.Length -ne $entry.Length) { throw 'ZIP entry was truncated.' }
                $outputStream.Position = 0
                $header = [IO.BinaryReader]::new($outputStream)
                if ($header.ReadUInt16() -ne 0x5A4D) { throw 'Update executable is not a PE file.' }
                $outputStream.Position = 60
                $offset = $header.ReadInt32()
                if ($offset -lt 64 -or $offset -gt $outputStream.Length - 26) { throw 'Invalid PE header.' }
                $outputStream.Position = $offset
                if ($header.ReadUInt32() -ne 0x4550 -or $header.ReadUInt16() -ne 0x8664) {
                    throw 'Update executable is not Windows x64.'
                }
                $outputStream.Position = $offset + 22
                $flags = $header.ReadUInt16()
                if (($flags -band 0x2002) -ne 0x0002 -or $header.ReadUInt16() -ne 0x20B) {
                    throw 'Invalid Windows x64 executable type.'
                }
            } finally { $outputStream.Dispose() }
        } finally { $inputStream.Dispose() }
    } finally { $zip.Dispose() }
}
