# RWSM release packager.
#
# Builds dist\RWSM-<ver>-win64\ (and a .zip of it): everything a clean Windows PC needs to set up
# the macOS runtime and run Mac apps, and nothing from this machine (no runtime disk, no apps
# list, no keys). macOS itself is never shipped: setup downloads it from Apple
# on the user's PC.
#
# Layout (paths the code resolves relative to the install root):
#   bin\                      rwsm.exe, rwsmd.exe, rwsm-vm.exe, RwsmManager.exe, rwsmlaunch.exe, and WinUI for the window
#   src\rwsm-guest\...         scripts RWSM copies into macOS (install, trim, shrink, first boot)
#   runtime\rwsm-kext\        RWSM's kernel extension, with which macOS draws on the PC's GPU
#   LICENSES\, LICENSE, NOTICE, THIRD_PARTY_NOTICES.md
param([string]$Version = "0.2.0", [switch]$NoZip, [string]$BinDir = "")

$ErrorActionPreference = 'Stop'
$root  = Split-Path -Parent $PSScriptRoot
if ($Version -notmatch '^[0-9A-Za-z][0-9A-Za-z._-]*$') { throw 'Invalid package version' }
$stage = Join-Path $root "dist\RWSM-$Version-win64"
$zip   = Join-Path $root "dist\RWSM-$Version-win64.zip"
if (-not $BinDir) { $BinDir = Join-Path $root 'build\native\bin\Release' }

function Copy-Dir($from, $to, [string[]]$excludeFiles = @(), [string[]]$excludeDirs = @()) {
    New-Item -ItemType Directory -Force -Path $to | Out-Null
    $args = @($from, $to, '/E', '/NFL', '/NDL', '/NJH', '/NJS', '/NP', '/R:1', '/W:1')
    if ($excludeFiles.Count) { $args += '/XF'; $args += $excludeFiles }
    if ($excludeDirs.Count)  { $args += '/XD'; $args += $excludeDirs }
    & robocopy @args | Out-Null
    if ($LASTEXITCODE -ge 8) { throw "copy failed: $from -> $to (robocopy $LASTEXITCODE)" }
}

# Fresh stage every time: an old one may hold files this version doesn't have.
$distRoot = [IO.Path]::GetFullPath((Join-Path $root 'dist')) + [IO.Path]::DirectorySeparatorChar
if (-not [IO.Path]::GetFullPath($stage).StartsWith($distRoot, [StringComparison]::OrdinalIgnoreCase)) { throw 'Stage must remain inside dist' }
if (Test-Path $stage) { Remove-Item -LiteralPath $stage -Recurse -Force }
New-Item -ItemType Directory -Force -Path "$stage\bin" | Out-Null

# 1. RWSM itself, and the WinUI libraries, resources and texts its window needs.
foreach ($exe in 'rwsm.exe', 'rwsmd.exe', 'rwsm-vm.exe', 'RwsmManager.exe', 'rwsmlaunch.exe') {
    $p = Join-Path $BinDir $exe
    if (-not (Test-Path $p)) { throw "missing $exe - build first (cmake --build build\native)" }
    # The package ships no Visual C++ runtime; a plain cargo build would need one.
    $text = [Text.Encoding]::ASCII.GetString([IO.File]::ReadAllBytes($p))
    if ($text -match 'vcruntime140') { throw "$exe needs the Visual C++ runtime - build with cmake, not cargo alone" }
    if ($exe -eq 'rwsm-vm.exe') {
        # Without the key (src\rwsm-runtime\build.rs) it builds but can't start macOS.
        $keyFile = Join-Path $root 'cache\apple-smc.key'
        if (-not (Test-Path $keyFile) -or -not $text.Contains((Get-Content -Raw $keyFile).Trim())) { throw 'rwsm-vm.exe was built without cache\apple-smc.key' }
    }
    Copy-Item $p "$stage\bin\" -Force
}
if (-not (Test-Path (Join-Path $BinDir 'Microsoft.UI.Xaml.Controls.pri'))) { throw 'missing WinUI files - build first (cmake --build build\native)' }
Copy-Item (Join-Path $BinDir '*') "$stage\bin\" -Include '*.dll', '*.pri' -Force
Copy-Dir (Join-Path $BinDir 'Microsoft.UI.Xaml') "$stage\bin\Microsoft.UI.Xaml"
foreach ($mui in Get-ChildItem (Join-Path $BinDir '*\*.mui')) {
    New-Item -ItemType Directory -Force -Path "$stage\bin\$($mui.Directory.Name)" | Out-Null
    Copy-Item $mui.FullName "$stage\bin\$($mui.Directory.Name)\" -Force
}
foreach ($d in 'agent', 'provision') {
    Copy-Dir (Join-Path $root "src\rwsm-guest\$d") "$stage\src\rwsm-guest\$d"
}

# 2. RWSM's extension for macOS, src\rwsm-kext, is made here: the normal build doesn't need Rust's target for Macs.
& cargo run --quiet --release --locked --manifest-path (Join-Path $root 'src\Cargo.toml') --target-dir (Join-Path $root 'build\native\cargo') -p rwsm-kext -- "$stage\runtime\rwsm-kext"
if ($LASTEXITCODE -ne 0) { throw "RWSM's extension for macOS couldn't be built. It needs Rust's target for Macs: rustup target add x86_64-apple-darwin" }

# 3. Licences.
& (Join-Path $PSScriptRoot 'copy-licenses.ps1') -Root $root -Stage $stage

# 4. Nothing personal may be in the package.
$leaks = Get-ChildItem $stage -Recurse -Force | Where-Object {
    $_.FullName -match '\\(webview2|EBWebView|vms|installers|base|snapshots)(\\|$)' -or
    $_.Name -in @('apps.json', 'id_ed25519', 'id_ed25519.pub', 'password', 'runtime-ready.json', 'license-acceptance.json', 'recent-apps.txt') -or
    $_.Extension -in @('.qcow2', '.img', '.dmg')
}
if ($leaks) { $leaks | ForEach-Object { Write-Host "  leak: $($_.FullName)" }; throw "the package contains files from this machine" }

$size = (Get-ChildItem $stage -Recurse -File | Measure-Object Length -Sum).Sum
Write-Host ("Staged {0} ({1:N0} MB)" -f $stage, ($size / 1MB))
if (-not $NoZip) {
    if (Test-Path $zip) { Remove-Item -Force $zip }
    & "$env:SystemRoot\System32\tar.exe" -a -cf $zip -C (Split-Path $stage) (Split-Path $stage -Leaf)
    if ($LASTEXITCODE -ne 0) { throw "zip failed" }
    Write-Host ("Packaged {0} ({1:N0} MB)" -f $zip, ((Get-Item $zip).Length / 1MB))
}
