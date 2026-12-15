# Build once, replace the floating preview and leave it running.
param([switch]$Stop, [switch]$Dock)
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot -Parent
$dir = Join-Path $root 'target\preview'
$exe = Join-Path $dir 'pixelperch.exe'
$lock = [Threading.Mutex]::new($false, 'Local\PixelPerch.DevBuild')
try { $owned = $lock.WaitOne(0) } catch [Threading.AbandonedMutexException] { $owned = $true }
if (!$owned) { throw 'A PixelPerch preview build is already running.' }

# A watcher started by the previous script can still be running in memory.
function Stop-LegacyWatcher {
    $watch = [Threading.Mutex]::new($false, 'Local\PixelPerch.DevWatcher')
    $held = $false
    try {
        try {
            $held = $watch.WaitOne(0)
            if (!$held) {
                New-Item -ItemType File -Path "$dir\stop" -Force | Out-Null
                $held = $watch.WaitOne(30000)
            }
        } catch [Threading.AbandonedMutexException] { $held = $true }
        if (!$held) { throw 'The previous watcher is still busy. Retry after it exits.' }
    } finally {
        if ($held) { $watch.ReleaseMutex() }
        $watch.Dispose()
    }
}

function Write-PreviewStatus([string]$message) {
    $line = "$(Get-Date -Format 'HH:mm:ss') $message"
    Write-Host $line
}

function Stop-PreviewWindow {
    $window = [PreviewWindow]::FindWindow('PixelPerchDevOverlay', [IntPtr]::Zero)
    if ($window -eq [IntPtr]::Zero) { return }
    [uint32]$ownerId = 0
    [void][PreviewWindow]::GetWindowThreadProcessId($window, [ref]$ownerId)
    $app = Get-Process -Id $ownerId
    if ($app.Path -ne $exe) { throw 'Another workspace owns the dev preview.' }
    # WM_APP_QUIT in src/events.rs. WM_CLOSE leaves the overlay alive.
    if (![PreviewWindow]::PostMessage($window, 0x800B, [IntPtr]::Zero, [IntPtr]::Zero) -or !$app.WaitForExit(8000)) {
        throw 'Dev preview did not quit cleanly.'
    }
}

function Build-Dock {
    $binary = Join-Path $root 'target\debug\pixelperch.exe'
    Write-PreviewStatus '[1/3] Closing the workspace app and waiting for its watchdog...'
    $window = [PreviewWindow]::FindWindow('PixelPerchOverlay', [IntPtr]::Zero)
    if ($window -ne [IntPtr]::Zero) {
        [uint32]$ownerId = 0
        [void][PreviewWindow]::GetWindowThreadProcessId($window, [ref]$ownerId)
        $owner = Get-Process -Id $ownerId
        if ($owner.Path -ne $binary) {
            throw 'Another PixelPerch installation is running. Quit it from the tray first.'
        }
        # WM_APP_QUIT lets the dock restore the Windows taskbar before exiting.
        if (![PreviewWindow]::PostMessage($window, 0x800B, [IntPtr]::Zero, [IntPtr]::Zero) -or !$owner.WaitForExit(10000)) {
            throw 'PixelPerch did not quit cleanly. Build cancelled.'
        }
    }
    foreach ($process in (Get-Process -Name pixelperch -ErrorAction SilentlyContinue)) {
        if ($process.Path -eq $binary -and !$process.WaitForExit(8000)) {
            throw "PID $($process.Id) still holds the debug executable. Build cancelled."
        }
    }
    if ($Stop) { return }
    Write-PreviewStatus '[2/3] Building PixelPerch with dock support...'
    Push-Location -LiteralPath $root
    try {
        & cargo.exe build --locked --config profile.dev.debug=0 --target-dir target `
            --config "term.progress.when='always'" --config term.progress.width=70
        if ($LASTEXITCODE -ne 0) { throw 'Dock build failed. PixelPerch remains closed.' }
    } finally {
        Pop-Location
    }
    Write-PreviewStatus '[3/3] Launching PixelPerch...'
    $app = Start-Process -FilePath $binary -WorkingDirectory $root -PassThru -WindowStyle Hidden
    if ($app.WaitForExit(800)) { throw "PixelPerch exited with code $($app.ExitCode)." }
    Write-PreviewStatus "PixelPerch is running (PID $($app.Id))."
}

function Build-Preview {
    $timer = [Diagnostics.Stopwatch]::StartNew()
    Write-PreviewStatus '[1/3] Building PixelPerch Dev...'
    # Cargo needs the terminal to redraw its progress bar on stderr.
    Push-Location -LiteralPath $root
    try {
        & cargo.exe build --locked --features dev-preview --config profile.dev.debug=0 --target-dir target `
            --config "term.progress.when='always'" --config term.progress.width=70
        if ($LASTEXITCODE -ne 0) {
            throw 'Build failed. The preview was not replaced.'
        }
    } finally {
        Pop-Location
    }
    Write-PreviewStatus "[2/3] Build completed in $([math]::Round($timer.Elapsed.TotalSeconds, 1))s. Replacing the previous preview..."
    Copy-Item -LiteralPath "$root\target\debug\pixelperch.exe" -Destination "$exe.new" -Force
    Stop-LegacyWatcher
    Stop-PreviewWindow
    Move-Item -LiteralPath "$exe.new" -Destination $exe -Force
    Write-PreviewStatus '[3/3] Launching the latest preview...'
    $app = Start-Process -FilePath $exe -WorkingDirectory $dir -PassThru -WindowStyle Hidden
    if ($app.WaitForExit(800)) {
        throw "Preview exited with code $($app.ExitCode)."
    } else {
        Write-PreviewStatus "PixelPerch Dev is running (PID $($app.Id)). Total time $([math]::Round($timer.Elapsed.TotalSeconds, 1))s."
    }
}

try {
    Add-Type @'
using System;
using System.Runtime.InteropServices;
public static class PreviewWindow {
    [DllImport("user32.dll", CharSet=CharSet.Unicode)]
    public static extern IntPtr FindWindow(string name, IntPtr title);
    [DllImport("user32.dll")]
    public static extern uint GetWindowThreadProcessId(IntPtr hwnd, out uint pid);
    [DllImport("user32.dll")]
    public static extern bool PostMessage(IntPtr hwnd, uint msg, IntPtr w, IntPtr l);
}
'@
    if ($Dock) {
        Build-Dock
        return
    }
    New-Item -ItemType Directory -Path "$dir\data" -Force | Out-Null
    $config = "$dir\data\config.toml"
    if (!(Test-Path $config)) {
        Set-Content -LiteralPath $config -Encoding ASCII -Value @'
[general]
start_with_windows = false
updates = false
[island]
shape = "floating"
top_offset = 64
dodge = "off"
[clipboard]
enabled = false
[notifications]
enabled = false
'@
    }
    if ($Stop) {
        Stop-LegacyWatcher
        Stop-PreviewWindow
    } else {
        Build-Preview
    }
} finally {
    $lock.ReleaseMutex()
    $lock.Dispose()
}
