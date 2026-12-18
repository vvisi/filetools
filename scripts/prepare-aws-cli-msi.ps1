[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)][string]$InstallerPath,
    [Parameter(Mandatory = $true)][ValidatePattern('^2\.\d+\.\d+$')][string]$Version,
    [Parameter(Mandatory = $true)][string]$SourceUrl,
    [string]$OutputRoot = '',
    [switch]$CopyInstaller
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
$scriptRoot = Split-Path -Parent $MyInvocation.MyCommand.Path
if ([string]::IsNullOrWhiteSpace($OutputRoot)) { $OutputRoot = Join-Path $scriptRoot '..\release\aws-cli\windows-x86_64' }
Import-Module (Join-Path $scriptRoot 'AwsCliMsi.psm1') -Force
if (-not [System.IO.Path]::IsPathRooted($InstallerPath)) { throw 'InstallerPath must be absolute' }
if ($SourceUrl -notmatch '^https://awscli\.amazonaws\.com/') { throw 'SourceUrl must use the approved AWS HTTPS host' }
if (-not (Test-Path -LiteralPath $InstallerPath -PathType Leaf)) { throw "Installer is missing: $InstallerPath" }

$resolvedOutput = [System.IO.Path]::GetFullPath($OutputRoot).TrimEnd('\', '/')
$resolvedInstaller = [System.IO.Path]::GetFullPath($InstallerPath)
$manifestPath = Join-Path $resolvedOutput 'installer-manifest.json'
if (-not $CopyInstaller -and -not $resolvedInstaller.StartsWith($resolvedOutput + [System.IO.Path]::DirectorySeparatorChar, [System.StringComparison]::OrdinalIgnoreCase)) {
    throw 'without -CopyInstaller, InstallerPath must already be inside OutputRoot'
}
if ($CopyInstaller) {
    New-Item -ItemType Directory -Path $resolvedOutput -Force | Out-Null
    $destination = Join-Path $resolvedOutput 'AWSCLIV2-User.msi'
    Copy-Item -LiteralPath $resolvedInstaller -Destination $destination -Force
    $resolvedInstaller = $destination
}

$sha = Get-AwsCliFileSha256 -Path $resolvedInstaller
$signature = Get-AuthenticodeSignature -LiteralPath $resolvedInstaller
if ([string]$signature.Status -ne 'Valid' -or $null -eq $signature.SignerCertificate) { throw 'AWS CLI MSI Authenticode signature is not trusted' }
$publisher = 'Amazon Web Services, Inc.'
if ([string]$signature.SignerCertificate.Subject -notlike "*$publisher*") { throw 'AWS CLI MSI signer publisher is not Amazon Web Services, Inc.' }
$licenseEntries = @()
foreach ($licenseName in @('LICENSE.txt', 'NOTICE.txt')) {
    $licensePath = Join-Path $resolvedOutput $licenseName
    if (Test-Path -LiteralPath $licensePath -PathType Leaf) {
        $licenseEntries += [ordered]@{
            fileName = $licenseName
            relativePath = $licenseName
            size = (Get-Item -LiteralPath $licensePath).Length
            sha256 = Get-AwsCliFileSha256 -Path $licensePath
        }
    }
}
$manifest = [ordered]@{
    schemaVersion = 1
    platform = 'windows-x86_64'
    distribution = 'official-user-msi'
    version = $Version
    sourceUrl = $SourceUrl
    validatedAt = [DateTime]::UtcNow.ToString('o')
    installer = [ordered]@{
        fileName = [System.IO.Path]::GetFileName($resolvedInstaller)
        relativePath = [System.IO.Path]::GetFileName($resolvedInstaller)
        size = (Get-Item -LiteralPath $resolvedInstaller).Length
        sha256 = $sha
    }
    publisher = $publisher
    certificateThumbprint = [string]$signature.SignerCertificate.Thumbprint
    licenseFiles = $licenseEntries
}
if ($CopyInstaller) {
    $encoding = New-Object System.Text.UTF8Encoding($false)
    [System.IO.File]::WriteAllText($manifestPath, (($manifest | ConvertTo-Json -Depth 10) + [Environment]::NewLine), $encoding)
    Write-Output "WROTE $manifestPath"
}
Write-Output ($manifest | ConvertTo-Json -Depth 10)
