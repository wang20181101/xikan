param(
    [ValidateSet('smooth', 'standard', 'hd')]
    [string]$Profile = 'standard',
    [ValidateRange(1024, 65535)]
    [int]$Port = 9000
)

$ErrorActionPreference = 'Stop'
$TaskName = 'XikanDaemon'

function Write-Step([string]$Msg) { Write-Host "[*] $Msg" -ForegroundColor Cyan }
function Write-Ok([string]$Msg) { Write-Host "[OK] $Msg" -ForegroundColor Green }
function Fail([string]$Msg) {
    Write-Host "[失败] $Msg" -ForegroundColor Red
    exit 1
}

# 1. 管理员权限：写计划任务、防火墙规则和装到 Program/LocalAppData 需要管理员。
$identity = [Security.Principal.WindowsIdentity]::GetCurrent()
$principalNow = New-Object Security.Principal.WindowsPrincipal($identity)
if (-not $principalNow.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
    Write-Step '需要管理员权限，正在请求提升...'
    $argLine = '-NoProfile -ExecutionPolicy Bypass -File "' + $PSCommandPath + '" -Profile ' + $Profile + ' -Port ' + $Port
    try {
        $p = Start-Process -FilePath 'powershell.exe' -Verb RunAs -ArgumentList $argLine -Wait -PassThru
        exit $p.ExitCode
    } catch {
        Fail '未获得管理员权限，部署已取消。'
    }
}

$Root = Split-Path -Parent $MyInvocation.MyCommand.Path
$InstallDir = Join-Path $env:LOCALAPPDATA 'Xikan'
$DestExe = Join-Path $InstallDir 'xikan.exe'
$DestIco = Join-Path $InstallDir 'xikan.ico'

Write-Step "部署目录：$Root"
Write-Step "安装目录：$InstallDir"
Write-Step "档位：$Profile  端口：$Port"

# 2. 查找要安装的可执行文件与图标；源码目录里没有现成 exe 时可自动编译。
$exeCandidates = @(
    (Join-Path $Root 'xikan.exe'),
    (Join-Path $Root 'dist\xikan.exe'),
    (Join-Path $Root 'release\xikan.exe'),
    (Join-Path $Root 'lan_viewer_rust\target\release\xikan.exe')
)
$SrcExe = $null
foreach ($c in $exeCandidates) {
    if (Test-Path -LiteralPath $c) { $SrcExe = $c; break }
}
if (-not $SrcExe) {
    $cargoToml = Join-Path $Root 'lan_viewer_rust\Cargo.toml'
    if ((Test-Path -LiteralPath $cargoToml) -and (Get-Command cargo -ErrorAction SilentlyContinue)) {
        Write-Step '未找到现成 xikan.exe，正在用 Cargo 编译 release...'
        Push-Location (Join-Path $Root 'lan_viewer_rust')
        try {
            & cargo build --release
            if ($LASTEXITCODE -ne 0) { throw "cargo build 退出码 $LASTEXITCODE" }
        } catch {
            Pop-Location
            Fail "编译失败：$($_.Exception.Message)"
        }
        Pop-Location
        $SrcExe = Join-Path $Root 'lan_viewer_rust\target\release\xikan.exe'
    }
}
if (-not $SrcExe -or -not (Test-Path -LiteralPath $SrcExe)) {
    Fail '找不到 xikan.exe。请把 deploy.bat、deploy.ps1、xikan.exe、xikan.ico 放在同一目录后重试。'
}
$bytesHead = [IO.File]::ReadAllBytes($SrcExe)
if ($bytesHead.Length -lt 2 -or $bytesHead[0] -ne 0x4D -or $bytesHead[1] -ne 0x5A) {
    Fail "xikan.exe 不是有效的 Windows 可执行文件：$SrcExe"
}

$icoCandidates = @(
    (Join-Path $Root 'xikan.ico'),
    (Join-Path $Root 'assets\xikan.ico'),
    (Join-Path $Root 'lan_viewer_rust\assets\xikan.ico')
)
$SrcIco = $null
foreach ($c in $icoCandidates) {
    if (Test-Path -LiteralPath $c) { $SrcIco = $c; break }
}

# 3. 先停旧服务：只停计划任务和占用目标端口的 xikan 进程，若端口被别的程序占用则直接中止。
if (Get-ScheduledTask -TaskName $TaskName -ErrorAction SilentlyContinue) {
    Write-Step "停止旧计划任务 $TaskName..."
    Stop-ScheduledTask -TaskName $TaskName -ErrorAction SilentlyContinue
}
$portFree = $false
for ($attempt = 0; $attempt -lt 8; $attempt++) {
    $oldListeners = @(Get-NetTCPConnection -State Listen -LocalPort $Port -ErrorAction SilentlyContinue)
    if ($oldListeners.Count -eq 0) { $portFree = $true; break }
    $unknownOwner = $false
    foreach ($l in $oldListeners) {
        $owner = Get-Process -Id $l.OwningProcess -ErrorAction SilentlyContinue
        if ($owner -and $owner.ProcessName -ieq 'xikan') {
            Write-Step "停止占用端口 $Port 的旧息看进程 PID $($owner.Id)..."
            Stop-Process -Id $owner.Id -Force -ErrorAction SilentlyContinue
        } elseif (-not $owner) {
            # 旧进程刚被计划任务结束时可能短暂残留监听，稍等重查。
            $unknownOwner = $true
        } else {
            Fail "端口 $Port 被其他程序占用：$($owner.ProcessName) (PID $($l.OwningProcess))，已中止，不会动这个程序。"
        }
    }
    Start-Sleep -Milliseconds 500
    if ($unknownOwner -and $attempt -eq 7) {
        Fail "端口 $Port 监听进程已退出但端口未释放，请稍后重试。"
    }
}
if (-not $portFree) {
    $still = @(Get-NetTCPConnection -State Listen -LocalPort $Port -ErrorAction SilentlyContinue)
    if ($still.Count -gt 0) { Fail "端口 $Port 仍被占用，部署中止。" }
}
# 旧版独立息屏守护已经整合进息看，存在则一并清理，避免两个托盘/两个守护冲突。
$legacyTask = Get-ScheduledTask -TaskName 'ScreenOffAdminDaemon' -ErrorAction SilentlyContinue
if ($legacyTask) {
    Write-Step '移除旧版独立息屏计划任务 ScreenOffAdminDaemon...'
    Stop-ScheduledTask -TaskName 'ScreenOffAdminDaemon' -ErrorAction SilentlyContinue
    Unregister-ScheduledTask -TaskName 'ScreenOffAdminDaemon' -Confirm:$false -ErrorAction SilentlyContinue
}
Get-Process -Name 'ScreenOffDaemon' -ErrorAction SilentlyContinue | ForEach-Object {
    Write-Step "停止旧版独立息屏进程 PID $($_.Id)..."
    Stop-Process -Id $_.Id -Force -ErrorAction SilentlyContinue
}
Start-Sleep -Milliseconds 400

# 4. 安装文件：exe 必须用 ASCII 名字 xikan.exe，避免计划任务/快捷方式出现乱码路径。
New-Item -ItemType Directory -Force -Path $InstallDir | Out-Null
if ([IO.Path]::GetFullPath($SrcExe) -ne [IO.Path]::GetFullPath($DestExe)) {
    Copy-Item -LiteralPath $SrcExe -Destination $DestExe -Force
}
if ($SrcIco -and (Test-Path -LiteralPath $SrcIco)) {
    Copy-Item -LiteralPath $SrcIco -Destination $DestIco -Force
}
if (-not (Test-Path -LiteralPath $DestExe)) { Fail "安装 xikan.exe 失败：$DestExe" }
Write-Ok "已安装 $DestExe ($([math]::Round((Get-Item -LiteralPath $DestExe).Length / 1MB, 2)) MB)"

# 5. 防火墙：删除所有旧 xikan.exe 入站规则（尤其是阻止规则，Block 会压过 Allow），再建唯一放行规则。
Write-Step '清理旧防火墙规则并添加入站放行...'
$removed = 0
try {
    $appFilters = Get-NetFirewallApplicationFilter -ErrorAction SilentlyContinue
    foreach ($af in $appFilters) {
        $prog = $af.Program
        if (-not $prog) { continue }
        $cleanProg = $prog.Trim('"')
        if ([IO.Path]::GetFileName($cleanProg) -ieq 'xikan.exe' -or [IO.Path]::GetFileName($cleanProg) -ieq '息看.exe') {
            $rules = $af | Get-NetFirewallRule -ErrorAction SilentlyContinue
            foreach ($r in $rules) {
                Remove-NetFirewallRule -Name $r.Name -ErrorAction SilentlyContinue
                $removed++
            }
        }
    }
} catch { }
Get-NetFirewallRule -ErrorAction SilentlyContinue | Where-Object { $_.DisplayName -match '^Xikan' -or $_.DisplayName -match 'xikan\.exe$' } | ForEach-Object {
    Remove-NetFirewallRule -Name $_.Name -ErrorAction SilentlyContinue
    $removed++
}
New-NetFirewallRule -DisplayName "Xikan TCP $Port" -Direction Inbound -Action Allow -Profile Any -Program $DestExe -Protocol TCP -LocalPort $Port -Enabled True | Out-Null
Write-Ok "防火墙已清理旧规则 $removed 条，并添加放行：Xikan TCP $Port (TCP $Port)"

# 6. 计划任务：当前用户登录后自动启动，最高权限、交互桌面，才能显示右下角托盘和快捷键。
Write-Step '注册开机计划任务...'
$user = "$env:USERDOMAIN\$env:USERNAME"
$action = New-ScheduledTaskAction -Execute $DestExe -Argument "--daemon --port $Port --profile $Profile"
$trigger = New-ScheduledTaskTrigger -AtLogOn -User $user
$principal = New-ScheduledTaskPrincipal -UserId $user -LogonType Interactive -RunLevel Highest
$settings = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries -StartWhenAvailable -ExecutionTimeLimit ([TimeSpan]::Zero) -MultipleInstances IgnoreNew -RestartCount 3 -RestartInterval (New-TimeSpan -Minutes 1)
Register-ScheduledTask -TaskName $TaskName -Action $action -Trigger $trigger -Principal $principal -Settings $settings -Description '息看：局域网看屏 + 一键息屏（整合版）' -Force | Out-Null

# 7. 桌面和开始菜单快捷方式。
$WshShell = New-Object -ComObject WScript.Shell
$desktop = [Environment]::GetFolderPath('Desktop')
$shortcutPath = Join-Path $desktop '息看.lnk'
$sc = $WshShell.CreateShortcut($shortcutPath)
$sc.TargetPath = $DestExe
$sc.WorkingDirectory = $InstallDir
$sc.Description = '息看 - 局域网看屏与一键息屏'
if (Test-Path -LiteralPath $DestIco) { $sc.IconLocation = "$DestIco,0" }
$sc.Save()
$startMenu = Join-Path $env:APPDATA 'Microsoft\Windows\Start Menu\Programs\息看.lnk'
try {
    $sc2 = $WshShell.CreateShortcut($startMenu)
    $sc2.TargetPath = $DestExe
    $sc2.WorkingDirectory = $InstallDir
    $sc2.Description = '息看 - 局域网看屏与一键息屏'
    if (Test-Path -LiteralPath $DestIco) { $sc2.IconLocation = "$DestIco,0" }
    $sc2.Save()
} catch { }

# 8. 启动并做健康检查。
Write-Step '启动息看服务...'
Start-ScheduledTask -TaskName $TaskName
$health = $null
$deadline = (Get-Date).AddSeconds(20)
while ((Get-Date) -lt $deadline) {
    try {
        $health = Invoke-RestMethod -Uri "http://127.0.0.1:$Port/health" -TimeoutSec 2
        if ($health.ok) { break }
    } catch { }
    Start-Sleep -Milliseconds 350
}
if (-not $health -or -not $health.ok) {
    Write-Host "[失败] 服务未在 20 秒内就绪。请查看日志：$InstallDir\xikan.log" -ForegroundColor Red
    if (Get-ScheduledTask -TaskName $TaskName -ErrorAction SilentlyContinue) {
        Get-ScheduledTask -TaskName $TaskName | Get-ScheduledTaskInfo | Format-List LastRunTime, LastTaskResult, NumberOfMissedRuns | Out-Host
    }
    exit 1
}
$listener = Get-NetTCPConnection -State Listen -LocalPort $Port -ErrorAction SilentlyContinue | Select-Object -First 1
if (-not $listener) { Fail "健康检查通过但端口 $Port 没有监听。" }
$taskProc = Get-Process -Id $listener.OwningProcess -ErrorAction SilentlyContinue
$wsMB = if ($taskProc) { [math]::Round($taskProc.WorkingSet64 / 1MB, 1) } else { 0 }
$fwRule = Get-NetFirewallRule -DisplayName "Xikan TCP $Port" -ErrorAction SilentlyContinue
$blockCount = 0
try {
    $blockCount = @(Get-NetFirewallApplicationFilter -ErrorAction SilentlyContinue | Where-Object {
        $_.Program -and ([IO.Path]::GetFileName($_.Program.Trim('"')) -ieq 'xikan.exe')
    } | Get-NetFirewallRule -ErrorAction SilentlyContinue | Where-Object { $_.Action -eq 'Block' }).Count
} catch { }
$urls = @()
if ($health.urls) { $urls = @($health.urls) }
$profileName = switch ($Profile) {
    'smooth' { '流畅' }
    'hd' { '高清' }
    default { '标准' }
}
Write-Host ''
Write-Ok "息看部署完成！"
Write-Host "  版本：$($health.version)  档位：$profileName（$($health.maxWidth)宽/质量$($health.quality)/$($health.screenIntervalMs)ms）"
Write-Host "  状态：PID $($listener.OwningProcess)，工作集 ${wsMB} MB"
Write-Host "  访问：$($urls -join '  ')"
Write-Host "  防火墙：Xikan TCP $Port = $($fwRule.Action)，xikan.exe 阻止规则剩余 $blockCount 条"
Write-Host "  快捷方式：$shortcutPath"
Write-Host "  开机任务：$TaskName（当前用户登录自动启动）"
Write-Host ''
Write-Host '手机请连接与电脑相同的 Wi-Fi，用浏览器打开上面的局域网地址。' -ForegroundColor Yellow