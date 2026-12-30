# Copies the reviewed, version-controlled notice bundle into a release stage.
# No downloads, runtime changes or deletion. Missing required texts fail packaging.
param(
    [Parameter(Mandatory = $true)][string]$Root,
    [Parameter(Mandatory = $true)][string]$Stage
)
$ErrorActionPreference = 'Stop'
$required = @(
    'LICENSE', 'NOTICE', 'THIRD_PARTY_NOTICES.md',
    'LICENSES/third-party/Rust-crates-LICENSES.txt', 'LICENSES/third-party/WebView2-LICENSE.txt'
)
foreach ($relative in $required) {
    if (-not (Test-Path -LiteralPath (Join-Path $Root $relative) -PathType Leaf)) {
        throw "Missing required release license/notice: $relative"
    }
}
foreach ($relative in $required) {
    $destination = Join-Path $Stage $relative
    New-Item -ItemType Directory -Path (Split-Path -Parent $destination) -Force | Out-Null
    Copy-Item -LiteralPath (Join-Path $Root $relative) -Destination $destination -Force
}
