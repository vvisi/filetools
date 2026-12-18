Set-StrictMode -Version Latest

function Get-AwsCliFileSha256 {
    [CmdletBinding()]
    param([Parameter(Mandatory = $true)][string]$Path)

    $stream = [System.IO.File]::Open(
        $Path,
        [System.IO.FileMode]::Open,
        [System.IO.FileAccess]::Read,
        [System.IO.FileShare]::Read
    )
    try {
        $sha = [System.Security.Cryptography.SHA256]::Create()
        try {
            return ([System.BitConverter]::ToString($sha.ComputeHash($stream))).Replace('-', '').ToLowerInvariant()
        } finally {
            $sha.Dispose()
        }
    } finally {
        $stream.Dispose()
    }
}

function Read-AwsCliMsiManifest {
    [CmdletBinding()]
    param([Parameter(Mandatory = $true)][string]$ManifestPath)

    if (-not (Test-Path -LiteralPath $ManifestPath -PathType Leaf)) {
        throw "AWS CLI installer manifest is missing: $ManifestPath"
    }
    $manifest = Get-Content -LiteralPath $ManifestPath -Raw -Encoding UTF8 | ConvertFrom-Json
    if ([int]$manifest.schemaVersion -ne 1) { throw 'AWS CLI installer manifest schema must be 1' }
    if ([string]$manifest.platform -ne 'windows-x86_64') { throw 'AWS CLI installer platform must be windows-x86_64' }
    if ([string]$manifest.distribution -ne 'official-user-msi') { throw 'AWS CLI installer distribution must be official-user-msi' }
    if ([string]$manifest.version -notmatch '^2\.\d+\.\d+$') { throw 'AWS CLI installer version must be AWS CLI v2' }
    if ([string]$manifest.sourceUrl -notmatch '^https://awscli\.amazonaws\.com/') { throw 'AWS CLI installer source must use the approved HTTPS host' }
    if ([string]$manifest.publisher -ne 'Amazon Web Services, Inc.') { throw 'AWS CLI installer publisher is not approved' }
    if ([string]$manifest.certificateThumbprint -notmatch '^[0-9A-Fa-f]{40}$') { throw 'AWS CLI installer certificate thumbprint is invalid' }
    return $manifest
}

function Test-AwsCliMsiPayload {
    [CmdletBinding()]
    param(
        [Parameter(Mandatory = $true)][string]$RootPath,
        [Parameter(Mandatory = $true)][string]$ManifestPath
    )

    $manifest = Read-AwsCliMsiManifest -ManifestPath $ManifestPath
    $root = [System.IO.Path]::GetFullPath($RootPath).TrimEnd('\', '/')
    $manifestRoot = [System.IO.Path]::GetFullPath((Split-Path -Parent $ManifestPath)).TrimEnd('\', '/')
    if (-not $manifestRoot.Equals($root, [System.StringComparison]::OrdinalIgnoreCase)) {
        throw "manifest and payload root differ: $manifestRoot vs $root"
    }

    $entries = @($manifest.installer) + @($manifest.licenseFiles)
    $expected = @('installer-manifest.json') + @($entries | ForEach-Object { [string]$_.relativePath })
    $actual = @(Get-ChildItem -LiteralPath $root -File -Recurse | ForEach-Object {
        $_.FullName.Substring($root.Length + 1).Replace('\', '/')
    })
    if ((@($expected | Sort-Object -Unique) -join "`n") -ne (@($actual | Sort-Object -Unique) -join "`n")) {
        throw 'AWS CLI installer resource inventory does not match manifest'
    }

    foreach ($entry in $entries) {
        $relative = [string]$entry.relativePath
        if ($relative -ne [string]$entry.fileName -or $relative -match '(^|[\\/])\.\.([\\/]|$)|[\\/]') {
            throw "AWS CLI installer resource path is not a safe leaf: $relative"
        }
        $path = Join-Path $root $relative
        if (-not (Test-Path -LiteralPath $path -PathType Leaf)) { throw "AWS CLI installer resource is missing: $path" }
        $item = Get-Item -LiteralPath $path -Force
        if ($item.Length -ne [long]$entry.size) { throw "AWS CLI installer resource size mismatch: $path" }
        if ((Get-AwsCliFileSha256 -Path $path) -ne [string]$entry.sha256) { throw "AWS CLI installer resource SHA-256 mismatch: $path" }
    }

    $signatureCommand = Get-Command Get-AuthenticodeSignature -ErrorAction SilentlyContinue
    if ($null -eq $signatureCommand -and $env:WINDIR) {
        $securityModule = Join-Path $env:WINDIR 'System32\WindowsPowerShell\v1.0\Modules\Microsoft.PowerShell.Security\Microsoft.PowerShell.Security.psd1'
        if (Test-Path -LiteralPath $securityModule -PathType Leaf) {
            Import-Module -Name $securityModule -Force -ErrorAction Stop
        }
        $signatureCommand = Get-Command Get-AuthenticodeSignature -ErrorAction SilentlyContinue
    }
    if ($null -eq $signatureCommand) { throw 'Get-AuthenticodeSignature is required for AWS CLI MSI verification' }
    $installerPath = Join-Path $root ([string]$manifest.installer.relativePath)
    $signature = Get-AuthenticodeSignature -LiteralPath $installerPath
    if ([string]$signature.Status -ne 'Valid' -or $null -eq $signature.SignerCertificate) { throw 'AWS CLI MSI Authenticode signature is not trusted' }
    if ([string]$signature.SignerCertificate.Thumbprint -ine [string]$manifest.certificateThumbprint) { throw 'AWS CLI MSI certificate thumbprint does not match manifest' }
    if ([string]$signature.SignerCertificate.Subject -notlike "*$([string]$manifest.publisher)*") { throw 'AWS CLI MSI signer publisher does not match manifest' }

    return [pscustomobject][ordered]@{
        version = [string]$manifest.version
        installer = $installerPath
        sha256 = [string]$manifest.installer.sha256
        size = [long]$manifest.installer.size
        signatureStatus = [string]$signature.Status
        signer = [string]$signature.SignerCertificate.Subject
    }
}

Export-ModuleMember -Function Get-AwsCliFileSha256, Read-AwsCliMsiManifest, Test-AwsCliMsiPayload
