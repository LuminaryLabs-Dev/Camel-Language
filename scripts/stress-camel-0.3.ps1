param(
    [string]$Camel = "",
    [Parameter(Mandatory = $true)][string]$Model1,
    [Parameter(Mandatory = $true)][string]$Model2,
    [Parameter(Mandatory = $true)][string]$Model3,
    [Parameter(Mandatory = $true)][string]$Model4,
    [Parameter(Mandatory = $true)][string]$Model5,
    [ValidateRange(512, 100000)]
    [int]$PromptChars = 8192,
    [ValidateRange(1, 3600)]
    [int]$TimeoutSeconds = 600,
    [ValidateRange(1, 10000000)]
    [int]$TokenBudget = 32768,
    [switch]$ValidateOnly,
    [switch]$KeepArtifacts
)

$ErrorActionPreference = "Stop"
$Models = @($Model1, $Model2, $Model3, $Model4, $Model5)

if (-not $Camel) {
    $localCli = Join-Path $PSScriptRoot "../runtime/target/release/camel.exe"
    if (Test-Path -LiteralPath $localCli -PathType Leaf) {
        $Camel = $localCli
    } else {
        $command = Get-Command camel -ErrorAction SilentlyContinue
        if (-not $command) { throw "Pass -Camel <path> or put camel.exe on PATH." }
        $Camel = $command.Source
    }
}
$Camel = (Resolve-Path -LiteralPath $Camel).Path
if (-not (Test-Path -LiteralPath $Camel -PathType Leaf)) { throw "Camel executable not found: $Camel" }
if (@($Models | ForEach-Object { $_.Trim() } | Where-Object { $_ } | Select-Object -Unique).Count -ne 5) {
    throw "Supply five non-empty, distinct model IDs with -Model1 through -Model5."
}

$temporaryRoot = [IO.Path]::GetFullPath([IO.Path]::GetTempPath())
$work = Join-Path $temporaryRoot ("camel-stress-" + [guid]::NewGuid().ToString("N"))
New-Item -ItemType Directory -Path $work | Out-Null

function Invoke-CamelExpectedFailure {
    param([string]$Name, [string[]]$Arguments, [string]$ExpectedText)
    $output = & $Camel @Arguments 2>&1
    $code = $LASTEXITCODE
    $text = $output -join [Environment]::NewLine
    if ($code -eq 0) { throw "$Name unexpectedly succeeded." }
    if ($text -notmatch [regex]::Escape($ExpectedText)) {
        throw "$Name failed for the wrong reason (exit $code):`n$text"
    }
    Write-Host "PASS $Name (expected exit $code)"
}

$previousModelEnvironment = @{}
try {
    $stepSource = Join-Path $work "step-budget.camel"
    [IO.File]::WriteAllText($stepSource, @'
workflow int Main() {
    int value = 0;
    while (true) { value = value + 1; }
    return value;
}
'@, [Text.UTF8Encoding]::new($false))
    Invoke-CamelExpectedFailure "step budget" @("run", $stepSource, "--steps", "128") "execution step budget exhausted"

    $toolSource = Join-Path $work "tool-budget.camel"
    [IO.File]::WriteAllText($toolSource, @'
tool int Measure(string value) { handler = "text.length"; }
workflow int Main() {
    Measure("first");
    Measure("second");
    return 0;
}
'@, [Text.UTF8Encoding]::new($false))
    Invoke-CamelExpectedFailure "run-wide tool-call budget" @("run", $toolSource, "--tool-calls", "1") "tool-call budget exhausted"

    $deadlineSource = Join-Path $work "deadline.camel"
    [IO.File]::WriteAllText($deadlineSource, "workflow int Main() { while (true) { } return 0; }", [Text.UTF8Encoding]::new($false))
    Invoke-CamelExpectedFailure "total run deadline" @("run", $deadlineSource, "--steps", "100000000", "--timeout-seconds", "1") "execution deadline exceeded"

    # Check and execute the same source distributed with Camel.
    $modelsSource = Join-Path (Split-Path -Parent $PSScriptRoot) "Camel/examples/stress_five_models.camel"
    if (-not (Test-Path -LiteralPath $modelsSource -PathType Leaf)) {
        throw "Missing checked-in stress workflow: $modelsSource"
    }
    $checkOutput = & $Camel check $modelsSource 2>&1
    if ($LASTEXITCODE -ne 0) { throw "Five-model stress program did not compile:`n$($checkOutput -join [Environment]::NewLine)" }
    Write-Host "PASS five-model stress program compiles"
    if ($ValidateOnly) {
        Write-Host "Validation only; no model requests sent."
        return
    }

    # Only live mode configures models or explicitly approves inference.
    for ($index = 0; $index -lt 5; $index++) {
        $name = "CAMEL_STRESS_MODEL_$($index + 1)"
        $previousModelEnvironment[$name] = [Environment]::GetEnvironmentVariable($name, "Process")
        [Environment]::SetEnvironmentVariable($name, $Models[$index].Trim(), "Process")
    }

    $seed = "Review this release candidate. Identify correctness risks, resource exhaustion risks, and missing safety controls. Be specific and return only the declared Review record. Supporting context: the system must handle concurrent work, bounded execution, model failures, typed outputs, and safe cancellation. `n"
    $prompt = $seed
    while ($prompt.Length -lt $PromptChars) { $prompt += $seed }
    $prompt = $prompt.Substring(0, $PromptChars)
    Write-Host "Running five distinct models concurrently; prompt length $($prompt.Length), token budget $TokenBudget, deadline ${TimeoutSeconds}s."
    $endpoint = if ($env:CAMEL_LM_ENDPOINT) { $env:CAMEL_LM_ENDPOINT } else { "http://localhost:1234" }
    Write-Host "Endpoint: $endpoint"

    $arguments = @(
        "run", $modelsSource, "--json", "--steps", "100000", "--tool-calls", "256",
        "--tokens", "$TokenBudget", "--timeout-seconds", "$TimeoutSeconds", "--approve", "model", "--", $prompt
    )
    $output = & $Camel @arguments 2>&1
    $code = $LASTEXITCODE
    $text = $output -join [Environment]::NewLine
    if ($code -ne 0) { throw "Five-model stress run failed (exit $code):`n$text" }
    try { $execution = $text | ConvertFrom-Json } catch { throw "Camel did not return valid JSON:`n$text" }
    $reviews = @($execution.value)
    if ($reviews.Count -ne 5) { throw "Expected 5 model reviews, received $($reviews.Count)." }
    for ($index = 0; $index -lt 5; $index++) {
        $review = $reviews[$index]
        if ([string]::IsNullOrWhiteSpace($review.summary)) { throw "Model $($index + 1) returned an empty summary." }
        if ($null -eq $review.risks -or $review.score -lt 0 -or $review.score -gt 100) {
            throw "Model $($index + 1) returned an invalid typed review."
        }
        Write-Host "PASS model $($index + 1): $($Models[$index]) (score $($review.score), $(@($review.risks).Count) risks)"
    }
    Write-Host "PASS five-model parallel run; logs captured: $(@($execution.logs).Count)"
    Write-Host "Note: this exercises current runtime limits and provider-reported token accounting. It does not test checkpoint, replay, approval-denial, evidence-provenance, or library-lock behavior."
} finally {
    foreach ($name in $previousModelEnvironment.Keys) {
        [Environment]::SetEnvironmentVariable($name, $previousModelEnvironment[$name], "Process")
    }
    if (-not $KeepArtifacts) {
        $resolvedWork = [IO.Path]::GetFullPath($work)
        if ($resolvedWork.StartsWith($temporaryRoot, [StringComparison]::OrdinalIgnoreCase) -and $resolvedWork -match 'camel-stress-[0-9a-f]{32}$') {
            Remove-Item -LiteralPath $resolvedWork -Recurse -Force
        }
    } else {
        Write-Host "Stress artifacts kept at $work"
    }
}
