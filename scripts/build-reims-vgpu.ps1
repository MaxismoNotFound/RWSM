# Builds steelbrain/reims-vgpu (metal2vulkan + reims-graphics-pci QEMU with WHPX)
# using the portable MSYS2 CLANG64 toolchain in <RWSM root>\toolchains\msys64.
# Uses --profile minimal for Rust to avoid extracting 55,000+ rust-docs HTML files on HDD.
# The RWSM root is this script's parent folder, or $env:RWSM_ROOT when set.
# <RWSM root>\upstream\reims-vgpu holds reims-vgpu 26fbaaa67 with RWSM's patches (branch `rwsm`,
# packaging\patches\QEMU-SOURCES.txt), and <RWSM root>\upstream\metal2vulkan-rwsm the metal2vulkan
# its Cargo [patch] points at.

$ErrorActionPreference = 'Stop'
$RwsmRoot = if ($env:RWSM_ROOT) { $env:RWSM_ROOT } else { (Resolve-Path (Join-Path $PSScriptRoot '..')).Path }
$RwsmRoot = $RwsmRoot.TrimEnd('\')
if (Test-Path "$RwsmRoot\env.ps1") { . "$RwsmRoot\env.ps1" }

$msysBash = "$RwsmRoot\toolchains\msys64\usr\bin\bash.exe"
if (-not (Test-Path $msysBash)) {
    throw "MSYS2 not found at $RwsmRoot\toolchains\msys64."
}

# The same folder as an MSYS path: F:\RWSM -> /f/RWSM.
$RwsmMsys = '/' + $RwsmRoot.Substring(0, 1).ToLower() + ($RwsmRoot.Substring(2) -replace '\\', '/')

$env:MSYSTEM = "CLANG64"
$env:CHERE_INVOKING = "1"
$env:REIMS_INSTALL_SKIP_HOST_CHECKS = "1"
# install-ctl.sh of reims-vgpu 26fbaaa67 and later reads both, and stops when either is unset
# (a shell started without the user's environment).
if (-not $env:COMSPEC) { $env:COMSPEC = "$env:SystemRoot\system32\cmd.exe" }
if (-not $env:USERPROFILE) { $env:USERPROFILE = [Environment]::GetFolderPath('UserProfile') }

# Verify whether rustc actually works; if not, install minimal Rust toolchain cleanly
$rustcOk = $false
if (Test-Path "$RwsmRoot\cache\cargo\bin\rustc.exe") {
    $prevEap = $ErrorActionPreference
    $ErrorActionPreference = 'Continue'
    cmd /c "`"$RwsmRoot\cache\cargo\bin\rustc.exe`" --version >nul 2>&1"
    if ($LASTEXITCODE -eq 0) { $rustcOk = $true }
    $ErrorActionPreference = $prevEap
}

if (-not $rustcOk) {
    Write-Host "==> Installing minimal Rust toolchain (x86_64-pc-windows-gnullvm, skipping rust-docs)..."
    if (Test-Path "$RwsmRoot\cache\rustup\tmp") { Remove-Item -Recurse -Force "$RwsmRoot\cache\rustup\tmp" -ErrorAction SilentlyContinue }
    if (Test-Path "$RwsmRoot\cache\rustup\toolchains") { Remove-Item -Recurse -Force "$RwsmRoot\cache\rustup\toolchains" -ErrorAction SilentlyContinue }
    New-Item -ItemType Directory -Force "$RwsmRoot\cache\tmp" | Out-Null
    $rustupInit = "$RwsmRoot\cache\tmp\rustup-init.exe"
    if (-not (Test-Path $rustupInit)) {
        Invoke-WebRequest -Uri "https://win.rustup.rs/x86_64" -OutFile $rustupInit
    }
    $env:CARGO_HOME = "$RwsmRoot\cache\cargo"
    $env:RUSTUP_HOME = "$RwsmRoot\cache\rustup"
    & $rustupInit -y --profile minimal --default-host x86_64-pc-windows-gnullvm --no-modify-path
    if ($LASTEXITCODE -ne 0) { throw "rustup-init failed with exit code $LASTEXITCODE" }
}

Write-Host "==> Running reims-vgpu scripts/install-ctl.sh in $RwsmMsys/upstream/reims-vgpu ..."
$env:RWSM_MSYS_ROOT = $RwsmMsys
& $msysBash -lc 'R="$RWSM_MSYS_ROOT"; export CARGO_HOME=$R/cache/cargo RUSTUP_HOME=$R/cache/rustup XDG_CACHE_HOME=$R/cache XDG_DATA_HOME=$R/runtime TMPDIR=$R/cache/tmp PATH="$R/cache/cargo/bin:$PATH" && cd "$R/upstream/reims-vgpu" && scripts/install-ctl.sh --yes'
if ($LASTEXITCODE -ne 0) {
    throw "reims-vgpu build failed with exit code $LASTEXITCODE"
}

Write-Host "==> reims-vgpu + QEMU WHPX build complete!"
