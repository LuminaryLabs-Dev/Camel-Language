param(
    [string]$Output = "",
    [switch]$IncludeStudio,
    [string]$Target = ""
)
$ErrorActionPreference = "Stop"
$repositoryRoot = Split-Path -Parent $PSScriptRoot
$hostInfo = & rustc -vV
if ($LASTEXITCODE -ne 0) { throw "Rust is required to identify the build target." }
$hostTarget = (($hostInfo | Where-Object { $_ -match '^host: ' }) -replace '^host: ', '').Trim()
if (-not $Target) { $Target = $hostTarget }
if ($Target -notmatch '^(x86_64|aarch64)-(pc-windows-msvc|unknown-linux-gnu|apple-darwin)$') {
    throw "Unsupported distribution target: $Target. Use a Windows MSVC, Linux GNU, or macOS x86_64/aarch64 target."
}
$architecture = $Matches[1]
$platform = if ($Target.Contains('windows')) { 'windows' } elseif ($Target.Contains('darwin')) { 'macos' } else { 'linux' }
$extension = if ($platform -eq 'windows') { '.exe' } else { '' }
$setupName = if ($platform -eq 'windows') { 'Camel-Setup.exe' } else { 'camel-setup' }
if ($Target -ne $hostTarget) {
    throw 'Verified candidate packaging requires a native target so every executable can be inspected.'
}
$semanticVersion = & python -B (Join-Path $repositoryRoot 'scripts/verify-build.py') version
if ($LASTEXITCODE -ne 0 -or -not $semanticVersion) { throw 'Could not verify first-party package versions.' }
$version = "v.$semanticVersion"
if (-not $Output) {
    $sourceRevision = & git -C $repositoryRoot rev-parse --verify HEAD
    if ($LASTEXITCODE -ne 0 -or $sourceRevision -notmatch '^[0-9a-f]{40}
    $studioSuffix = if ($IncludeStudio) { '-studio' } else { '' }
    $Output = "Camel/dist/Camel-$version-$platform-$architecture$studioSuffix-$shortRevision-setup.zip"
}
$destination = if ([IO.Path]::IsPathRooted($Output)) { [IO.Path]::GetFullPath($Output) } else { [IO.Path]::GetFullPath((Join-Path $repositoryRoot $Output)) }
if (Test-Path -LiteralPath $destination) { throw "Archive already exists: $destination. Choose a different -Output to preserve it." }

function Get-BinaryPath([string]$crate, [string]$binary) {
    $specific = Join-Path $repositoryRoot "$crate/target/$Target/release/$binary$extension"
    if (Test-Path -LiteralPath $specific -PathType Leaf) { return $specific }
    $native = Join-Path $repositoryRoot "$crate/target/release/$binary$extension"
    if ($Target -eq $hostTarget -and (Test-Path -LiteralPath $native -PathType Leaf)) { return $native }
    throw "Missing $binary for $Target. Build $crate/Cargo.toml in release mode for that target first."
}

$files = [Collections.Generic.List[object]]::new()
function Add-TrackedFiles([string[]]$Paths) {
    $tracked = & git -C $repositoryRoot -c core.quotepath=false ls-files -- @Paths
    if ($LASTEXITCODE -ne 0) { throw 'Could not enumerate tracked distribution sources.' }
    foreach ($relative in $tracked) {
        $files.Add(@{ Source = Join-Path $repositoryRoot $relative; Entry = $relative })
    }
}
# Package current tracked sources only; never sweep ignored or stale local output.
Add-TrackedFiles -Paths @(
    'README.md', 'LICENSE', '.gitignore', '.gitattributes', 'rust-toolchain.toml',
    'build-support', 'runtime/Cargo.toml', 'runtime/Cargo.lock', 'runtime/build.rs',
    'runtime/README.md', 'runtime/src', 'runtime/tests', 'packages/README.md',
    'packages/camel-library-manager', 'installer/Cargo.toml', 'installer/Cargo.lock',
    'installer/build.rs', 'installer/README.md', 'installer/src', 'libraries',
    'studio/Cargo.toml', 'studio/Cargo.lock', 'docs', 'conformance',
    'Camel/examples', 'examples', 'Camel/docs/AUDIO_NOTE_SUMMARIZER.md',
    '.github/workflows', 'scripts/package-preview.ps1', 'scripts/install.sh',
    'scripts/set-build-context.ps1', 'scripts/verify-build.py', 'scripts/verify-distribution.py', 'scripts/tests',
    'Camel/dist/README.md', 'Camel/dist/ARCHIVE_INDEX.json',
    'scripts/stress-camel-0.3.ps1'
)
foreach ($binary in @('camel', 'camel-audio-runtime')) {
    $files.Add(@{ Source = Get-BinaryPath 'runtime' $binary; Entry = "bin/$binary$extension" })
}
$files.Add(@{ Source = Get-BinaryPath 'installer' 'camel-setup'; Entry = $setupName })
if ($platform -ne 'windows') {
    $launcher = if ($platform -eq 'macos') { 'Install-Camel.command' } else { 'install.sh' }
    $files.Add(@{ Source = Join-Path $repositoryRoot 'scripts/install.sh'; Entry = $launcher })
}
if ($IncludeStudio) {
    Add-TrackedFiles -Paths @('studio/build.rs', 'studio/README.md', 'studio/src', 'studio/tests')
    $files.Add(@{ Source = Get-BinaryPath 'studio' 'camel-studio'; Entry = "bin/camel-studio$extension" })
}
foreach ($file in $files) {
    if (-not (Test-Path -LiteralPath $file.Source -PathType Leaf)) { throw "Missing distribution input: $($file.Source)" }
}
$parent = Split-Path -Parent $destination
New-Item -ItemType Directory -Path $parent -Force | Out-Null
$temporary = Join-Path $parent ([IO.Path]::GetRandomFileName() + '.zip')
Add-Type -AssemblyName System.IO.Compression.FileSystem
$receiptPath = [IO.Path]::GetTempFileName()
try {
    $receiptArguments = @((Join-Path $repositoryRoot 'scripts/verify-build.py'), 'receipt', '--target', $Target, '--output', $receiptPath)
    foreach ($file in $files) {
        if ($file.Entry.StartsWith('bin/') -or $file.Entry -eq $setupName) {
            $component = if ($file.Entry -eq $setupName) { 'camel-setup' } else { [IO.Path]::GetFileNameWithoutExtension($file.Entry) }
            $receiptArguments += @('--binary', $file.Source, $file.Entry, $component)
        }
    }
    & python -B @receiptArguments
    if ($LASTEXITCODE -ne 0) { throw 'Candidate build identity verification failed.' }
    $receipt = Get-Content -LiteralPath $receiptPath -Raw | ConvertFrom-Json
    if ($receipt.version -ne $semanticVersion) { throw 'Build receipt version mismatch.' }
    $expectedHashes = @{}
    foreach ($binary in $receipt.binaries) { $expectedHashes[$binary.path] = $binary.sha256 }
    foreach ($pin in $receipt.pins) { $expectedHashes[$pin.path] = $pin.sha256 }
    foreach ($lock in $receipt.locks.PSObject.Properties) { $expectedHashes[$lock.Name] = $lock.Value }
    $files.Add(@{ Source = $receiptPath; Entry = 'BUILD_RECEIPT.json' })
    $archive = [IO.Compression.ZipFile]::Open($temporary, [IO.Compression.ZipArchiveMode]::Create)
    try {
        $manifest = @()
        $payload = @()
        foreach ($file in ($files | Sort-Object Entry)) {
            $entry = [IO.Compression.ZipFileExtensions]::CreateEntryFromFile($archive, $file.Source, $file.Entry, [IO.Compression.CompressionLevel]::Optimal)
            if ($platform -ne 'windows' -and ($file.Entry.StartsWith('bin/') -or $file.Entry -eq $setupName -or $file.Entry -eq 'install.sh' -or $file.Entry -eq 'Install-Camel.command')) {
                $entry.ExternalAttributes = 33261 -shl 16
            }
            $record = @{ path = $file.Entry; sha256 = (Get-FileHash -LiteralPath $file.Source -Algorithm SHA256).Hash.ToLowerInvariant() }
            if ($expectedHashes.ContainsKey($file.Entry) -and $record.sha256 -ne $expectedHashes[$file.Entry]) {
                throw "Verified file changed before packaging: $($file.Entry)"
            }
            $manifest += $record
            if ($file.Entry.StartsWith('bin/') -or $file.Entry.StartsWith('docs/') -or $file.Entry.StartsWith('libraries/') -or $file.Entry.StartsWith('Camel/examples/') -or $file.Entry.StartsWith('examples/') -or $file.Entry -in @('BUILD_RECEIPT.json', 'Camel/dist/README.md', 'Camel/dist/ARCHIVE_INDEX.json', 'README.md', 'LICENSE', 'installer/README.md', 'packages/README.md', 'packages/camel-library-manager/README.md')) { $payload += $record }
        }
        $installerManifest = @{ formatVersion = 1; version = $version; os = $platform; arch = $architecture; files = $payload }
        foreach ($generated in @(@{ Name = 'BUNDLE_MANIFEST.json'; Value = $manifest }, @{ Name = 'INSTALLER_BUNDLE.json'; Value = $installerManifest })) {
            $entry = $archive.CreateEntry($generated.Name)
            $writer = [IO.StreamWriter]::new($entry.Open(), [Text.UTF8Encoding]::new($false))
            try { $writer.Write((ConvertTo-Json -InputObject $generated.Value -Depth 6)) } finally { $writer.Dispose() }
        }
    } finally { $archive.Dispose() }
    Move-Item -LiteralPath $temporary -Destination $destination -ErrorAction Stop
} catch {
    if (Test-Path -LiteralPath $temporary -PathType Leaf) { Remove-Item -LiteralPath $temporary -Force }
    throw
} finally {
    Remove-Item -LiteralPath $receiptPath -Force -ErrorAction SilentlyContinue
}
Write-Output "Created $destination"
Write-Output (Get-FileHash -LiteralPath $destination -Algorithm SHA256).Hash
) { throw 'A Git revision is required to name the candidate.' }
    $shortRevision = $sourceRevision.Substring(0, 12)
    $studioSuffix = if ($IncludeStudio) { '-studio' } else { '' }
    $Output = "Camel/dist/Camel-$version-$platform-$architecture$studioSuffix-setup.zip"
}
$destination = if ([IO.Path]::IsPathRooted($Output)) { [IO.Path]::GetFullPath($Output) } else { [IO.Path]::GetFullPath((Join-Path $repositoryRoot $Output)) }
if (Test-Path -LiteralPath $destination) { throw "Archive already exists: $destination. Choose a different -Output to preserve it." }

function Get-BinaryPath([string]$crate, [string]$binary) {
    $specific = Join-Path $repositoryRoot "$crate/target/$Target/release/$binary$extension"
    if (Test-Path -LiteralPath $specific -PathType Leaf) { return $specific }
    $native = Join-Path $repositoryRoot "$crate/target/release/$binary$extension"
    if ($Target -eq $hostTarget -and (Test-Path -LiteralPath $native -PathType Leaf)) { return $native }
    throw "Missing $binary for $Target. Build $crate/Cargo.toml in release mode for that target first."
}

$files = [Collections.Generic.List[object]]::new()
function Add-TrackedFiles([string[]]$Paths) {
    $tracked = & git -C $repositoryRoot -c core.quotepath=false ls-files -- @Paths
    if ($LASTEXITCODE -ne 0) { throw 'Could not enumerate tracked distribution sources.' }
    foreach ($relative in $tracked) {
        $files.Add(@{ Source = Join-Path $repositoryRoot $relative; Entry = $relative })
    }
}
# Package current tracked sources only; never sweep ignored or stale local output.
Add-TrackedFiles -Paths @(
    'README.md', 'LICENSE', '.gitignore', '.gitattributes', 'rust-toolchain.toml',
    'build-support', 'runtime/Cargo.toml', 'runtime/Cargo.lock', 'runtime/build.rs',
    'runtime/README.md', 'runtime/src', 'runtime/tests', 'packages/README.md',
    'packages/camel-library-manager', 'installer/Cargo.toml', 'installer/Cargo.lock',
    'installer/build.rs', 'installer/README.md', 'installer/src', 'libraries',
    'studio/Cargo.toml', 'studio/Cargo.lock', 'docs', 'conformance',
    'Camel/examples', 'examples', 'Camel/docs/AUDIO_NOTE_SUMMARIZER.md',
    '.github/workflows', 'scripts/package-preview.ps1', 'scripts/install.sh',
    'scripts/set-build-context.ps1', 'scripts/verify-build.py', 'scripts/tests',
    'scripts/stress-camel-0.3.ps1'
)
foreach ($binary in @('camel', 'camel-audio-runtime')) {
    $files.Add(@{ Source = Get-BinaryPath 'runtime' $binary; Entry = "bin/$binary$extension" })
}
$files.Add(@{ Source = Get-BinaryPath 'installer' 'camel-setup'; Entry = $setupName })
if ($platform -ne 'windows') {
    $launcher = if ($platform -eq 'macos') { 'Install-Camel.command' } else { 'install.sh' }
    $files.Add(@{ Source = Join-Path $repositoryRoot 'scripts/install.sh'; Entry = $launcher })
}
if ($IncludeStudio) {
    Add-TrackedFiles -Paths @('studio/build.rs', 'studio/README.md', 'studio/src', 'studio/tests')
    $files.Add(@{ Source = Get-BinaryPath 'studio' 'camel-studio'; Entry = "bin/camel-studio$extension" })
}
foreach ($file in $files) {
    if (-not (Test-Path -LiteralPath $file.Source -PathType Leaf)) { throw "Missing distribution input: $($file.Source)" }
}
$parent = Split-Path -Parent $destination
New-Item -ItemType Directory -Path $parent -Force | Out-Null
$temporary = Join-Path $parent ([IO.Path]::GetRandomFileName() + '.zip')
Add-Type -AssemblyName System.IO.Compression.FileSystem
$receiptPath = [IO.Path]::GetTempFileName()
try {
    $receiptArguments = @((Join-Path $repositoryRoot 'scripts/verify-build.py'), 'receipt', '--target', $Target, '--output', $receiptPath)
    foreach ($file in $files) {
        if ($file.Entry.StartsWith('bin/') -or $file.Entry -eq $setupName) {
            $component = if ($file.Entry -eq $setupName) { 'camel-setup' } else { [IO.Path]::GetFileNameWithoutExtension($file.Entry) }
            $receiptArguments += @('--binary', $file.Source, $file.Entry, $component)
        }
    }
    & python -B @receiptArguments
    if ($LASTEXITCODE -ne 0) { throw 'Candidate build identity verification failed.' }
    $receipt = Get-Content -LiteralPath $receiptPath -Raw | ConvertFrom-Json
    if ($receipt.version -ne $semanticVersion) { throw 'Build receipt version mismatch.' }
    $expectedHashes = @{}
    foreach ($binary in $receipt.binaries) { $expectedHashes[$binary.path] = $binary.sha256 }
    foreach ($pin in $receipt.pins) { $expectedHashes[$pin.path] = $pin.sha256 }
    foreach ($lock in $receipt.locks.PSObject.Properties) { $expectedHashes[$lock.Name] = $lock.Value }
    $files.Add(@{ Source = $receiptPath; Entry = 'BUILD_RECEIPT.json' })
    $archive = [IO.Compression.ZipFile]::Open($temporary, [IO.Compression.ZipArchiveMode]::Create)
    try {
        $manifest = @()
        $payload = @()
        foreach ($file in ($files | Sort-Object Entry)) {
            $entry = [IO.Compression.ZipFileExtensions]::CreateEntryFromFile($archive, $file.Source, $file.Entry, [IO.Compression.CompressionLevel]::Optimal)
            if ($platform -ne 'windows' -and ($file.Entry.StartsWith('bin/') -or $file.Entry -eq $setupName -or $file.Entry -eq 'install.sh' -or $file.Entry -eq 'Install-Camel.command')) {
                $entry.ExternalAttributes = 33261 -shl 16
            }
            $record = @{ path = $file.Entry; sha256 = (Get-FileHash -LiteralPath $file.Source -Algorithm SHA256).Hash.ToLowerInvariant() }
            if ($expectedHashes.ContainsKey($file.Entry) -and $record.sha256 -ne $expectedHashes[$file.Entry]) {
                throw "Verified file changed before packaging: $($file.Entry)"
            }
            $manifest += $record
            if ($file.Entry.StartsWith('bin/') -or $file.Entry.StartsWith('docs/') -or $file.Entry.StartsWith('libraries/') -or $file.Entry.StartsWith('Camel/examples/') -or $file.Entry.StartsWith('examples/') -or $file.Entry -in @('BUILD_RECEIPT.json', 'README.md', 'LICENSE', 'installer/README.md', 'packages/README.md', 'packages/camel-library-manager/README.md')) { $payload += $record }
        }
        $installerManifest = @{ formatVersion = 1; version = $version; os = $platform; arch = $architecture; files = $payload }
        foreach ($generated in @(@{ Name = 'BUNDLE_MANIFEST.json'; Value = $manifest }, @{ Name = 'INSTALLER_BUNDLE.json'; Value = $installerManifest })) {
            $entry = $archive.CreateEntry($generated.Name)
            $writer = [IO.StreamWriter]::new($entry.Open(), [Text.UTF8Encoding]::new($false))
            try { $writer.Write((ConvertTo-Json -InputObject $generated.Value -Depth 6)) } finally { $writer.Dispose() }
        }
    } finally { $archive.Dispose() }
    Move-Item -LiteralPath $temporary -Destination $destination -ErrorAction Stop
} catch {
    if (Test-Path -LiteralPath $temporary -PathType Leaf) { Remove-Item -LiteralPath $temporary -Force }
    throw
} finally {
    Remove-Item -LiteralPath $receiptPath -Force -ErrorAction SilentlyContinue
}
Write-Output "Created $destination"
Write-Output (Get-FileHash -LiteralPath $destination -Algorithm SHA256).Hash
