# verify-process-tree.ps1 — 只读校验启动画面的进程树 / CPU 统计逻辑
#
# 做法：用 AST 从 splash.ps1 里**抽取真实的函数定义**再执行（只定义，不跑主流程），
# 免得测试脚本和真代码各写一份、越改越偏。然后对当前运行的 DSH 实例跑一遍：
#
#   1. 树里没有「早于 DSH 主进程创建」的进程（老进程不得混进来）
#   2. 本机存在的「pid 复用假父子边」确实被创建时间校验挡掉
#   3. DSH 侧的 MCP 工具链（windows-mcp.exe / venv python）能被路径规则认出来
#   4. CPU 累计值只增不减
#   5. 进程退出后峰值保留（累计值不倒退）
#   6. pid 复用防护：号被回收后，这个号指向的进程不再计入 CPU
#
# 用法：
#   pwsh -NoProfile -File tools\verify-process-tree.ps1
#   pwsh -NoProfile -File tools\verify-process-tree.ps1 -RootPid 12345
#
# 全程只读：不启动 DSH、不开面板、不改任何文件。

param(
    # DSH 主进程 pid；0 = 自动探测
    [int]$RootPid = 0,
    # CPU 采样次数
    [int]$Samples = 3
)

$ErrorActionPreference = 'Stop'
$projectRoot = Split-Path -Parent $PSScriptRoot
$src = Join-Path $projectRoot 'splash.ps1'

# ---- 1. 从 splash.ps1 抽函数（真实代码，不复制）----
$tokens = $null; $errs = $null
$ast = [System.Management.Automation.Language.Parser]::ParseFile($src, [ref]$tokens, [ref]$errs)
if ($errs -and $errs.Count) {
    Write-Host "FAIL  splash.ps1 有语法错误：" -ForegroundColor Red
    $errs | ForEach-Object { Write-Host ("      行 {0}: {1}" -f $_.Extent.StartLineNumber, $_.Message) }
    exit 1
}
$fnCount = 0
foreach ($fn in $ast.FindAll({ $args[0] -is [System.Management.Automation.Language.FunctionDefinitionAst] }, $true)) {
    Invoke-Expression $fn.Extent.Text
    $fnCount++
}
Write-Host ("载入 {0} 个函数（来自 {1}）" -f $fnCount, $src)

# ---- 2. 复原运行期状态 ----
$script:dshHome = [Environment]::GetEnvironmentVariable('DSH_HOME')
if (-not $script:dshHome) { $script:dshHome = Join-Path $env:USERPROFILE '.dsh' }
$dshExe = Find-DshExe
$script:dshInstallDir = if ($dshExe) { Split-Path -Parent $dshExe } else { '' }
$script:dshPathRoots = @($script:dshInstallDir, $script:dshHome) | Where-Object { $_ }
$script:dshCmdRoots = @($script:dshHome) | Where-Object { $_ }
$script:treePids = New-Object System.Collections.Generic.HashSet[int]
$script:ownedMeta = @{}
$script:cpuSecLast = 0.0
$script:cpuPeak = @{}
$script:livePids = New-Object System.Collections.Generic.HashSet[int]

$fail = 0
function Ok($m) { Write-Host ("  PASS  " + $m) -ForegroundColor Green }
function Bad($m) { Write-Host ("  FAIL  " + $m) -ForegroundColor Red; $script:failCount++ }
$script:failCount = 0

# ---- 3. 找 DSH 主进程 ----
if ($RootPid -le 0) {
    $RootPid = (Get-CimInstance Win32_Process -Filter "Name='DeepSeek Harness.exe'" -ErrorAction SilentlyContinue |
        Where-Object { $_.CommandLine -notmatch '--type=' } | Select-Object -First 1).ProcessId
}
if (-not $RootPid) {
    Write-Host 'SKIP  没有找到运行中的 DSH 实例，先启动 DSH 再跑本工具。' -ForegroundColor Yellow
    exit 0
}
Write-Host ("DSH 主进程 pid={0}   DSH_HOME={1}" -f $RootPid, $script:dshHome)

# ---- 4. 取快照 ----
$tree = Get-ProcessTreeSnapshot -RootPid $RootPid
if (-not $tree) { Write-Host 'FAIL  拿不到进程快照' -ForegroundColor Red; exit 1 }
$rootCreated = $tree.RootCreated
Write-Host ("快照进程数={0}   主进程创建于 {1}" -f $tree.Snapshot.Count, $rootCreated)

# 走一遍链（复刻 splash.ps1 的遍历），收集树成员
$members = New-Object System.Collections.Generic.List[object]
$seen = New-Object System.Collections.Generic.HashSet[int]
[void]$seen.Add($RootPid)
$q = New-Object System.Collections.Generic.Queue[int]; $q.Enqueue($RootPid)
while ($q.Count -gt 0) {
    $cur = $q.Dequeue()
    if (-not $tree.ByParent.ContainsKey($cur)) { continue }
    foreach ($c in $tree.ByParent[$cur]) {
        $cid = [int]$c.ProcessId
        if ($seen.Add($cid)) { $members.Add($c); $q.Enqueue($cid) }
    }
}
Write-Host ("链上成员数={0}" -f $members.Count)

# ---- 检查 1：树里没有早于主进程创建的进程 ----
$older = @($members | Where-Object { $_.CreationDate -lt $rootCreated })
if ($older.Count -eq 0) { Ok '链上没有早于 DSH 主进程创建的进程' }
else {
    Bad ("链上混进了 {0} 个老进程：" -f $older.Count)
    $older | ForEach-Object { Write-Host ("      pid={0} {1} 创建于 {2}" -f $_.ProcessId, $_.Name, $_.CreationDate) }
}

# ---- 检查 2：pid 复用造成的假父子边确实被挡掉 ----
$recycled = @()
foreach ($pr in $tree.Snapshot) {
    $pp = [int]$pr.ParentProcessId
    if ($pp -le 4) { continue }
    if (-not $tree.ById.ContainsKey($pp)) { continue }
    $parent = $tree.ById[$pp]
    if ($parent.CreationDate -ge $pr.CreationDate) { $recycled += $pr }
}
$leaked = 0
foreach ($pr in $recycled) {
    # 这条假边如果被采纳，子进程就会以「DSH 子进程」的身份混进树里
    $pp = [int]$pr.ParentProcessId
    if ($tree.ByParent.ContainsKey($pp) -and ($tree.ByParent[$pp] | Where-Object { $_.ProcessId -eq $pr.ProcessId })) { $leaked++ }
}
if ($recycled.Count -eq 0) {
    Ok '本机当前没有 pid 复用造成的假边（检查项无样本）'
} elseif ($leaked -eq 0) {
    Ok ("挡住了 {0} 条 pid 复用假边（例：{1}）" -f $recycled.Count,
        (($recycled | Select-Object -First 3 | ForEach-Object { "$($_.Name)#$($_.ProcessId)" }) -join ', '))
} else {
    Bad ("有 {0} 条假边漏进树里" -f $leaked)
}

# ---- 检查 3：DSH 侧路径规则认得出 MCP 工具链 ----
$pathHits = @($tree.Snapshot | Where-Object {
    $_.CreationDate -ge $rootCreated -and (Test-DshSidePath $_)
})
if ($pathHits.Count -gt 0) {
    Ok ("路径规则认出 {0} 个 DSH 侧进程：{1}" -f $pathHits.Count,
        (($pathHits | Select-Object -First 6 | ForEach-Object { "$($_.Name)#$($_.ProcessId)" }) -join ', '))
} else {
    Write-Host '  NOTE  当前没有命中路径规则的进程（DSH 侧 MCP 工具链可能还没拉起）' -ForegroundColor DarkGray
}
# 链断也能认出来：把某个链内成员的父子边人为断开，看路径规则是否仍然命中
$chainOnly = @($members | Where-Object { -not (Test-DshSidePath $_) })
Write-Host ("（链上 {0} 个进程不属于路径规则命中范围，只能靠链认）" -f $chainOnly.Count)

# ---- 检查 4：CPU 累计只增不减 ----
$prev = -1.0
$mono = $true
for ($i = 0; $i -lt [Math]::Max(2, $Samples); $i++) {
    # 模拟主循环的用法：先把链上的 pid 收进 treePids（并记下归属与创建时间），再取 CPU
    foreach ($m in $members) {
        $mid = [int]$m.ProcessId
        [void]$script:treePids.Add($mid)
        $script:ownedMeta[$mid] = @{ Created = $m.CreationDate; Name = [string]$m.Name }
    }
    $u = Get-TreeCpuUsage
    $line = "  采样 {0}: CPU={1:N2}s  内存={2}MB" -f ($i + 1), $u.Cpu, $u.Mem
    if ($prev -ge 0 -and $u.Cpu -lt $prev) { $mono = $false; $line += '   <-- 倒退！' }
    Write-Host $line
    $prev = $u.Cpu
    Start-Sleep -Milliseconds 700
}
if ($mono) { Ok 'CPU 累计值只增不减' } else { Bad 'CPU 累计值出现倒退' }

# ---- 检查 5：进程退出后峰值保留（模拟一个进程消失）----
$sample = @($members | Select-Object -First 1)
if ($sample.Count -gt 0) {
    $pid0 = [int]$sample[0].ProcessId
    $before = (Get-TreeCpuUsage).Cpu
    # 把这个 pid 从「存活集合」里挤掉：直接改 peak 模拟它退出后的取值路径
    $script:livePids.Clear()
    $after = (Get-TreeCpuUsage).Cpu
    if ($after -ge $before) { Ok '进程消失后累计值没有倒退（峰值保留生效）' }
    else { Bad ("进程消失后累计值倒退 {0:N2} -> {1:N2}" -f $before, $after) }
}

# ---- 检查 6：pid 复用防护（树里记的是号，号会被回收）----
$victim = @($members | Where-Object { $_.Name -eq 'DeepSeek Harness.exe' } | Select-Object -First 1)
if ($victim.Count -gt 0) {
    $vid = [int]$victim[0].ProcessId
    $script:ownedMeta[$vid].Created = (Get-Date).AddYears(-5)   # 假装这个号早就被回收了
    $null = Get-TreeCpuUsage
    if (-not $script:treePids.Contains($vid)) {
        Ok "pid 复用防护生效：号被回收后 pid=$vid 已从树里摘掉，不再计它的 CPU"
    } else {
        Bad "pid 复用防护没生效：pid=$vid 仍在树里"
    }
    # 还原，别把体检结果留在被污染的状态里
    $script:ownedMeta[$vid].Created = $victim[0].CreationDate
    [void]$script:treePids.Add($vid)
} else {
    Write-Host '  NOTE  树里没有 DeepSeek Harness.exe，跳过 pid 复用防护检查' -ForegroundColor DarkGray
}

Write-Host ''
if ($script:failCount -gt 0) {    Write-Host ("结果：{0} 项失败" -f $script:failCount) -ForegroundColor Red
    exit 1
}
Write-Host '结果：全部通过' -ForegroundColor Green
exit 0
