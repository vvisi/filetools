[CmdletBinding()]
param()

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
$repoRoot = [System.IO.Path]::GetFullPath((Split-Path -Parent $PSScriptRoot))
$scriptPath = Join-Path $repoRoot 'scripts\package-release.ps1'
$msiModulePath = Join-Path $repoRoot 'scripts\AwsCliMsi.psm1'
$msiTestPath = Join-Path $repoRoot 'scripts\test-aws-cli-msi.ps1'
$msiPreparePath = Join-Path $repoRoot 'scripts\prepare-aws-cli-msi.ps1'
$managerPath = Join-Path $repoRoot 'crates\filetools-tauri\src\aws_cli_manager.rs'
$desktopLibPath = Join-Path $repoRoot 'src-tauri\src\lib.rs'
$manifestPath = Join-Path $repoRoot 'release\aws-cli\windows-x86_64\installer-manifest.json'
$acceptancePath = Join-Path $repoRoot 'release\aws-cli-acceptance.json'
$hookPath = Join-Path $repoRoot 'src-tauri\windows\aws-cli-hooks.nsh'
$awsRoot = Split-Path -Parent $manifestPath
$legacyTokens = @(
    [string]::Concat('a', 'k', 'C', 'r', 'r'),
    [string]::Concat('s', 'k', 'C', 'r', 'r'),
    [string]::Concat('e', 'n', 'd', 'p', 'o', 'i', 'n', 't', 'C', 'r', 'r'),
    [string]::Concat('c', 'r', 'r')
)

function Assert-Condition {
    param([Parameter(Mandatory=$true)][bool]$Condition, [Parameter(Mandatory=$true)][string]$Message)
    if (-not $Condition) { throw $Message }
}

function Get-FileSha256 {
    param([Parameter(Mandatory=$true)][string]$Path)
    $sha = [System.Security.Cryptography.SHA256]::Create()
    try { return ([System.BitConverter]::ToString($sha.ComputeHash([System.IO.File]::ReadAllBytes($Path)))).Replace('-', '').ToLowerInvariant() }
    finally { $sha.Dispose() }
}

Assert-Condition (Test-Path -LiteralPath $scriptPath -PathType Leaf) 'AWS package-release script is missing'
$scriptFiles = @($msiModulePath, $msiTestPath, $msiPreparePath)
foreach ($scriptFile in $scriptFiles) {
    Assert-Condition (Test-Path -LiteralPath $scriptFile -PathType Leaf) "AWS MSI helper script is missing: $scriptFile"
    $helperTokens = $null; $helperErrors = $null
    [System.Management.Automation.Language.Parser]::ParseFile($scriptFile, [ref]$helperTokens, [ref]$helperErrors) | Out-Null
    Assert-Condition (@($helperErrors).Count -eq 0) "AWS MSI helper PowerShell syntax is invalid: $scriptFile"
}
$scriptText = [System.IO.File]::ReadAllText($scriptPath)
foreach ($legacyToken in $legacyTokens) {
    Assert-Condition (-not [regex]::IsMatch($scriptText, [regex]::Escape($legacyToken), [System.Text.RegularExpressions.RegexOptions]::IgnoreCase)) "package-release still contains legacy provider identifier: $legacyToken"
}

$tokens = $null; $errors = $null
$scriptAst = [System.Management.Automation.Language.Parser]::ParseFile($scriptPath, [ref]$tokens, [ref]$errors)
Assert-Condition (@($errors).Count -eq 0) "package-release PowerShell syntax is invalid: $($errors -join '; ')"
foreach ($requiredContract in @(
    'recorded-at-in-future',
    'evidence-stale',
    'runtime-size-mismatch',
    'runtime-sha256-mismatch',
    'runtime-version-older-than-installer',
    'matrix-case-missing',
    'current-source-dirty-state-unavailable',
    '-InstallerManifest $awsManifest'
)) {
    Assert-Condition ($scriptText.Contains($requiredContract)) "package-release is missing acceptance contract: $requiredContract"
}

$verifyIndex = $scriptText.IndexOf('Invoke-Native pnpm verify', [System.StringComparison]::Ordinal)
$mutationIndex = $scriptText.IndexOf('Preserve-GeneratedDirectory -Path $releaseOutputPath', [System.StringComparison]::Ordinal)
Assert-Condition ($verifyIndex -ge 0 -and $mutationIndex -gt $verifyIndex) 'package-release must run pnpm verify before mutating release output'

foreach ($helperName in @('Assert-GeneratedChildPath', 'Preserve-GeneratedDirectory')) {
    $helper = $scriptAst.Find({ param($node) $node -is [System.Management.Automation.Language.FunctionDefinitionAst] -and $node.Name -eq $helperName }, $true)
    Assert-Condition ($null -ne $helper) "package-release helper is missing: $helperName"
    . ([scriptblock]::Create($helper.Extent.Text))
}
$preserveFixture = Join-Path $repoRoot ('tmp\release-preservation-' + [guid]::NewGuid().ToString('N'))
$oldOutput = Join-Path $preserveFixture 'release'
$oldNested = Join-Path $oldOutput 'nested'
New-Item -ItemType Directory -Path $oldNested -Force | Out-Null
$sentinel = Join-Path $oldNested 'sentinel.txt'
[System.IO.File]::WriteAllText($sentinel, 'previous release must survive')
$preservedRoot = $null
try {
    $sentinelHash = Get-FileSha256 -Path $sentinel
    Preserve-GeneratedDirectory -Path $oldOutput -ParentPath $preserveFixture -Description 'Test output'
    Assert-Condition (-not (Test-Path -LiteralPath $oldOutput)) 'old release path must be available for the new build'
    $preserved = @(Get-ChildItem -LiteralPath $preserveFixture -Directory -Filter 'release.previous-*')
    Assert-Condition ($preserved.Count -eq 1) 'previous release must have exactly one preserved sibling'
    $preservedRoot = $preserved[0].FullName
    Assert-Condition ((Get-FileSha256 -Path (Join-Path $preservedRoot 'nested\sentinel.txt')) -eq $sentinelHash) 'preserving the previous release changed its contents'
    $outsideRejected = $false
    try { Preserve-GeneratedDirectory -Path $preserveFixture -ParentPath $oldOutput -Description 'Outside parent' }
    catch { $outsideRejected = $true }
    Assert-Condition $outsideRejected 'preserving output must reject paths outside the expected parent'
    Write-Output 'PASS output-preservation: previous nested artifacts retain their hashes and parent boundaries are enforced'
} finally {
    $fixtureRoot = if ($null -ne $preservedRoot) { $preservedRoot } else { $oldOutput }
    $fixtureSentinel = Join-Path $fixtureRoot 'nested\sentinel.txt'
    if (Test-Path -LiteralPath $fixtureSentinel -PathType Leaf) { [System.IO.File]::Delete($fixtureSentinel) }
    $fixtureNested = Join-Path $fixtureRoot 'nested'
    if (Test-Path -LiteralPath $fixtureNested -PathType Container) { [System.IO.Directory]::Delete($fixtureNested) }
    if (Test-Path -LiteralPath $fixtureRoot -PathType Container) { [System.IO.Directory]::Delete($fixtureRoot) }
    if (Test-Path -LiteralPath $preserveFixture -PathType Container) { [System.IO.Directory]::Delete($preserveFixture) }
}

Assert-Condition (Test-Path -LiteralPath $manifestPath -PathType Leaf) 'AWS CLI installer manifest is missing'
$manifest = Get-Content -LiteralPath $manifestPath -Raw -Encoding UTF8 | ConvertFrom-Json
Assert-Condition ([int]$manifest.schemaVersion -eq 1) 'AWS installer manifest schema must be 1'
Assert-Condition ([string]$manifest.platform -eq 'windows-x86_64') 'AWS installer platform is not windows-x86_64'
Assert-Condition ([string]$manifest.distribution -eq 'official-user-msi') 'AWS installer distribution is not official-user-msi'
Assert-Condition ([string]$manifest.version -match '^2\.\d+\.\d+$') 'AWS installer version must be AWS CLI v2'
Assert-Condition ([string]$manifest.sourceUrl -match '^https://awscli\.amazonaws\.com/') 'AWS installer source must use the approved HTTPS host'
Assert-Condition ([string]$manifest.publisher -eq 'Amazon Web Services, Inc.') 'AWS installer publisher is not approved'
Assert-Condition ([string]$manifest.certificateThumbprint -match '^[0-9A-Fa-f]{40}$') 'AWS installer certificate thumbprint is invalid'
$expectedRelativePaths = @('installer-manifest.json') + @($manifest.installer.relativePath) + @($manifest.licenseFiles | ForEach-Object { [string]$_.relativePath })
$actualRelativePaths = @(Get-ChildItem -LiteralPath $awsRoot -File -Recurse | ForEach-Object { $_.FullName.Substring($awsRoot.Length + 1).Replace('\', '/') })
Assert-Condition ((@($expectedRelativePaths | Sort-Object -Unique) -join "`n") -eq (@($actualRelativePaths | Sort-Object -Unique) -join "`n")) 'AWS installer resource inventory does not match manifest'
foreach ($entry in @($manifest.installer) + @($manifest.licenseFiles)) {
    Assert-Condition ([string]$entry.relativePath -eq [string]$entry.fileName -and [string]$entry.relativePath -notmatch '(^|[\\/])\.\.([\\/]|$)|[\\/]') "AWS installer resource path is not a safe leaf: $($entry.relativePath)"
    $path = Join-Path $awsRoot ([string]$entry.relativePath)
    Assert-Condition (Test-Path -LiteralPath $path -PathType Leaf) "AWS installer resource is missing: $path"
    $item = Get-Item -LiteralPath $path -Force
    Assert-Condition ($item.Length -eq [long]$entry.size) "AWS installer resource size mismatch: $path"
    Assert-Condition ((Get-FileSha256 -Path $path) -eq [string]$entry.sha256) "AWS installer resource SHA-256 mismatch: $path"
}
$signatureCommand = Get-Command Get-AuthenticodeSignature -ErrorAction SilentlyContinue
if ($null -eq $signatureCommand -and $env:WINDIR) {
    $securityModule = Join-Path $env:WINDIR 'System32\WindowsPowerShell\v1.0\Modules\Microsoft.PowerShell.Security\Microsoft.PowerShell.Security.psd1'
    if (Test-Path -LiteralPath $securityModule -PathType Leaf) { Import-Module -Name $securityModule -Force -ErrorAction Stop }
    $signatureCommand = Get-Command Get-AuthenticodeSignature -ErrorAction SilentlyContinue
}
Assert-Condition ($null -ne $signatureCommand) 'Get-AuthenticodeSignature is required for AWS MSI release verification'
$signature = Get-AuthenticodeSignature -LiteralPath (Join-Path $awsRoot ([string]$manifest.installer.relativePath))
Assert-Condition ([string]$signature.Status -eq 'Valid' -and $null -ne $signature.SignerCertificate) 'AWS MSI Authenticode signature is not trusted'
Assert-Condition ([string]$signature.SignerCertificate.Thumbprint -ieq [string]$manifest.certificateThumbprint) 'AWS MSI certificate thumbprint does not match manifest'
Assert-Condition ([string]$signature.SignerCertificate.Subject -like "*$([string]$manifest.publisher)*") 'AWS MSI signer publisher does not match manifest'

Assert-Condition (Test-Path -LiteralPath $hookPath -PathType Leaf) 'AWS CLI NSIS post-install hook is missing'
$hookText = [System.IO.File]::ReadAllText($hookPath)
Assert-Condition ($hookText -match '(?m)^!macro\s+NSIS_HOOK_POSTINSTALL') 'NSIS hook does not define NSIS_HOOK_POSTINSTALL'
Assert-Condition ($hookText -match '(?i)FileTools\.exe[^\r\n]*--filetools-bootstrap-aws-cli') 'NSIS hook must invoke the private AWS CLI bootstrap mode'
Assert-Condition ($hookText -match '(?i)\bAbort\b') 'NSIS hook must abort installation when bootstrap fails'
$legacyProviderName = [string]::Concat('obs', 'util')
Assert-Condition ($hookText -notmatch '(?i)\/uninstall' -and $hookText -notmatch [regex]::Escape($legacyProviderName)) 'NSIS hook contains forbidden uninstall or legacy provider behavior'
foreach ($legacyToken in $legacyTokens) {
    Assert-Condition (-not [regex]::IsMatch($hookText, [regex]::Escape($legacyToken), [System.Text.RegularExpressions.RegexOptions]::IgnoreCase)) "NSIS hook contains legacy provider identifier: $legacyToken"
}
Assert-Condition ($hookText -match '(?i)never uninstalls AWS CLI|does not uninstall AWS CLI|uninstall') 'NSIS hook must document shared AWS CLI ownership'
Assert-Condition (Test-Path -LiteralPath $managerPath -PathType Leaf) 'AWS CLI manager is missing'
$managerText = [System.IO.File]::ReadAllText($managerPath)
Assert-Condition ($managerText -match '(?i)\/qn' -and $managerText -match '(?i)\/norestart') 'AWS CLI manager must use quiet no-restart MSI flags'
Assert-Condition ($managerText -match '(?i)ALLUSERS=2' -and $managerText -match '(?i)MSIINSTALLPERUSER=1') 'AWS CLI manager must force the bundled user MSI into current-user context'
Assert-Condition ($managerText -match '(?i)\/L\*v' -and $managerText -match [regex]::Escape('FileTools-aws-cli-install.log')) 'AWS CLI manager must write a verbose Windows Installer diagnostic log'
Assert-Condition ($hookText -match [regex]::Escape('FileTools-aws-cli-install.log')) 'NSIS hook must point failed bootstrap installs to the Windows Installer diagnostic log'

Assert-Condition (Test-Path -LiteralPath $desktopLibPath -PathType Leaf) 'Tauri desktop entrypoint is missing'
$desktopLibText = [System.IO.File]::ReadAllText($desktopLibPath)
$runtimeManageIndex = $desktopLibText.IndexOf('app.manage(RuntimeState', [System.StringComparison]::Ordinal)
$startupEnsureCallIndex = $desktopLibText.IndexOf('spawn_aws_cli_startup_ensure(service, executor, installer_executor)', [System.StringComparison]::Ordinal)
Assert-Condition ($runtimeManageIndex -ge 0 -and $startupEnsureCallIndex -gt $runtimeManageIndex) 'normal application setup must trigger the AWS CLI startup readiness worker after registering runtime state'
Assert-Condition ($desktopLibText -match '(?s)fn\s+spawn_aws_cli_startup_ensure\b.*ensure_aws_cli_ready_on_startup') 'startup readiness worker must call the service-level AWS CLI ensure boundary'
Assert-Condition ($desktopLibText -match '(?s)fn\s+spawn_aws_cli_startup_ensure\b.*thread::Builder') 'startup readiness must run off the Tauri setup thread'
Assert-Condition ($desktopLibText -match '(?s)fn\s+spawn_aws_cli_startup_ensure\b.*if let Err\(error\).*eprintln!') 'startup readiness failures must be logged without propagating into setup'

Assert-Condition (Test-Path -LiteralPath $acceptancePath -PathType Leaf) 'AWS CLI acceptance record is missing'
$acceptance = Get-Content -LiteralPath $acceptancePath -Raw -Encoding UTF8 | ConvertFrom-Json
Assert-Condition ([int]$acceptance.schemaVersion -eq 1) 'AWS acceptance schema must be 1'
Assert-Condition (@($acceptance.matrix).Count -ge 1) 'AWS acceptance matrix is empty'

# Execute the actual acceptance evaluator against an isolated in-repository
# fixture. This keeps release-gate coverage independent of a real OBS account,
# while proving stale/source/runtime/matrix evidence cannot become accepted.
$summaryFunction = @($scriptAst.FindAll({
    param($node)
    $node -is [System.Management.Automation.Language.FunctionDefinitionAst] -and $node.Name -eq 'Get-AwsAcceptanceSummary'
}, $true)) | Select-Object -First 1
Assert-Condition ($null -ne $summaryFunction) 'Get-AwsAcceptanceSummary function is missing'
. ([scriptblock]::Create($summaryFunction.Extent.Text))

$evidenceFixtureRoot = Join-Path $repoRoot ("tmp\release-evidence-gate-$([guid]::NewGuid().ToString('N'))")
New-Item -ItemType Directory -Path $evidenceFixtureRoot -Force | Out-Null
$evidenceRuntimePath = Join-Path $evidenceFixtureRoot 'aws.exe'
try {
    $runtimeBytes = [System.Text.Encoding]::UTF8.GetBytes('aws-cli-runtime-fixture')
    [System.IO.File]::WriteAllBytes($evidenceRuntimePath, $runtimeBytes)
    $fixtureSourceRevision = 'a' * 40
    $fixtureSource = [pscustomobject]@{ available = $true; revision = $fixtureSourceRevision; branch = 'main'; dirty = $false }
    $fixtureManifest = [pscustomobject]@{ version = '2.36.34' }
    $fixtureMatrix = @(
        [pscustomobject]@{ case = 'version-and-profile-discovery'; result = 'passed'; detail = 'fixture' },
        [pscustomobject]@{ case = 'read-only-bucket-list'; result = 'passed'; detail = 'fixture' },
        [pscustomobject]@{ case = 'space-and-unicode-object-operations'; result = 'passed'; detail = 'fixture' },
        [pscustomobject]@{ case = 'recursive-copy-move-delete'; result = 'passed'; detail = 'fixture' }
    )
    $fixtureEvidence = [pscustomobject]@{
        schemaVersion = 1
        platform = 'windows-x86_64'
        recordedAt = '2026-08-31T12:00:00Z'
        sourceRevision = $fixtureSourceRevision
        runtime = [pscustomobject]@{
            path = $evidenceRuntimePath
            version = '2.36.34'
            size = [long]$runtimeBytes.Length
            sha256 = Get-FileSha256 -Path $evidenceRuntimePath
        }
        matrix = $fixtureMatrix
    }
    $evaluatedAt = [DateTimeOffset]::Parse('2026-08-31T12:01:00Z')
    $acceptedSummary = Get-AwsAcceptanceSummary -Evidence $fixtureEvidence -CurrentSource $fixtureSource -EvaluatedAtUtc $evaluatedAt -InstallerManifest $fixtureManifest
    Assert-Condition ($acceptedSummary.status -eq 'accepted') 'complete fresh acceptance fixture must be accepted'

    $staleEvidence = $fixtureEvidence | ConvertTo-Json -Depth 20 | ConvertFrom-Json
    $staleEvidence.recordedAt = '2026-08-20T12:00:00Z'
    $staleSummary = Get-AwsAcceptanceSummary -Evidence $staleEvidence -CurrentSource $fixtureSource -EvaluatedAtUtc $evaluatedAt -InstallerManifest $fixtureManifest
    Assert-Condition ($staleSummary.status -eq 'unverified' -and @($staleSummary.reasons) -contains 'evidence-stale') 'stale acceptance evidence must remain unverified'

    $futureEvidence = $fixtureEvidence | ConvertTo-Json -Depth 20 | ConvertFrom-Json
    $futureEvidence.recordedAt = '2026-08-31T12:10:00Z'
    $futureSummary = Get-AwsAcceptanceSummary -Evidence $futureEvidence -CurrentSource $fixtureSource -EvaluatedAtUtc $evaluatedAt -InstallerManifest $fixtureManifest
    Assert-Condition ($futureSummary.status -eq 'unverified' -and @($futureSummary.reasons) -contains 'recorded-at-in-future') 'future acceptance timestamp must remain unverified'

    $mismatchEvidence = $fixtureEvidence | ConvertTo-Json -Depth 20 | ConvertFrom-Json
    $mismatchEvidence.sourceRevision = 'b' * 40
    $mismatchSource = [pscustomobject]@{ available = $true; revision = $fixtureSourceRevision; branch = 'main'; dirty = $true }
    $mismatchSummary = Get-AwsAcceptanceSummary -Evidence $mismatchEvidence -CurrentSource $mismatchSource -EvaluatedAtUtc $evaluatedAt -InstallerManifest $fixtureManifest
    Assert-Condition ($mismatchSummary.status -eq 'unverified' -and @($mismatchSummary.reasons) -contains 'source-revision-mismatch' -and @($mismatchSummary.reasons) -contains 'current-source-dirty') 'source mismatch or dirty source must remain unverified'

    $hashEvidence = $fixtureEvidence | ConvertTo-Json -Depth 20 | ConvertFrom-Json
    $hashEvidence.runtime.sha256 = '0' * 64
    $hashSummary = Get-AwsAcceptanceSummary -Evidence $hashEvidence -CurrentSource $fixtureSource -EvaluatedAtUtc $evaluatedAt -InstallerManifest $fixtureManifest
    Assert-Condition ($hashSummary.status -eq 'unverified' -and @($hashSummary.reasons) -contains 'runtime-sha256-mismatch') 'runtime hash mismatch must remain unverified'

    $matrixEvidence = $fixtureEvidence | ConvertTo-Json -Depth 20 | ConvertFrom-Json
    $matrixEvidence.matrix = @($matrixEvidence.matrix | Where-Object { $_.case -ne 'recursive-copy-move-delete' })
    $matrixSummary = Get-AwsAcceptanceSummary -Evidence $matrixEvidence -CurrentSource $fixtureSource -EvaluatedAtUtc $evaluatedAt -InstallerManifest $fixtureManifest
    Assert-Condition ($matrixSummary.status -eq 'unverified' -and @($matrixSummary.reasons) -contains 'matrix-case-missing:recursive-copy-move-delete') 'missing required matrix case must remain unverified'

    $olderEvidence = $fixtureEvidence | ConvertTo-Json -Depth 20 | ConvertFrom-Json
    $olderEvidence.runtime.version = '2.35.0'
    $olderSummary = Get-AwsAcceptanceSummary -Evidence $olderEvidence -CurrentSource $fixtureSource -EvaluatedAtUtc $evaluatedAt -InstallerManifest $fixtureManifest
    Assert-Condition ($olderSummary.status -eq 'unverified' -and @($olderSummary.reasons) -contains 'runtime-version-older-than-installer') 'older runtime evidence must remain unverified'

    $duplicateEvidence = $fixtureEvidence | ConvertTo-Json -Depth 20 | ConvertFrom-Json
    $duplicateEvidence.matrix = @($duplicateEvidence.matrix) + $duplicateEvidence.matrix[0]
    $duplicateSummary = Get-AwsAcceptanceSummary -Evidence $duplicateEvidence -CurrentSource $fixtureSource -EvaluatedAtUtc $evaluatedAt -InstallerManifest $fixtureManifest
    Assert-Condition ($duplicateSummary.status -eq 'unverified' -and @($duplicateSummary.reasons) -contains 'matrix-case-duplicate:version-and-profile-discovery') 'duplicate matrix case must remain unverified'

    $failedMatrixEvidence = $fixtureEvidence | ConvertTo-Json -Depth 20 | ConvertFrom-Json
    $failedMatrixEvidence.matrix[0].result = 'failed'
    $failedMatrixSummary = Get-AwsAcceptanceSummary -Evidence $failedMatrixEvidence -CurrentSource $fixtureSource -EvaluatedAtUtc $evaluatedAt -InstallerManifest $fixtureManifest
    Assert-Condition ($failedMatrixSummary.status -eq 'unverified' -and @($failedMatrixSummary.reasons) -contains 'matrix-result-not-passed:version-and-profile-discovery') 'failed matrix case must remain unverified'

    Write-Output 'PASS acceptance-evaluator-fixtures: freshness, source revision/dirty, runtime size/hash/version, and required matrix coverage'
} finally {
    if (Test-Path -LiteralPath $evidenceRuntimePath -PathType Leaf) { Remove-Item -LiteralPath $evidenceRuntimePath -Force }
    if (Test-Path -LiteralPath $evidenceFixtureRoot -PathType Container) { [System.IO.Directory]::Delete($evidenceFixtureRoot) }
}

$tauriConfig = Get-Content -LiteralPath (Join-Path $repoRoot 'src-tauri\tauri.conf.json') -Raw -Encoding UTF8 | ConvertFrom-Json
$windowsTauriConfig = Get-Content -LiteralPath (Join-Path (Join-Path $repoRoot 'src-tauri') 'tauri.windows.conf.json') -Raw -Encoding UTF8 | ConvertFrom-Json
$expectedStaticResources = [ordered]@{}
foreach ($entry in @($manifest.installer) + @($manifest.licenseFiles)) {
    $expectedStaticResources["../release/aws-cli/windows-x86_64/$($entry.relativePath)"] = "aws-cli/$($entry.relativePath)"
}
$expectedStaticResources['../release/aws-cli/windows-x86_64/installer-manifest.json'] = 'aws-cli/installer-manifest.json'
$actualStaticResourceProperties = @($windowsTauriConfig.bundle.resources.PSObject.Properties)
Assert-Condition ($actualStaticResourceProperties.Count -eq $expectedStaticResources.Count) 'static Tauri resources must contain the complete AWS installer inventory'
foreach ($source in $expectedStaticResources.Keys) {
    $property = @($actualStaticResourceProperties | Where-Object { $_.Name -ceq $source })
    Assert-Condition ($property.Count -eq 1 -and [string]$property[0].Value -ceq [string]$expectedStaticResources[$source]) "static Tauri AWS resource mapping is invalid: $source"
}
Assert-Condition (@($tauriConfig.bundle.externalBin).Count -eq 0) 'static Tauri externalBin must remain empty'

Write-Output 'PASS aws-cli-release-gate: script syntax, no legacy identifiers, MSI manifest/hash, acceptance schema, and Tauri resource boundary validated'
