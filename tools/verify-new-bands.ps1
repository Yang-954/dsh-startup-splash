# verify-new-bands.ps1 — 用真实日志回放新的四段进度模型
#
# 目的：改完进度条的分段与驱动之后，必须先证明「条会动、且不倒退」，
# 再拿去做真实启动。这里不启动任何程序，只把 runtime\splash.log 里
# 某一轮的真实时间线（插件激活时刻 / 心跳里的 CPU 与服务数）喂给新公式，
# 逐步算出百分比与 badge 类型，打印成表。
#
# 用法：
#   pwsh -NoProfile -File tools\verify-new-bands.ps1
#   pwsh -NoProfile -File tools\verify-new-bands.ps1 -Round 2     # 取倒数第 2 轮
#
# 全程只读。

param([int]$Round = 1)

$ErrorActionPreference = 'Stop'
$projectRoot = Split-Path -Parent $PSScriptRoot
$logPath = Join-Path $projectRoot 'runtime\splash.log'
if (-not (Test-Path $logPath)) { Write-Host '找不到 runtime\splash.log' -ForegroundColor Red; exit 1 }
$all = [System.IO.File]::ReadAllLines($logPath)

# ---- 切出目标轮 ----
$starts = @()
for ($i = 0; $i -lt $all.Count; $i++) { if ($all[$i] -match 'splash start demo=False') { $starts += $i } }
if ($starts.Count -lt $Round) { Write-Host "日志里没有第 $Round 轮真实启动" -ForegroundColor Red; exit 1 }
$s = $starts[$starts.Count - $Round]
$e = if ($s -eq $starts[-1]) { $all.Count - 1 } else { $starts[$starts.Count - $Round + 1] - 1 }
$seg = $all[$s..$e]
Write-Host ("回放第 {0} 轮真实启动（{1} ~ {2}）" -f $Round, $seg[0].Substring(0,19), $seg[-1].Substring(0,19))

# ---- 从日志里抽时间线 ----
$mount = $null; $bulk = $null; $ready = $null; $window = $null
$active = New-Object System.Collections.Generic.List[double]   # 每次激活的时刻
$cpuAt = New-Object System.Collections.Generic.List[double]   # 采样时刻
$cpuVal = New-Object System.Collections.Generic.List[double]
$svcAt = New-Object System.Collections.Generic.List[double]
$svcVal = New-Object System.Collections.Generic.List[double]
$procAt = New-Object System.Collections.Generic.List[double]
$procVal = New-Object System.Collections.Generic.List[double]
$svcSeen = @{}; $procSeen = @{}
foreach ($line in $seg) {
    if ($line -match '\[插件\] #\d+\s+\+\s*([0-9.]+)s') { $active.Add([double]$Matches[1]) }
    elseif ($line -match '观察者挂载\s+\+\s*([0-9.]+)s') { if ($null -eq $mount) { $mount = [double]$Matches[1] } }
    elseif ($line -match '批量激活结束.*\+\s*([0-9.]+)s') { if ($null -eq $bulk) { $bulk = [double]$Matches[1] } }
    elseif ($line -match 'host ready.*\+\s*([0-9.]+)s') { if ($null -eq $ready) { $ready = [double]$Matches[1] } }
    elseif ($line -match '窗口可见.*\+\s*([0-9.]+)s') { if ($null -eq $window) { $window = [double]$Matches[1] } }
    elseif ($line -match '\[进程\].*\+\s*([0-9.]+)s\s+(.*?)\s+pid=') {
        $t = [double]$Matches[1]; $tag = $Matches[2]
        $isConsole = $tag -eq 'conhost(附庸)'
        $isShell = $tag -like 'shell工具*'
        $procId = ($line -replace '.*pid=(\d+).*','$1')
        if (-not $procSeen.ContainsKey($procId)) { $procSeen[$procId] = $true; $procAt.Add($t); $procVal.Add([double]$procSeen.Count) }
        if (-not $isConsole -and -not $isShell -and -not $svcSeen.ContainsKey($procId)) { $svcSeen[$procId] = $true; $svcAt.Add($t); $svcVal.Add([double]$svcSeen.Count) }
    }
    elseif ($line -match '\[心跳\].*\+\s*([0-9.]+)s.*服务\s+(\d+)\s+·\s+CPU\s+([0-9.]+)s') {
        $cpuAt.Add([double]$Matches[1]); $cpuVal.Add([double]$Matches[3])
        $svcAt.Add([double]$Matches[1]); $svcVal.Add([double]$Matches[2])
    }
}
if ($null -eq $mount -or $null -eq $bulk -or $null -eq $ready) { Write-Host '这一轮的时间线不完整' -ForegroundColor Red; exit 1 }

function At($listT, $listV, [double]$t) {
    $v = 0.0
    for ($i = 0; $i -lt $listT.Count; $i++) { if ($listT[$i] -le $t) { $v = [double]$listV[$i] } else { break } }
    return $v
}

# ---- 新模型的常量与缓存 ----
$cacheCpu = Join-Path $projectRoot 'runtime\cache-cpu.json'
$expectedCpu = 6.0; $expectedServe = 7
try { if (Test-Path $cacheCpu) { $c = Get-Content $cacheCpu -Raw | ConvertFrom-Json; if ($c.cpu) { $expectedCpu = [double]$c.cpu }; if ($c.serve) { $expectedServe = [int]$c.serve } } } catch { }
$cacheTotal = Join-Path $projectRoot 'runtime\cache-total.json'
$predTotal = 386
try { if (Test-Path $cacheTotal) { $predTotal = [int](Get-Content $cacheTotal -Raw | ConvertFrom-Json).total } } catch { }
$W1 = 37.0; $W2 = 17.0; $W3 = 37.0; $W4 = 9.0
$P1 = $W1; $P2 = $P1 + $W2; $P3 = $P2 + $W3; $P4 = 100.0
Write-Host ("分母：expectedCpu={0}s  expectedServe={1}  predTotal={2}" -f $expectedCpu, $expectedServe, $predTotal)
Write-Host ("分段：①引擎 0→{0}%  ②插件 {0}→{1}%  ③服务 {1}→{2}%  ④界面 {2}→{3}%" -f $P1, $P2, $P3, $P4)
Write-Host ''

# ---- 回放 ----
$lastPct = 0.0
$svcAtServe = 0.0; $serveStarted = $false
$rows = New-Object System.Collections.Generic.List[object]
$back = 0
for ($t = 0.0; $t -le ($window + 0.5); $t += 0.1) {
    $cpu = At $cpuAt $cpuVal $t
    $svc = At $svcAt $svcVal $t
    $proc = At $procAt $procVal $t
    $act = 0
    foreach ($a in $active) { if ($a -le $t) { $act++ } else { break } }
    $phase = if ($t -ge $ready) { 4 } elseif ($t -ge $bulk) { 3 } elseif ($t -ge $mount) { 2 } else { 1 }
    if ($phase -eq 3 -and -not $serveStarted) { $serveStarted = $true; $svcAtServe = $svc }
    $type = switch ($phase) { 2 {'加载插件'} 3 {'加载服务'} 4 {'呈现界面'} default {'加载引擎'} }
    $p = [math]::Max(6.0 * [math]::Min(1.0, $proc / 12.0), ($P1 - 0.6) * (1 - [math]::Exp(-$cpu / [math]::Max(0.5, $expectedCpu / 2.0))))
    if ($act -gt 0) { $p = [math]::Max($p, $P1 + $W2 * [math]::Min(1.0, $act / $predTotal)) }
    if ($phase -ge 3) {
        $d = $svc - $svcAtServe; if ($d -lt 0) { $d = 0 }
        $r = [math]::Min(1.0, $d / [math]::Max(1, $expectedServe))
        if ($t -ge $ready) { $r = 1.0 }
        $p = [math]::Max($p, $P2 + $W3 * $r)
    }
    if ($t -ge $ready) {
        if ($t -ge $window) { $p = $P4 }
        else { $rt = $t - $ready; $p = [math]::Max($p, $P3 + ($W4 - 1.2) * (1 - [math]::Exp(-$rt / 0.8))) }
    }
    $pct = [math]::Max($lastPct, [math]::Min(100.0, $p))
    if ($pct -lt $lastPct - 0.001) { $back++ }
    $lastPct = $pct
    $rows.Add([pscustomobject]@{ t = $t; pct = $pct; type = $type; cpu = $cpu; svc = $svc; act = $act })
}

Write-Host ("{0,6} {1,8} {2,10} {3,8} {4,6} {5,6}" -f '秒', '百分比', 'badge 类型', 'CPU', '服务', '已激活')
$prevType = ''
foreach ($r in $rows) {
    if ([math]::Round($r.t * 10) % 10 -ne 0) { continue }
    if ($r.type -ne $prevType) { Write-Host ("{0,6:N2} {1,7:N1}% {2,10} {3,8:N1} {4,6} {5,6}" -f $r.t, $r.pct, $r.type, $r.cpu, $r.svc, $r.act); $prevType = $r.type }
}
$final = $rows[$rows.Count - 1]
Write-Host ''
Write-Host ("终值 {0:N1}%   倒退次数 {1}" -f $final.pct, $back)
# 每段推进了多少个点（按真实时间边界切段）
$bounds = @(@(0.0, $mount, '加载引擎'), @($mount, $bulk, '加载插件'), @($bulk, $ready, '加载服务'), @($ready, $window, '呈现界面'))
foreach ($b in $bounds) {
    $seg1 = @($rows | Where-Object { $_.t -ge $b[0] -and $_.t -le $b[1] })
    if ($seg1.Count -gt 1) {
        $a = $seg1[0].pct; $c = $seg1[-1].pct
        Write-Host ("  {0,-10} {1,6:N1}% → {2,6:N1}%   本段推进 {3,5:N1} 个点   (t {4:N2}~{5:N2}s)" -f $b[2], $a, $c, ($c - $a), $b[0], $b[1])
    }
}
if ($back -gt 0) { Write-Host 'FAIL  百分比出现倒退' -ForegroundColor Red; exit 1 }
if ($final.pct -lt 99.9) { Write-Host 'FAIL  终值没到 100%' -ForegroundColor Red; exit 1 }
Write-Host 'PASS  单调递增，终值 100%' -ForegroundColor Green
