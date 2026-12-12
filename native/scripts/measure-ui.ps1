# Windows, Python 3, and a built Rainy with its matching Host. All profiles are new and isolated.
# powershell -NoProfile -File native/scripts/measure-ui.ps1 -Capture
# powershell -NoProfile -File native/scripts/measure-ui.ps1 -Windows 3 -SoakSeconds 1800 -SampleSeconds 10
# -Pdf C:\test\large.pdf launches a copy via the normal file-open route. Screenshots verify what loaded.
# -SwitchPairs 5 alternates the first two conversations of the default Agent layout before typing.
# CPU is percent of one logical core during idle. Memory covers the UI and its own Windows Host,
# excluding WebView2 and tools. GPUI timings (when built with perf) cover the window's entire lifetime.
param(
    [string]$Exe = "$PSScriptRoot\..\target\debug\Rainy.exe",
    [string]$Resources,
    [string]$OutputRoot = "$PSScriptRoot\..\..\tmp\perf-ui",
    [ValidateRange(1, 8)][int]$Windows = 1,
    [ValidateRange(1, 86400)][int]$SoakSeconds = 10,
    [ValidateRange(1, 3600)][int]$SampleSeconds = 1,
    [ValidateRange(1, 100000)][int]$Chats = 3000,
    [ValidateRange(1, 100000)][int]$Turns = 1000,
    [ValidateRange(0, 50)][int]$SwitchPairs = 0,
    [string]$Pdf,
    [switch]$Capture
)
$ErrorActionPreference = 'Stop'
$Exe = (Resolve-Path -LiteralPath $Exe).Path
if ($Pdf) { $Pdf = (Resolve-Path -LiteralPath $Pdf).Path }
if ($SwitchPairs) {
    if ($Pdf -or $Chats -lt 2) { throw 'Chat switching requires two chats and no PDF.' }
    if (-not ('RainyPerfWindow' -as [type])) {
        Add-Type @"
using System;
using System.Runtime.InteropServices;
public static class RainyPerfWindow {
    [DllImport("user32.dll")] public static extern uint GetDpiForWindow(IntPtr hwnd);
}
"@
    }
}
$root = [IO.Path]::GetFullPath((Join-Path $OutputRoot ([guid]::NewGuid().ToString('N'))))

function New-PerfProfile([string]$Folder) {
    # A populated index exercises normal restore. A missing index would benchmark recovery instead.
    @'
import json, sys, time
from pathlib import Path

profile = Path(sys.argv[1])
chats, turns = map(int, sys.argv[2:])
workspace = profile / 'project'
home = profile / 'native-home'
for directory in (workspace, home / 'ide', home / 'chats'):
    directory.mkdir(parents=True)

def write(path, data):
    path.write_text(json.dumps(data), encoding='utf-8')

write(home / 'projects.json', dict(version=1, projects=[dict(id='qa', path=str(workspace), title='QA')]))
write(home / 'ide/selection.json', dict(version=1, workspaceId='qa'))
layout = dict(sidebarWidth=240, agentWidth=0, bottomHeight=220, sidebarVisible=True,
              agentVisible=False, bottomVisible=False, bottomTab='terminal')
write(home / 'ide/qa.json', dict(version=1, revision=0, data=dict(lastSessionId='chat-0',
      tabs=[], activePath=None, expandedPaths=[], buffers=[], layout=layout)))
now = int(time.time() * 1000)
index = []
for i in range(chats):
    fields = dict(id=f'chat-{i}', cwd=str(workspace), workspaceId='qa', createdAt=now-i-2*turns)
    title = 'Long conversation' if not i else f'Chat {i}'
    index.append(dict(**fields, title=title, updatedAt=now-i, archived=False, pinned=False, model=None))
    with (home / 'chats' / f'chat-{i}.jsonl').open('x', encoding='utf-8', newline='\n') as f:
        def emit(**record):
            f.write(json.dumps(record, ensure_ascii=False) + '\n')
        emit(type='header', version=1, **fields)
        emit(type='meta', title=title)
        for j in range(1 if i else turns):
            ts = fields['createdAt'] + 2*j
            emit(type='entry', entry=dict(id=f'u{j}', kind='user', ts=ts, text=f'Request {j}'))
            body = f'**Step {j}**\n\n' + ('\u6d4b\u8bd5 Markdown and Unicode. ' * 8) + '\n\n```rust\nlet x = 123;\n```'
            reply = dict(role='assistant', timestamp=ts+1, stopReason='stop', content=[dict(type='text', text=body)])
            emit(type='entry', entry=dict(id=f'a{j}', kind='assistant', ts=ts+1, message=reply))
write(home / 'chats/index.json', dict(version=1, chats=index))
'@ | python -X utf8 - $Folder $Chats $Turns
    if ($LASTEXITCODE -ne 0) { throw "Could not seed $Folder" }
}

function Invoke-PerfInput($Run) {
    # Query the dimensions in the same physical-pixel coordinates as drive.ps1, without taking focus.
    $info = & powershell.exe -NoProfile -File "$PSScriptRoot\windows.ps1" -ProcessId $Run.UI.Id
    $rect = $info | Where-Object { $_ -match 'visible=True.*rect=' } | ForEach-Object {
        if ($_ -match 'rect=\((-?\d+),(-?\d+)\)-\((-?\d+),(-?\d+)\)') {
            $w = [int]$Matches[3] - [int]$Matches[1]
            $h = [int]$Matches[4] - [int]$Matches[2]
            [pscustomobject]@{ Width = $w; Height = $h; Area = $w * $h }
        }
    } | Sort-Object Area -Descending | Select-Object -First 1
    if (!$rect) { throw "No visible test window for PID $($Run.UI.Id)" }
    $x = [int]($rect.Width * 0.63)
    $y = [int]($rect.Height * 0.45)
    $steps = @()
    if (!$Pdf) {
        if ($SwitchPairs) {
            $Run.UI.Refresh()
            $scale = [RainyPerfWindow]::GetDpiForWindow($Run.UI.MainWindowHandle) / 96.0
            if ($scale -lt 1) { throw 'Cannot determine test window DPI.' }
            $left = [int](83 * $scale)
            $first = [int](186 * $scale)
            $second = [int](216 * $scale)
            $steps += @("click:$left,$second", 'wait:0.35', "click:$left,$first", 'wait:0.35') * $SwitchPairs
        }
        $steps += "click:$x,$([int]($rect.Height * 0.9))"
        $steps += 'type:Rainy performance sample 0123456789'
    }
    $steps += @("wheel:$x,$y,3", "wheel:$x,$y,-3") * 5
    if ($Capture) { $steps += "wait:0.5"; $steps += "shot:$($Run.Profile)\window.png" }
    $result = & powershell.exe -NoProfile -File "$PSScriptRoot\drive.ps1" -ProcessId $Run.UI.Id -Steps ($steps -join ';;')
    if ($LASTEXITCODE -ne 0) { throw "Input replay failed for PID $($Run.UI.Id): $result" }
}

function Get-PerfSample($Process) {
    $Process.Refresh()
    if ($Process.HasExited) { throw "Process $($Process.Id) exited during measurement" }
    [pscustomobject]@{ Cpu = $Process.TotalProcessorTime.TotalSeconds; MiB = [math]::Round($Process.PrivateMemorySize64 / 1MB, 2) }
}

$runs = @()
$settings = @{ RAINY_QA_BACKGROUND = '1'; RAINY_QA_PERF = '1'; RAINY_CONFIGURE_DEEPSEEK = '0' }
if ($Resources) { $settings.RAINY_DEV_RESOURCES = (Resolve-Path -LiteralPath $Resources).Path }
$old = @{}
try {
    foreach ($key in $settings.Keys) {
        $old[$key] = [Environment]::GetEnvironmentVariable($key)
        [Environment]::SetEnvironmentVariable($key, $settings[$key])
    }
    foreach ($n in 1..$Windows) {
        $profilePath = Join-Path $root "window-$n"
        New-PerfProfile $profilePath
        $arguments = "--user-data-dir=`"$profilePath`""
        if ($Pdf) {
            $testPdf = Join-Path $profilePath 'project\sample.pdf'
            Copy-Item -LiteralPath $Pdf -Destination $testPdf
            $arguments += " `"$testPdf`""
        }
        $timer = [Diagnostics.Stopwatch]::StartNew()
        $ui = Start-Process -FilePath $Exe -ArgumentList $arguments -PassThru -WindowStyle Hidden
        $run = [pscustomobject]@{ Profile = $profilePath; UI = $ui; Log = "$profilePath\rainy.log"; ReadyMs = $null; HostProcess = $null }
        $runs += $run
        do {
            Start-Sleep -Milliseconds 20
            if ($ui.HasExited -or $timer.Elapsed.TotalSeconds -gt 90) { throw "No Workbench ready marker in $($run.Log)" }
        } until ((Test-Path -LiteralPath $run.Log) -and (Select-String -LiteralPath $run.Log -Encoding UTF8 -SimpleMatch 'Workbench ready' -Quiet))
        $run.ReadyMs = $timer.ElapsedMilliseconds
        $child = @(Get-CimInstance Win32_Process -Filter "ParentProcessId=$($ui.Id) AND Name='rainy-host.exe'" -Property ProcessId)
        if ($child.Count -ne 1) { throw "Expected one Windows Host for PID $($ui.Id), found $($child.Count)" }
        $run.HostProcess = Get-Process -Id $child[0].ProcessId
    }
    Start-Sleep -Seconds 2
    foreach ($run in $runs) { Invoke-PerfInput $run }
    Start-Sleep -Seconds 2
    $stats = foreach ($run in $runs) {
        foreach ($role in 'UI', 'HostProcess') {
            $process = $run.$role
            $first = Get-PerfSample $process
            [pscustomobject]@{ Pid = $process.Id; Role = $role; StartMiB = $first.MiB; PeakSampleMiB = $first.MiB; EndMiB = $null; CpuStart = $first.Cpu; IdleCpuPct = $null }
        }
    }
    $idle = [Diagnostics.Stopwatch]::StartNew()
    do {
        $delay = [math]::Min($SampleSeconds * 1000, $SoakSeconds * 1000 - $idle.ElapsedMilliseconds)
        if ($delay -gt 0) { Start-Sleep -Milliseconds $delay }
        foreach ($run in $runs) {
            foreach ($process in $run.UI, $run.HostProcess) {
                $sample = Get-PerfSample $process
                $item = $stats | Where-Object { $_.Pid -eq $process.Id }
                $item.PeakSampleMiB = [math]::Max($item.PeakSampleMiB, $sample.MiB)
                $item.EndMiB = $sample.MiB
                $item.IdleCpuPct = [math]::Round(100 * ($sample.Cpu - $item.CpuStart) / $idle.Elapsed.TotalSeconds, 3)
            }
        }
    } while ($idle.Elapsed.TotalSeconds -lt $SoakSeconds)
} finally {
    foreach ($key in $old.Keys) { [Environment]::SetEnvironmentVariable($key, $old[$key]) }
    foreach ($run in $runs) {
        $run.UI.Refresh()
        if (!$run.UI.HasExited) { [void]$run.UI.CloseMainWindow() }
        foreach ($process in $run.UI, $run.HostProcess) {
            if ($process -and !$process.WaitForExit(10000)) {
                Write-Warning "Test process $($process.Id) did not exit gracefully."
                if (!$process.HasExited) { Stop-Process -Id $process.Id }
            }
        }
    }
}
$windowsResult = foreach ($run in $runs) {
    $timings = $null
    $line = Select-String -LiteralPath $run.Log -Encoding UTF8 -Pattern 'Rainy perf frames=(\d+) draw_p95_us=(\d+) inputs=(\d+) input_p95_us=(\d+)' | Select-Object -Last 1
    if ($line) {
        $g = $line.Matches[0].Groups
        $timings = @{ frames = [int]$g[1].Value; drawP95Us = $null; inputs = [int]$g[3].Value; inputP95Us = $null }
        if ($timings.frames) { $timings.drawP95Us = [int]$g[2].Value }
        if ($timings.inputs) { $timings.inputP95Us = [int]$g[4].Value }
    }
    $frames = @(Select-String -LiteralPath $run.Log -Encoding UTF8 -Pattern 'Rainy chat frame startup_ms=(\d+) selection_us=(\d+)')
    $firstChatMs = if ($frames.Count) { [int]$frames[0].Matches[0].Groups[1].Value }
    $switchUs = @($frames | Select-Object -Skip 1 | ForEach-Object { [int]$_.Matches[0].Groups[2].Value })
    if ($SwitchPairs -and $switchUs.Count -ne 2 * $SwitchPairs) {
        throw "Expected $($SwitchPairs * 2) chat switches, saw $($switchUs.Count). Check the perf build and sidebar layout in $($run.Profile)."
    }
    [pscustomobject]@{ uiPid = $run.UI.Id; hostPid = $run.HostProcess.Id; readyMs = $run.ReadyMs; firstChatMs = $firstChatMs; switchUs = $switchUs; gpui = $timings }
}
[ordered]@{
    exe = $Exe; scratch = $root; chats = $Chats; turns = $Turns; pdf = [bool]$Pdf
    soakSeconds = $SoakSeconds; sampleSeconds = $SampleSeconds; windows = @($windowsResult)
    processes = @($stats | Select-Object Pid, Role, StartMiB, PeakSampleMiB, EndMiB, IdleCpuPct)
} | ConvertTo-Json -Depth 5
