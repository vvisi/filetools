[CmdletBinding()]
param(
    [string]$RootPath = '',
    [string]$ManifestPath = ''
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
$scriptRoot = Split-Path -Parent $MyInvocation.MyCommand.Path
if ([string]::IsNullOrWhiteSpace($RootPath)) { $RootPath = Join-Path $scriptRoot '..\release\aws-cli\windows-x86_64' }
if ([string]::IsNullOrWhiteSpace($ManifestPath)) { $ManifestPath = Join-Path $scriptRoot '..\release\aws-cli\windows-x86_64\installer-manifest.json' }
Import-Module (Join-Path $scriptRoot 'AwsCliMsi.psm1') -Force
$result = Test-AwsCliMsiPayload -RootPath $RootPath -ManifestPath $ManifestPath
Write-Output ("PASS aws-cli-msi: version={0}; size={1}; sha256={2}; signature={3}" -f $result.version, $result.size, $result.sha256, $result.signatureStatus)
