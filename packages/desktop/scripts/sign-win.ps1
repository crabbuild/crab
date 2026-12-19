param([string]$File)
$ErrorActionPreference = "Stop"
$cert = [System.Security.Cryptography.X509Certificates.X509Certificate2]::new(
    [Convert]::FromBase64String($env:WIN_CSC_LINK), $env:WIN_CSC_KEY_PASSWORD)
try {
    $signature = Set-AuthenticodeSignature -FilePath $File -Certificate $cert -HashAlgorithm SHA256 -TimestampServer "http://timestamp.digicert.com"
    if ($signature.Status -ne "Valid") { throw $signature.StatusMessage }
} finally { $cert.Dispose() }
