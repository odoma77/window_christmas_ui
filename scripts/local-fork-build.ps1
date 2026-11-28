# Builds this fork and installs it over %LOCALAPPDATA%\Programs\SeelenUI-fork.
#
#   -Mode Test   quick build to try a change: no LTO, 16 codegen units, incremental
#                (Cargo.toml is not touched; the release profile is overridden for this run)
#   -Mode Final  the full release profile from Cargo.toml (LTO, 1 codegen unit), only for
#                changes the user has confirmed
#
# Switching modes rebuilds every crate once (different compiler flags); repeated Test builds
# are incremental. The installed mode is written to build-mode.txt in the install folder.
param(
    [Parameter(Mandatory = $true)][ValidateSet('Test', 'Final')][string]$Mode,
    [switch]$NoInstall
)

# not 'Stop': under Windows PowerShell 5.1 the build tools' progress on stderr would end the
# script; failures are checked through the exit codes instead
$ErrorActionPreference = 'Continue'
$repo = Split-Path -Parent $PSScriptRoot
$install = Join-Path $env:LOCALAPPDATA 'Programs\SeelenUI-fork'
$release = Join-Path $repo 'target\release'
$env:Path = [Environment]::GetEnvironmentVariable('Path', 'Machine') + ';' + [Environment]::GetEnvironmentVariable('Path', 'User')

if ($Mode -eq 'Test') {
    $env:CARGO_PROFILE_RELEASE_LTO = 'off'
    $env:CARGO_PROFILE_RELEASE_CODEGEN_UNITS = '16'
    $env:CARGO_PROFILE_RELEASE_INCREMENTAL = 'true'
} else {
    Remove-Item Env:CARGO_PROFILE_RELEASE_LTO, Env:CARGO_PROFILE_RELEASE_CODEGEN_UNITS, Env:CARGO_PROFILE_RELEASE_INCREMENTAL -ErrorAction SilentlyContinue
}

$watch = [Diagnostics.Stopwatch]::StartNew()
Push-Location $repo
try {
    & npx tauri build --no-bundle
    if ($LASTEXITCODE -ne 0) { throw "build failed (exit $LASTEXITCODE)" }
} finally {
    Pop-Location
}
Write-Output ("build ({0}) done in {1:N1} min" -f $Mode, $watch.Elapsed.TotalMinutes)
if ($NoInstall) { return }

# stop the running app (the service restarts nothing while we copy)
if (Test-Path (Join-Path $install 'slu.exe')) {
    & (Join-Path $install 'slu.exe') quit
}
for ($i = 0; $i -lt 30 -and (Get-Process seelen-ui -ErrorAction SilentlyContinue); $i++) {
    Start-Sleep -Milliseconds 500
}

foreach ($file in 'seelen-ui.exe', 'slu-service.exe', 'slu.exe', 'SHA256SUMS', 'SHA256SUMS.sig') {
    Copy-Item (Join-Path $release $file) (Join-Path $install $file) -Force
}
& robocopy (Join-Path $release 'static') (Join-Path $install 'static') /MIR /NFL /NDL /NJH /NJS /NP | Out-Null
if ($LASTEXITCODE -ge 8) { throw "copying static failed (robocopy $LASTEXITCODE)" }
Set-Content -Encoding ASCII (Join-Path $install 'build-mode.txt') ("{0} {1:yyyy-MM-dd HH:mm}" -f $Mode, (Get-Date))

& schtasks /Run /TN '\Seelen\Seelen UI Service' | Out-Null
Write-Output "installed ($Mode build) and started"
