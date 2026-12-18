[CmdletBinding()]
param(
    [ValidateSet("All", "Nsis", "Portable")]
    [string]$Target = "All",
    [string]$OutputDirectory = "artifacts\release"
)

$PSNativeCommandUseErrorActionPreference = $false
$ErrorActionPreference = "Stop"
$ProgressPreference = "SilentlyContinue"
Set-StrictMode -Version Latest

$repoRoot = [System.IO.Path]::GetFullPath((Split-Path -Parent $PSScriptRoot)).TrimEnd('\', '/')
$repoPrefix = $repoRoot + [System.IO.Path]::DirectorySeparatorChar
$srcTauriRoot = Join-Path $repoRoot "src-tauri"
$tauriConfigPath = Join-Path $srcTauriRoot "tauri.conf.json"
$windowsTauriConfigPath = Join-Path $srcTauriRoot "tauri.windows.conf.json"
$awsRoot = Join-Path $repoRoot "release\aws-cli\windows-x86_64"
$awsManifestPath = Join-Path $awsRoot "installer-manifest.json"
$acceptancePath = Join-Path $repoRoot "release\aws-cli-acceptance.json"
$temporaryTauriConfigPath = $null

function Resolve-InRepositoryPath {
    param([Parameter(Mandatory=$true)][string]$Path, [Parameter(Mandatory=$true)][string]$Description)
    $candidate = if ([System.IO.Path]::IsPathRooted($Path)) { $Path } else { Join-Path $repoRoot $Path }
    $resolved = [System.IO.Path]::GetFullPath($candidate).TrimEnd('\', '/')
    if (-not $resolved.StartsWith($repoPrefix, [System.StringComparison]::OrdinalIgnoreCase) -and $resolved -ne $repoRoot) { throw "$Description must stay inside the repository: $resolved" }
    return $resolved
}

function Assert-GeneratedChildPath {
    param([Parameter(Mandatory=$true)][string]$Path, [Parameter(Mandatory=$true)][string]$ParentPath, [Parameter(Mandatory=$true)][string]$Description)
    $resolved = [System.IO.Path]::GetFullPath($Path).TrimEnd('\', '/')
    $parent = [System.IO.Path]::GetFullPath($ParentPath).TrimEnd('\', '/')
    if (-not $resolved.StartsWith($parent + [System.IO.Path]::DirectorySeparatorChar, [System.StringComparison]::OrdinalIgnoreCase)) { throw "$Description must be a child of $parent`: $resolved" }
}

function Preserve-GeneratedDirectory {
    param([Parameter(Mandatory=$true)][string]$Path, [Parameter(Mandatory=$true)][string]$ParentPath, [Parameter(Mandatory=$true)][string]$Description)
    Assert-GeneratedChildPath -Path $Path -ParentPath $ParentPath -Description $Description
    if (-not (Test-Path -LiteralPath $Path -PathType Container)) { return }
    $item = Get-Item -LiteralPath $Path -Force
    if (($item.Attributes -band [System.IO.FileAttributes]::ReparsePoint) -ne 0) { throw "$Description must not be a reparse point: $Path" }
    $preservedName = $item.Name + '.previous-' + [guid]::NewGuid().ToString('N')
    $preservedPath = Join-Path $item.Parent.FullName $preservedName
    Assert-GeneratedChildPath -Path $preservedPath -ParentPath $ParentPath -Description 'Preserved output'
    Rename-Item -LiteralPath $item.FullName -NewName $preservedName
}

function Get-FileSha256 {
    param([Parameter(Mandatory=$true)][string]$Path)
    $stream = [System.IO.File]::Open($Path, [System.IO.FileMode]::Open, [System.IO.FileAccess]::Read, [System.IO.FileShare]::Read)
    try {
        $sha = [System.Security.Cryptography.SHA256]::Create()
        try { return ([System.BitConverter]::ToString($sha.ComputeHash($stream))).Replace('-', '').ToLowerInvariant() }
        finally { $sha.Dispose() }
    } finally { $stream.Dispose() }
}

function Invoke-Native {
    param([Parameter(Mandatory=$true)][string]$Command, [Parameter(ValueFromRemainingArguments=$true)][string[]]$Arguments)
    & $Command @Arguments
    if ($LASTEXITCODE -ne 0) { throw "$Command exited with code $LASTEXITCODE" }
}

function Get-NativeOutput {
    param([Parameter(Mandatory=$true)][string]$Command, [string[]]$Arguments = @())
    $lines = @(& $Command @Arguments)
    if ($LASTEXITCODE -ne 0) { throw "$Command exited with code $LASTEXITCODE" }
    return (($lines | ForEach-Object { [string]$_ }) -join ' ').Trim()
}

function Write-Utf8Json {
    param([Parameter(Mandatory=$true)][object]$Value, [Parameter(Mandatory=$true)][string]$Path)
    $encoding = New-Object System.Text.UTF8Encoding($false)
    [System.IO.File]::WriteAllText($Path, (($Value | ConvertTo-Json -Depth 20) + [Environment]::NewLine), $encoding)
}

function Get-SourceMetadata {
    $fallback = [pscustomobject][ordered]@{ available = $false; revision = 'unavailable'; branch = 'unavailable'; dirty = 'unavailable' }
    $git = Get-Command git -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1
    if ($null -eq $git) { return $fallback }
    $revision = ((@(& $git.Source -C $repoRoot rev-parse HEAD 2>$null) -join '')).Trim()
    if ($LASTEXITCODE -ne 0 -or $revision -notmatch '^[0-9a-fA-F]{40}$') { return $fallback }
    $branch = ((@(& $git.Source -C $repoRoot rev-parse --abbrev-ref HEAD 2>$null) -join '')).Trim()
    if ($LASTEXITCODE -ne 0 -or [string]::IsNullOrWhiteSpace($branch)) { return $fallback }
    $status = @(& $git.Source -C $repoRoot status --porcelain=v1 --untracked-files=normal 2>$null)
    if ($LASTEXITCODE -ne 0) { return $fallback }
    return [pscustomobject][ordered]@{ available = $true; revision = $revision.ToLowerInvariant(); branch = $(if ($branch) { $branch } else { 'unavailable' }); dirty = (@($status).Count -gt 0) }
}

function Get-AwsAcceptanceSummary {
    param(
        [Parameter(Mandatory=$true)][object]$Evidence,
        [Parameter(Mandatory=$true)][object]$CurrentSource,
        [Parameter(Mandatory=$true)][DateTimeOffset]$EvaluatedAtUtc,
        [Parameter(Mandatory=$true)][object]$InstallerManifest
    )

    # Live OBS evidence expires after one week. A small future skew allowance
    # prevents a clock rounding difference from turning otherwise valid evidence
    # into an accepted release, while still rejecting timestamps from the future.
    $maxAgeDays = 7
    $futureSkewMinutes = 5
    $requiredMatrixCases = @(
        'version-and-profile-discovery',
        'read-only-bucket-list',
        'space-and-unicode-object-operations',
        'recursive-copy-move-delete'
    )
    $reasons = [System.Collections.Generic.List[string]]::new()

    $schema = $Evidence.PSObject.Properties['schemaVersion']
    $schemaNumber = 0L
    if ($null -eq $schema -or -not [long]::TryParse([string]$schema.Value, [ref]$schemaNumber) -or $schemaNumber -ne 1) {
        $reasons.Add('schema-version-unsupported')
    }

    $platformProperty = $Evidence.PSObject.Properties['platform']
    $platform = if ($null -eq $platformProperty) { '' } else { [string]$platformProperty.Value }
    if ($platform -ne 'windows-x86_64') { $reasons.Add('platform-mismatch') }

    $recordedAtProperty = $Evidence.PSObject.Properties['recordedAt']
    $recordedAt = [DateTimeOffset]::MinValue
    $ageDays = $null
    if ($null -eq $recordedAtProperty -or [string]::IsNullOrWhiteSpace([string]$recordedAtProperty.Value)) {
        $reasons.Add('recorded-at-missing')
    } elseif (-not [DateTimeOffset]::TryParse(
        [string]$recordedAtProperty.Value,
        [System.Globalization.CultureInfo]::InvariantCulture,
        [System.Globalization.DateTimeStyles]::AssumeUniversal -bor [System.Globalization.DateTimeStyles]::AdjustToUniversal,
        [ref]$recordedAt
    )) {
        $reasons.Add('recorded-at-invalid')
    } else {
        $evaluatedUtc = $EvaluatedAtUtc.ToUniversalTime()
        $ageDays = ($evaluatedUtc - $recordedAt.ToUniversalTime()).TotalDays
        if ($recordedAt -gt $evaluatedUtc.AddMinutes($futureSkewMinutes)) {
            $reasons.Add('recorded-at-in-future')
        } elseif ($ageDays -gt $maxAgeDays) {
            $reasons.Add('evidence-stale')
        }
    }

    $currentSourceAvailable = $CurrentSource.PSObject.Properties['available']
    $currentSourceRevisionProperty = $CurrentSource.PSObject.Properties['revision']
    $currentSourceRevision = if ($null -eq $currentSourceRevisionProperty) { '' } else { [string]$currentSourceRevisionProperty.Value }
    $currentSourceDirty = $CurrentSource.PSObject.Properties['dirty']
    if ($null -eq $currentSourceAvailable -or $currentSourceAvailable.Value -ne $true) {
        $reasons.Add('current-source-unavailable')
    }
    if ($currentSourceRevision -notmatch '^[0-9a-fA-F]{40}$') {
        $reasons.Add('current-source-revision-invalid')
    }
    if ($null -eq $currentSourceDirty -or ($currentSourceDirty.Value -ne $true -and $currentSourceDirty.Value -ne $false)) {
        $reasons.Add('current-source-dirty-state-unavailable')
    } elseif ($currentSourceDirty.Value -eq $true) {
        $reasons.Add('current-source-dirty')
    }

    $evidenceSourceRevisionProperty = $Evidence.PSObject.Properties['sourceRevision']
    $evidenceSourceRevision = if ($null -eq $evidenceSourceRevisionProperty) { '' } else { [string]$evidenceSourceRevisionProperty.Value }
    if ([string]::IsNullOrWhiteSpace($evidenceSourceRevision)) {
        $reasons.Add('source-revision-missing')
    } elseif ($evidenceSourceRevision -notmatch '^[0-9a-fA-F]{40}$') {
        $reasons.Add('source-revision-invalid')
    } elseif ($currentSourceRevision -notmatch '^[0-9a-fA-F]{40}$') {
        # The more specific current-source reason above remains the authority.
    } elseif (-not $evidenceSourceRevision.Equals($currentSourceRevision, [StringComparison]::OrdinalIgnoreCase)) {
        $reasons.Add('source-revision-mismatch')
    }

    $runtimeProperty = $Evidence.PSObject.Properties['runtime']
    if ($null -eq $runtimeProperty -or $null -eq $runtimeProperty.Value) {
        $reasons.Add('runtime-evidence-missing')
    } else {
        $runtime = $runtimeProperty.Value
        $runtimePathProperty = $runtime.PSObject.Properties['path']
        $runtimeVersionProperty = $runtime.PSObject.Properties['version']
        $runtimeSha256Property = $runtime.PSObject.Properties['sha256']
        $runtimePath = if ($null -eq $runtimePathProperty) { '' } else { [string]$runtimePathProperty.Value }
        $runtimeVersion = if ($null -eq $runtimeVersionProperty) { '' } else { [string]$runtimeVersionProperty.Value }
        $runtimeSha256 = if ($null -eq $runtimeSha256Property) { '' } else { [string]$runtimeSha256Property.Value }
        $runtimeSizeProperty = $runtime.PSObject.Properties['size']
        $runtimeSize = 0L
        $runtimeSizeValid = $null -ne $runtimeSizeProperty -and [long]::TryParse([string]$runtimeSizeProperty.Value, [ref]$runtimeSize) -and $runtimeSize -gt 0

        if ([string]::IsNullOrWhiteSpace($runtimePath)) {
            $reasons.Add('runtime-path-missing')
        } elseif (-not [System.IO.Path]::IsPathRooted($runtimePath)) {
            $reasons.Add('runtime-path-not-absolute')
        } elseif ([System.IO.Path]::GetFileName($runtimePath) -ine 'aws.exe') {
            $reasons.Add('runtime-path-not-aws-executable')
        }
        if (-not $runtimeSizeValid) { $reasons.Add('runtime-size-invalid') }
        $runtimeShaValid = $runtimeSha256 -match '^[0-9a-fA-F]{64}$'
        if (-not $runtimeShaValid) { $reasons.Add('runtime-sha256-invalid') }

        $baselineVersionProperty = $InstallerManifest.PSObject.Properties['version']
        $baselineVersion = if ($null -eq $baselineVersionProperty) { '' } else { [string]$baselineVersionProperty.Value }
        if ([string]::IsNullOrWhiteSpace($runtimeVersion)) {
            $reasons.Add('runtime-version-missing')
        } elseif ($runtimeVersion -notmatch '^2\.\d+\.\d+$') {
            $reasons.Add('runtime-version-invalid')
        } elseif ($baselineVersion -notmatch '^2\.\d+\.\d+$') {
            $reasons.Add('installer-version-invalid')
        } elseif ([version]$runtimeVersion -lt [version]$baselineVersion) {
            $reasons.Add('runtime-version-older-than-installer')
        }

        if (-not [string]::IsNullOrWhiteSpace($runtimePath) -and [System.IO.Path]::IsPathRooted($runtimePath)) {
            try {
                if (-not (Test-Path -LiteralPath $runtimePath -PathType Leaf)) {
                    $reasons.Add('runtime-file-missing')
                } else {
                    $runtimeItem = Get-Item -LiteralPath $runtimePath -Force
                    if (($runtimeItem.Attributes -band [System.IO.FileAttributes]::ReparsePoint) -ne 0) {
                        $reasons.Add('runtime-file-unavailable')
                    } else {
                        if ($runtimeSizeValid -and $runtimeItem.Length -ne $runtimeSize) { $reasons.Add('runtime-size-mismatch') }
                        if ($runtimeShaValid) {
                            $actualRuntimeSha256 = Get-FileSha256 -Path $runtimeItem.FullName
                            if (-not $actualRuntimeSha256.Equals($runtimeSha256, [StringComparison]::OrdinalIgnoreCase)) { $reasons.Add('runtime-sha256-mismatch') }
                        }
                    }
                }
            } catch {
                $reasons.Add('runtime-file-unreadable')
            }
        }
    }

    $matrixProperty = $Evidence.PSObject.Properties['matrix']
    $matrix = if ($null -eq $matrixProperty -or $null -eq $matrixProperty.Value) { @() } else { @($matrixProperty.Value) }
    if ($matrix.Count -eq 0) {
        $reasons.Add('matrix-missing')
    } else {
        $seenCases = @{}
        foreach ($entry in $matrix) {
            if ($null -eq $entry) {
                $reasons.Add('matrix-entry-invalid')
                continue
            }
            $caseProperty = $entry.PSObject.Properties['case']
            $resultProperty = $entry.PSObject.Properties['result']
            $case = if ($null -eq $caseProperty) { '' } else { [string]$caseProperty.Value }
            $result = if ($null -eq $resultProperty) { '' } else { [string]$resultProperty.Value }
            if ([string]::IsNullOrWhiteSpace($case)) {
                $reasons.Add('matrix-case-missing')
                continue
            }
            if ($seenCases.ContainsKey($case)) { $reasons.Add("matrix-case-duplicate:$case") } else { $seenCases[$case] = $true }
            if ($result -ne 'passed') { $reasons.Add("matrix-result-not-passed:$case") }
        }
        foreach ($requiredCase in $requiredMatrixCases) {
            if (-not $seenCases.ContainsKey($requiredCase)) { $reasons.Add("matrix-case-missing:$requiredCase") }
        }
    }

    return [ordered]@{
        status = if ($reasons.Count -eq 0) { 'accepted' } else { 'unverified' }
        evaluatedAtUtc = $EvaluatedAtUtc.ToUniversalTime().ToString('o')
        maxAgeDays = $maxAgeDays
        ageDays = $ageDays
        currentSourceRevision = $currentSourceRevision
        evidenceSourceRevision = if ([string]::IsNullOrWhiteSpace($evidenceSourceRevision)) { 'unavailable' } else { $evidenceSourceRevision }
        requiredMatrixCases = $requiredMatrixCases
        reasons = @($reasons)
        evidence = $Evidence
    }
}

function Verify-AwsResources {
    if (-not (Test-Path -LiteralPath $awsManifestPath -PathType Leaf)) { throw "AWS CLI installer manifest is missing: $awsManifestPath" }
    $manifest = Get-Content -LiteralPath $awsManifestPath -Raw -Encoding UTF8 | ConvertFrom-Json
    if ([int]$manifest.schemaVersion -ne 1 -or [string]$manifest.platform -ne 'windows-x86_64' -or [string]$manifest.distribution -ne 'official-user-msi') { throw 'AWS CLI installer manifest identity is invalid' }
    if ([string]$manifest.version -notmatch '^2\.\d+\.\d+$') { throw 'AWS CLI installer version is not a v2 semantic version' }
    $sourceUri = [Uri]$manifest.sourceUrl
    if ($sourceUri.Scheme -ne 'https' -or $sourceUri.Host -ne 'awscli.amazonaws.com') { throw 'AWS CLI installer source must be the approved HTTPS AWS host' }
    if ([string]::IsNullOrWhiteSpace([string]$manifest.publisher) -or [string]$manifest.certificateThumbprint -notmatch '^[0-9A-Fa-f]{40}$') { throw 'AWS CLI signer identity is incomplete' }
    $files = @($manifest.installer) + @($manifest.licenseFiles)
    $expectedRelativePaths = @('installer-manifest.json') + @($files | ForEach-Object { [string]$_.relativePath })
    $actualRelativePaths = @(Get-ChildItem -LiteralPath $awsRoot -File -Recurse | ForEach-Object { $_.FullName.Substring($awsRoot.Length + 1).Replace('\', '/') })
    if ((@($expectedRelativePaths | Sort-Object -Unique) -join "`n") -ne (@($actualRelativePaths | Sort-Object -Unique) -join "`n")) { throw 'AWS CLI resource inventory does not match installer manifest' }
    foreach ($entry in $files) {
        if ([string]$entry.relativePath -ne [string]$entry.fileName -or [string]$entry.relativePath -match '(^|[\\/])\.\.([\\/]|$)|[\\/]') { throw "AWS CLI resource path is not a safe leaf: $($entry.relativePath)" }
        $path = Join-Path $awsRoot ([string]$entry.relativePath)
        if (-not (Test-Path -LiteralPath $path -PathType Leaf)) { throw "AWS CLI resource is missing: $path" }
        $item = Get-Item -LiteralPath $path -Force
        if ($item.Length -ne [long]$entry.size -or (Get-FileSha256 -Path $path) -ne [string]$entry.sha256) { throw "AWS CLI resource hash/size mismatch: $path" }
    }
    $installerPath = Join-Path $awsRoot ([string]$manifest.installer.relativePath)
    $authenticode = Get-Command Get-AuthenticodeSignature -ErrorAction SilentlyContinue
    if ($null -eq $authenticode -and $env:WINDIR) {
        $securityModule = Join-Path $env:WINDIR 'System32\WindowsPowerShell\v1.0\Modules\Microsoft.PowerShell.Security\Microsoft.PowerShell.Security.psd1'
        if (Test-Path -LiteralPath $securityModule -PathType Leaf) { Import-Module -Name $securityModule -Force -ErrorAction Stop }
        $authenticode = Get-Command Get-AuthenticodeSignature -ErrorAction SilentlyContinue
    }
    if ($null -eq $authenticode) { throw 'Get-AuthenticodeSignature is required to verify the bundled AWS MSI' }
    $signature = Get-AuthenticodeSignature -LiteralPath $installerPath
    if ([string]$signature.Status -ne 'Valid' -or $null -eq $signature.SignerCertificate) { throw "AWS CLI MSI Authenticode validation failed: $installerPath" }
    if ([string]$signature.SignerCertificate.Thumbprint -notlike "*$([string]$manifest.certificateThumbprint)*" -or [string]$signature.SignerCertificate.Subject -notlike "*$([string]$manifest.publisher)*") { throw 'AWS CLI MSI signer identity does not match installer manifest' }
    return $manifest
}

$outputRoot = Resolve-InRepositoryPath -Path $OutputDirectory -Description 'OutputDirectory'
$artifactsRoot = Resolve-InRepositoryPath -Path 'artifacts' -Description 'artifacts root'
if (-not $outputRoot.StartsWith($artifactsRoot + [System.IO.Path]::DirectorySeparatorChar, [System.StringComparison]::OrdinalIgnoreCase)) { throw 'OutputDirectory must stay inside artifacts' }
$tauriConfig = Get-Content -LiteralPath $tauriConfigPath -Raw -Encoding UTF8 | ConvertFrom-Json
if (@($tauriConfig.bundle.externalBin).Count -gt 0) { throw 'Static bundle.externalBin must stay empty' }
$awsManifest = Verify-AwsResources
$expectedStaticResources = [ordered]@{}
foreach ($entry in @($awsManifest.installer) + @($awsManifest.licenseFiles)) {
    $expectedStaticResources["../release/aws-cli/windows-x86_64/$($entry.relativePath)"] = "aws-cli/$($entry.relativePath)"
}
$expectedStaticResources['../release/aws-cli/windows-x86_64/installer-manifest.json'] = 'aws-cli/installer-manifest.json'
$windowsTauriConfig = Get-Content -LiteralPath $windowsTauriConfigPath -Raw -Encoding UTF8 | ConvertFrom-Json
$actualStaticResourceProperties = @($windowsTauriConfig.bundle.resources.PSObject.Properties)
if ($actualStaticResourceProperties.Count -ne $expectedStaticResources.Count) { throw 'Static Tauri AWS resource inventory does not match installer manifest' }
foreach ($source in $expectedStaticResources.Keys) {
    $property = @($actualStaticResourceProperties | Where-Object { $_.Name -ceq $source })
    if ($property.Count -ne 1 -or [string]$property[0].Value -cne [string]$expectedStaticResources[$source]) { throw "Static Tauri AWS resource mapping is invalid: $source" }
}
$acceptance = if (Test-Path -LiteralPath $acceptancePath -PathType Leaf) { Get-Content -LiteralPath $acceptancePath -Raw -Encoding UTF8 | ConvertFrom-Json } else { [pscustomobject]@{ schemaVersion = 0; platform = ''; sourceRevision = ''; runtime = $null; matrix = @() } }

$productName = [string]$tauriConfig.productName
$binaryName = if ([string]::IsNullOrWhiteSpace([string]$tauriConfig.mainBinaryName)) { $productName } else { [string]$tauriConfig.mainBinaryName }
$productVersion = [string]$tauriConfig.version
$releaseOutputPath = Join-Path $outputRoot "$productName-$productVersion-windows"
Assert-GeneratedChildPath -Path $releaseOutputPath -ParentPath $outputRoot -Description 'Release output'

Push-Location $repoRoot
try {
    Invoke-Native node scripts/check-release-version.mjs
    Invoke-Native pnpm verify
    $verifiedAtUtc = [DateTimeOffset]::UtcNow
    $sourceMetadata = Get-SourceMetadata
    $awsAcceptanceSummary = Get-AwsAcceptanceSummary -Evidence $acceptance -CurrentSource $sourceMetadata -EvaluatedAtUtc $verifiedAtUtc -InstallerManifest $awsManifest
    $resourceMap = [ordered]@{}
    foreach ($entry in @($awsManifest.installer) + @($awsManifest.licenseFiles)) { $resourceMap[(Join-Path $awsRoot ([string]$entry.relativePath))] = "aws-cli/$($entry.relativePath)" }
    $resourceMap[$awsManifestPath] = 'aws-cli/installer-manifest.json'
    $tempRoot = Join-Path $repoRoot 'tmp\package-release'
    New-Item -ItemType Directory -Force -Path $tempRoot | Out-Null
    $temporaryTauriConfigPath = Join-Path $tempRoot "tauri.aws-cli.$([guid]::NewGuid().ToString('N')).json"
    Write-Utf8Json -Value ([ordered]@{ bundle = [ordered]@{ resources = $resourceMap } }) -Path $temporaryTauriConfigPath
    $targetMetadata = (& cargo metadata --no-deps --format-version 1) -join [Environment]::NewLine
    if ($LASTEXITCODE -ne 0) { throw 'cargo metadata failed' }
    $targetDirectory = [System.IO.Path]::GetFullPath(([string](($targetMetadata | ConvertFrom-Json).target_directory))).TrimEnd('\', '/')
    if (-not $targetDirectory.StartsWith($repoPrefix, [System.StringComparison]::OrdinalIgnoreCase)) { throw "Cargo target directory escaped repository: $targetDirectory" }
    $releaseBinaryPath = Join-Path (Join-Path $targetDirectory 'release') "$binaryName.exe"
    $nsisBundlePath = Join-Path (Join-Path (Join-Path $targetDirectory 'release') 'bundle') 'nsis'
    # Keep developer profile and checkout paths out of Rust source locations in the shipped executable.
    $originalRustFlags = $env:CARGO_ENCODED_RUSTFLAGS
    try {
        $rustFlags = @()
        if ($originalRustFlags) { $rustFlags += $originalRustFlags }
        elseif ($env:RUSTFLAGS) { $rustFlags += $env:RUSTFLAGS.Trim() -split '\s+' }
        if ($env:USERPROFILE) { $rustFlags += "--remap-path-prefix=$env:USERPROFILE=/build/user" }
        if ($env:CARGO_HOME) { $rustFlags += "--remap-path-prefix=$env:CARGO_HOME=/build/cargo" }
        $rustFlags += "--remap-path-prefix=$repoRoot=/build/filetools"
        $env:CARGO_ENCODED_RUSTFLAGS = $rustFlags -join [char]31
        if ($Target -in @('All', 'Nsis')) {
            Preserve-GeneratedDirectory -Path $nsisBundlePath -ParentPath (Join-Path $targetDirectory 'release\bundle') -Description 'NSIS bundle output'
            Invoke-Native pnpm exec tauri build --bundles nsis --ci --config $temporaryTauriConfigPath
        } else { Invoke-Native pnpm exec tauri build --no-bundle --ci --config $temporaryTauriConfigPath }
    } finally {
        $env:CARGO_ENCODED_RUSTFLAGS = $originalRustFlags
    }
    if (-not (Test-Path -LiteralPath $releaseBinaryPath -PathType Leaf)) { throw "Tauri release binary was not produced: $releaseBinaryPath" }
    Invoke-Native -Command 'node' -Arguments @('scripts/check-release-privacy.mjs', $releaseBinaryPath)
    New-Item -ItemType Directory -Force -Path $outputRoot | Out-Null
    Preserve-GeneratedDirectory -Path $releaseOutputPath -ParentPath $outputRoot -Description 'Release output'
    New-Item -ItemType Directory -Path $releaseOutputPath | Out-Null
    $artifacts = @()
    if ($Target -in @('All', 'Nsis')) {
        $installers = @(Get-ChildItem -LiteralPath $nsisBundlePath -File -Filter '*.exe')
        if ($installers.Count -ne 1) { throw "Expected exactly one NSIS installer, found $($installers.Count)" }
        $destination = Join-Path $releaseOutputPath $installers[0].Name
        Copy-Item -LiteralPath $installers[0].FullName -Destination $destination
        $artifacts += [ordered]@{ type = 'nsis'; path = $installers[0].Name; size = (Get-Item -LiteralPath $destination).Length; sha256 = Get-FileSha256 -Path $destination }
        # Signed updates are opt-in for release builders. No release key is bundled with FileTools.
        $keyPath = Join-Path $env:LOCALAPPDATA 'FileToolsRelease\signing-key.dpapi'
        if (Test-Path -LiteralPath $keyPath -PathType Leaf) {
            Invoke-Native -Command 'cargo' -Arguments @('run', '--locked', '-p', 'filetools-tauri', '--example', 'sign_update', '--', $releaseOutputPath)
            Invoke-Native -Command 'node' -Arguments @('scripts/verify-update.mjs', $releaseOutputPath)
            foreach ($asset in @('latest.json', ($installers[0].Name + '.sig'))) {
                $assetPath = Join-Path $releaseOutputPath $asset
                $artifacts += [ordered]@{ type = 'updater'; path = $asset; size = (Get-Item -LiteralPath $assetPath).Length; sha256 = Get-FileSha256 -Path $assetPath }
            }
        } else {
            Write-Warning 'Missing Windows release key. Offline installer only. Do not publish this build to the update channel.'
        }
    }
    if ($Target -in @('All', 'Portable')) {
        $stage = Join-Path $releaseOutputPath '.portable-stage'
        New-Item -ItemType Directory -Path $stage | Out-Null
        $portableBinary = Join-Path $stage "$productName.exe"
        Copy-Item -LiteralPath $releaseBinaryPath -Destination $portableBinary
        $portableAws = Join-Path $stage 'aws-cli'
        New-Item -ItemType Directory -Path $portableAws | Out-Null
        foreach ($entry in @($awsManifest.installer) + @($awsManifest.licenseFiles)) { Copy-Item -LiteralPath (Join-Path $awsRoot ([string]$entry.relativePath)) -Destination (Join-Path $portableAws ([string]$entry.relativePath)) }
        Copy-Item -LiteralPath $awsManifestPath -Destination (Join-Path $portableAws 'installer-manifest.json')
        $portableFiles = @([ordered]@{ path = "$productName.exe"; size = (Get-Item -LiteralPath $portableBinary).Length; sha256 = Get-FileSha256 -Path $portableBinary })
        foreach ($entry in @($awsManifest.installer) + @($awsManifest.licenseFiles)) { $portableFiles += [ordered]@{ path = "aws-cli/$($entry.relativePath)"; size = [long]$entry.size; sha256 = [string]$entry.sha256 } }
        $portableFiles += [ordered]@{ path = 'aws-cli/installer-manifest.json'; size = (Get-Item -LiteralPath $awsManifestPath).Length; sha256 = Get-FileSha256 -Path $awsManifestPath }
        $portableManifest = [ordered]@{ schemaVersion = 3; productName = $productName; productVersion = $productVersion; identifier = [string]$tauriConfig.identifier; verifiedAtUtc = $verifiedAtUtc.ToString('o'); source = $sourceMetadata; awsCliAcceptance = $awsAcceptanceSummary; awsCliInstaller = [ordered]@{ version = [string]$awsManifest.version; distribution = [string]$awsManifest.distribution; platform = [string]$awsManifest.platform; sourceUrl = [string]$awsManifest.sourceUrl; files = @($portableFiles | Where-Object { $_.path -like 'aws-cli/*' }) }; files = $portableFiles }
        Write-Utf8Json -Value $portableManifest -Path (Join-Path $stage 'release-manifest.json')
        $zipPath = Join-Path $releaseOutputPath "$productName-$productVersion-windows-portable.zip"
        Add-Type -AssemblyName System.IO.Compression
        $zipStream = [System.IO.File]::Open($zipPath, [System.IO.FileMode]::CreateNew, [System.IO.FileAccess]::ReadWrite, [System.IO.FileShare]::None)
        $zipArchive = [System.IO.Compression.ZipArchive]::new($zipStream, [System.IO.Compression.ZipArchiveMode]::Create)
        try {
            foreach ($archivePath in @($portableFiles | ForEach-Object { [string]$_.path }) + 'release-manifest.json') {
                $entry = $zipArchive.CreateEntry($archivePath, [System.IO.Compression.CompressionLevel]::Optimal)
                $sourcePath = Join-Path $stage $archivePath
                $sourceStream = [System.IO.File]::OpenRead($sourcePath)
                $entryStream = $entry.Open()
                try { $sourceStream.CopyTo($entryStream) }
                finally { $entryStream.Dispose(); $sourceStream.Dispose() }
            }
        } finally {
            $zipArchive.Dispose()
        }
        Assert-GeneratedChildPath -Path $stage -ParentPath $releaseOutputPath -Description 'Portable staging directory'
        $stageItem = Get-Item -LiteralPath $stage -Force
        if (($stageItem.Attributes -band [System.IO.FileAttributes]::ReparsePoint) -ne 0) { throw "Portable staging directory must not be a reparse point: $stage" }
        foreach ($file in $portableFiles) {
            [System.IO.File]::Delete((Join-Path $stage $file.path))
        }
        [System.IO.File]::Delete((Join-Path $stage 'release-manifest.json'))
        [System.IO.Directory]::Delete($portableAws)
        [System.IO.Directory]::Delete($stage)
        $artifacts += [ordered]@{ type = 'portable'; path = [System.IO.Path]::GetFileName($zipPath); size = (Get-Item -LiteralPath $zipPath).Length; sha256 = Get-FileSha256 -Path $zipPath }
    }
    Write-Utf8Json -Value ([ordered]@{ schemaVersion = 3; productName = $productName; productVersion = $productVersion; identifier = [string]$tauriConfig.identifier; target = $Target.ToLowerInvariant(); verifiedAtUtc = $verifiedAtUtc.ToString('o'); builtAtUtc = [DateTimeOffset]::UtcNow.ToString('o'); source = $sourceMetadata; awsCliAcceptance = $awsAcceptanceSummary; awsCliInstaller = [ordered]@{ version = [string]$awsManifest.version; distribution = [string]$awsManifest.distribution; platform = [string]$awsManifest.platform; sourceUrl = [string]$awsManifest.sourceUrl; sha256 = [string]$awsManifest.installer.sha256; size = [long]$awsManifest.installer.size }; artifacts = @($artifacts | Sort-Object path) }) -Path (Join-Path $releaseOutputPath 'release-manifest.json')
    $checksumLines = @(Get-ChildItem -LiteralPath $releaseOutputPath -File | Where-Object { $_.Name -ne 'SHA256SUMS.txt' -and ($_.Extension -in @('.exe', '.zip', '.sig') -or $_.Name -eq 'latest.json' -or $_.Name -eq 'release-manifest.json') } | Sort-Object Name | ForEach-Object { "$(Get-FileSha256 -Path $_.FullName) *$($_.Name)" })
    $checksumPath = Join-Path $releaseOutputPath 'SHA256SUMS.txt'
    $checksumEncoding = New-Object System.Text.UTF8Encoding($false)
    [System.IO.File]::WriteAllText($checksumPath, (($checksumLines -join [Environment]::NewLine) + [Environment]::NewLine), $checksumEncoding)
} finally {
    if ($null -ne $temporaryTauriConfigPath -and (Test-Path -LiteralPath $temporaryTauriConfigPath -PathType Leaf)) { Remove-Item -LiteralPath $temporaryTauriConfigPath -Force }
    Pop-Location
}

Get-ChildItem -LiteralPath $releaseOutputPath -File | Sort-Object Name | Select-Object Name, Length, LastWriteTime
