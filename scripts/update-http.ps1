function Test-AllowedUpdateHost([string]$hostname) {
    $h = $hostname.ToLowerInvariant()
    return ($h -eq 'github.com' -or $h -eq 'api.github.com' -or
        $h.EndsWith('.github.com') -or $h.EndsWith('.githubusercontent.com'))
}

function Open-UpdateResponse([string]$url, [int]$timeout) {
    try {
        [Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12 -bor 12288
    } catch {
        [Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12
    }
    $current = [Uri]$url
    for ($hop = 0; $hop -le 5; $hop++) {
        if ($current.Scheme -ne 'https') {
            throw 'Update request must use HTTPS.'
        }
        if (!(Test-AllowedUpdateHost $current.Host)) {
            throw "Untrusted update host: $($current.Host)"
        }
        $request = [Net.HttpWebRequest]::Create($current)
        $request.UserAgent = 'GImage Updater'
        $request.Accept = 'application/vnd.github+json, application/octet-stream'
        $request.Timeout = $timeout
        $request.ReadWriteTimeout = 20000
        $request.AllowAutoRedirect = $false
        $response = $request.GetResponse()
        $code = [int]$response.StatusCode
        if ($code -in @(301, 302, 303, 307, 308)) {
            $location = $response.Headers['Location']
            $response.Dispose()
            if ([string]::IsNullOrWhiteSpace($location)) {
                throw 'Update redirect response was missing Location.'
            }
            $current = [Uri]::new($current, $location)
            continue
        }
        if ($response.ResponseUri.Scheme -ne 'https') {
            $response.Dispose()
            throw 'Update response must use HTTPS.'
        }
        return $response
    }
    throw 'Update request exceeded maximum redirects.'
}
