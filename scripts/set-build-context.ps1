param([switch]$InstallToolchain)
$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $PSScriptRoot
Push-Location $root
try {
    $config = Get-Content -LiteralPath rust-toolchain.toml -Raw
    $channel = [regex]::Match($config, '(?m)^channel\s*=\s*"(\d+\.\d+\.\d+)"').Groups[1].Value
    if (-not $channel) { throw 'Expected an exact Rust release in rust-toolchain.toml.' }
    if ($InstallToolchain) {
        & rustup toolchain install $channel --profile minimal --component rustfmt --component clippy
        if ($LASTEXITCODE -ne 0) { throw "Could not install pinned Rust $channel." }
    }
    $compiler = (& rustc --version)
    if ($LASTEXITCODE -ne 0 -or -not $compiler.StartsWith("rustc $channel ")) {
        throw "Active Rust compiler does not match pinned $channel. Actual: $compiler"
    }
    $source = (& git rev-parse --verify HEAD)
    if ($LASTEXITCODE -ne 0 -or $source -notmatch '^[0-9a-f]{40}$') { throw 'A full Git checkout is required.' }
    $dirty = & git status --porcelain --untracked-files=normal
    if ($LASTEXITCODE -ne 0 -or ($dirty -join [Environment]::NewLine).Trim()) { throw 'Candidate checkout must be clean.' }
    $env:CAMEL_BUILD_SOURCE = $source
    if ($env:GITHUB_ACTIONS -eq 'true' -and $env:GITHUB_ENV) {
        "CAMEL_BUILD_SOURCE=$source" | Out-File -FilePath $env:GITHUB_ENV -Encoding utf8 -Append
    }
    Write-Host "Candidate $source using $compiler"
} finally {
    Pop-Location
}
