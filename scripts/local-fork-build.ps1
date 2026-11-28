# Builds this fork and installs it into %LOCALAPPDATA%\Programs\SeelenUI-fork (first install
# included), then starts it.
#
#   -Mode Test   quick build to try a change: no LTO, 16 codegen units, incremental
#                (Cargo.toml is not touched; the release profile is overridden for this run)
#   -Mode Final  the full release profile from Cargo.toml (LTO, 1 codegen unit): use this to
#                install, and for changes that are confirmed
#   -NoInstall   build only
#   -SkipBuild   install the last build again without building
#
# Switching modes rebuilds every crate once (different compiler flags); repeated Test builds
# are incremental. The installed mode is written to build-mode.txt in the install folder.
#
# First install: when the logon task "\Seelen\Seelen UI Service" is missing or starts another
# copy of Seelen UI, `slu-service.exe install` is run elevated (one UAC prompt) to point it at
# this install.
param(
    [Parameter(Mandatory = $true)][ValidateSet('Test', 'Final')][string]$Mode,
    [switch]$NoInstall,
    [switch]$SkipBuild
)

# not 'Stop': under Windows PowerShell 5.1 the build tools' progress on stderr would end the
# script; failures are checked through the exit codes instead
$ErrorActionPreference = 'Continue'
$repo = Split-Path -Parent $PSScriptRoot
$install = Join-Path $env:LOCALAPPDATA 'Programs\SeelenUI-fork'
$release = Join-Path $repo 'target\release'
$taskPath = '\Seelen\'
$taskName = 'Seelen UI Service'
$env:Path = [Environment]::GetEnvironmentVariable('Path', 'Machine') + ';' + [Environment]::GetEnvironmentVariable('Path', 'User')

if ($Mode -eq 'Test') {
    $env:CARGO_PROFILE_RELEASE_LTO = 'off'
    $env:CARGO_PROFILE_RELEASE_CODEGEN_UNITS = '16'
    $env:CARGO_PROFILE_RELEASE_INCREMENTAL = 'true'
} else {
    Remove-Item Env:CARGO_PROFILE_RELEASE_LTO, Env:CARGO_PROFILE_RELEASE_CODEGEN_UNITS, Env:CARGO_PROFILE_RELEASE_INCREMENTAL -ErrorAction SilentlyContinue
}

if (-not $SkipBuild) {
    $watch = [Diagnostics.Stopwatch]::StartNew()
    Push-Location $repo
    try {
        & npx tauri build --no-bundle
        if ($LASTEXITCODE -ne 0) { throw "build failed (exit $LASTEXITCODE)" }
        # the tray hook DLL is a separate crate, built like the official CI does
        & cargo build --release -p sluhk
        if ($LASTEXITCODE -ne 0) { throw "sluhk build failed (exit $LASTEXITCODE)" }
    } finally {
        Pop-Location
    }
    Write-Output ("build ({0}) done in {1:N1} min" -f $Mode, $watch.Elapsed.TotalMinutes)
}
if ($NoInstall) { return }

foreach ($file in 'seelen-ui.exe', 'slu-service.exe', 'slu.exe', 'sluhk.dll', 'SHA256SUMS', 'SHA256SUMS.sig') {
    if (-not (Test-Path (Join-Path $release $file))) { throw "missing build output: $file (build first)" }
}

# stop the running app (the service restarts nothing while we copy)
if (Test-Path (Join-Path $install 'slu.exe')) {
    & (Join-Path $install 'slu.exe') quit
}
for ($i = 0; $i -lt 30 -and (Get-Process seelen-ui -ErrorAction SilentlyContinue); $i++) {
    Start-Sleep -Milliseconds 500
}

New-Item -ItemType Directory -Force $install | Out-Null
foreach ($file in 'seelen-ui.exe', 'slu-service.exe', 'slu.exe', 'SHA256SUMS', 'SHA256SUMS.sig') {
    Copy-Item (Join-Path $release $file) (Join-Path $install $file) -Force
}
# the hook DLL can stay loaded in other apps after quitting: copy it only when it changed
$hookNew = Join-Path $release 'sluhk.dll'
$hookOld = Join-Path $install 'sluhk.dll'
if (-not (Test-Path $hookOld) -or (Get-FileHash $hookNew).Hash -ne (Get-FileHash $hookOld).Hash) {
    try {
        Copy-Item $hookNew $hookOld -Force -ErrorAction Stop
    } catch {
        Write-Warning "sluhk.dll is in use and was not replaced; it is copied on the next install after a reboot"
    }
}
& robocopy (Join-Path $release 'static') (Join-Path $install 'static') /MIR /NFL /NDL /NJH /NJS /NP | Out-Null
if ($LASTEXITCODE -ge 8) { throw "copying static failed (robocopy $LASTEXITCODE)" }
Set-Content -Encoding ASCII (Join-Path $install 'build-mode.txt') ("{0} {1:yyyy-MM-dd HH:mm}" -f $Mode, (Get-Date))

# the logon task must start this install's service
$service = Join-Path $install 'slu-service.exe'
$task = Get-ScheduledTask -TaskPath $taskPath -TaskName $taskName -ErrorAction SilentlyContinue
$target = if ($task) { $task.Actions[0].Execute } else { $null }
if ($target -ne $service) {
    Write-Output "registering the logon task to $service (administrator approval needed)"
    $proc = Start-Process -FilePath $service -ArgumentList 'install' -Verb RunAs -Wait -PassThru
    if ($proc.ExitCode -ne 0) { throw "slu-service.exe install failed (exit $($proc.ExitCode))" }
}

& schtasks /Run /TN "$taskPath$taskName" | Out-Null
if ($LASTEXITCODE -ne 0) { throw "could not start the logon task (schtasks $LASTEXITCODE)" }
Write-Output "installed ($Mode build) and started"
