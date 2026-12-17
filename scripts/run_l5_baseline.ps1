# run_l5_baseline.ps1 - L5 八项核心指标基线采集（W-V7 / SubTask 8.2）
#
# 用途：一次性采集 L5 知识层重构波次的 8 项核心指标基线（构建时间 / 启动延迟 /
#       工具调用延迟 / 系统吞吐量 / CPU 利用率 / 内存占用 / 调度开销 / 失败率）。
#
# 硬纪律（不得放宽）：
#   1. 硬前置：工具链可用 + 磁盘可用量 >= 阈值（默认 40 GiB）+ 工作目录是 workspace 根；
#      任一不过 => 立即非零退出，且**不产出 summary.json / report.md**（不产出「成功」报告）。
#   2. 零执行防护：任何指标若实际采样数 n=0，必须写 executed=false + failure_reason，
#      并让整体退出码非零；**绝不**把 0 样本记为通过、也**绝不**用 0 填充指标。
#   3. p95 口径：n < 20 时 p95 = null 并写明原因；**禁止**用 max 冒充 p95。
#   4. 阈值一律「待校准」：summary.json 里 threshold=null + threshold_status="待校准"；
#      **绝不**把任何数值写进 scripts/perf_thresholds.toml / scripts/gate_manifest.toml。
#   5. 可重入：按日期分目录；同日重跑覆盖本目录并在 summary.json 记 run_count。
#   6. 任一步失败 => 整体非零退出，但已产出数据全部保留（不删归档）。
#
# 用法：
#   powershell -NoProfile -ExecutionPolicy Bypass -File scripts/run_l5_baseline.ps1 -Help
#   powershell -NoProfile -ExecutionPolicy Bypass -File scripts/run_l5_baseline.ps1 -Quick -OutDir tmp/l5-baseline-2026-12-11
#   powershell -NoProfile -ExecutionPolicy Bypass -File scripts/run_l5_baseline.ps1 -SkipBuild
#
# 环境变量（仅用于自检/失败路径自证，默认值即生产口径）：
#   L5_MIN_FREE_GIB  磁盘预检阈值（GiB），默认 40
#   L5_CLI_BIN       被测 CLI 二进制路径，默认 target/debug/chimera.exe（Windows）
#
# 退出码：0 = 全部指标 executed 且全部步骤 rc=0；1 = 有步骤失败或零执行；2 = 硬前置拒绝
#
# 采样方法（与 scripts/measure_rss.ps1 同款）：
#   System.Diagnostics.Process 启动被测进程 -> 启动即轮询 PeakWorkingSet64（取峰值）
#   -> 双流 ReadAsync 记录首字节到达时刻 -> WaitForExit 后取 ExitCode / TotalProcessorTime。
#   （不用 Start-Process -PassThru：本机实测其 ExitCode 恒为 $null，无法判失败率。）
#
# 测量有效性（W-V8 Phase 2 修正，两项）：
#   1. 被测二进制**显式、确定性构建**：采样前执行
#      `cargo build -p chimera-cli --bin chimera --profile test --jobs 2 --message-format=json`，
#      构建前先删除被测路径（保证 cargo uplift 一定发生，杜绝「上一次测试运行的副作用产物」）。
#      构建命令 / profile / 产物路径 / 字节数 / SHA256 / mtime 全部写入 metadata.json 与
#      build/cli_binary_build.json；该构建**不计入 build_time 统计**（build_time 口径不变）。
#   2. **采样前预热**：每个系列先跑 k 次预热（本脚本 k=5），预热样本**不计入任何统计**、
#      不写入主 CSV（另存 <series>.warmup.csv），但脚本输出显式打印预热次数与预热读数范围。
#      预热不改变 primary_series / n / p95 口径。

[CmdletBinding()]
param(
    [string]$OutDir = "",
    [switch]$Quick,
    [switch]$SkipBuild,
    [switch]$Help
)

$ErrorActionPreference = 'Stop'

# ---------------------------------------------------------------------------
# 0. Help
# ---------------------------------------------------------------------------
if ($Help) {
    Write-Host @"
run_l5_baseline.ps1 - L5 八项核心指标基线采集（W-V7 / SubTask 8.2）

参数：
  -OutDir <path>   产物目录（缺省 tmp/l5-baseline-<YYYY-MM-DD>）
  -Quick           自检小档：每系列 n=100；build_time 只跑 cargo check ×2；bench 用短测量窗口
                   （被测二进制的确定性构建独立于 build_time 统计，Quick / 非 Quick 均执行）
  -SkipBuild       跳过构建步骤，复用既有产物（build_time 记 executed=false + skipped_by_flag；
                   被测二进制确定性构建同样跳过，但二进制身份仍记录）
  -Help            显示本帮助

环境变量：
  L5_MIN_FREE_GIB  磁盘预检阈值（GiB），默认 40
  L5_CLI_BIN       被测 CLI 二进制路径，默认 target/debug/chimera.exe（覆盖时不做确定性构建覆写）

步骤顺序：
  元数据 -> 构建时间 -> 被测二进制确定性构建 -> 启动延迟（含预热）-> 工具调用延迟（含预热）
  -> 吞吐 -> CPU -> 内存 -> 调度开销 -> 失败率 -> 聚合 summary.json + report.md

退出码：0 全绿 / 1 有步骤失败或零执行 / 2 硬前置拒绝（不产出成功报告）
"@
    exit 0
}

# ---------------------------------------------------------------------------
# 1. 仓库根与工具链环境
# ---------------------------------------------------------------------------
$repoRoot = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
Set-Location $repoRoot

if (-not $env:CARGO_HOME) { $env:CARGO_HOME = Join-Path $repoRoot '.toolchain/cargo' }
if (-not $env:RUSTUP_HOME) { $env:RUSTUP_HOME = Join-Path $repoRoot '.toolchain/rustup' }
$env:TMP = Join-Path $repoRoot 'tmp'
$env:TEMP = $env:TMP
$env:RUST_MIN_STACK = '33554432'
$env:CARGO_INCREMENTAL = '0'
$env:PATH = "$(Join-Path $env:CARGO_HOME 'bin');D:\msys64\mingw64\bin;$env:PATH"

$today = (Get-Date).ToString('yyyy-MM-dd')
if (-not $OutDir) { $OutDir = Join-Path 'tmp' ("l5-baseline-" + $today) }

# 采样规模
$nPerSeries = if ($Quick) { 100 } else { 300 }
$benchWarmup = if ($Quick) { 1 } else { 3 }
$benchMeasure = if ($Quick) { 2 } else { 5 }
$benchSampleSize = 100

# 测量有效性参数（W-V8 Phase 2）
# - 每个系列采样前的预热次数：预热样本不计入任何统计，不写主 CSV。
$warmupPerSeries = 5
# - 被测二进制的确定性构建口径：固定 --profile test，与历史被测二进制同 profile
#   （.cargo/config.toml [profile.test] = opt-level 0 / codegen-units 16 / debug 0），
#   保证读数可与历史基线对拍；改 profile 会让读数口径跳变。
$cliBuildProfile = 'test'
$cliBuildPackage = 'chimera-cli'
$cliBuildBinName = 'chimera'

$minFreeGiB = 40.0
if ($env:L5_MIN_FREE_GIB) {
    $parsed = 0.0
    if ([double]::TryParse($env:L5_MIN_FREE_GIB, [ref]$parsed)) { $minFreeGiB = $parsed }
    else { Write-Host "[FAIL] L5_MIN_FREE_GIB 不是数字: $env:L5_MIN_FREE_GIB"; exit 2 }
}
$cliBin = if ($env:L5_CLI_BIN) { $env:L5_CLI_BIN } else { Join-Path $repoRoot 'target/debug/chimera.exe' }

# 固定检索模式（确定性、无网络；当前知识库为空 => 零命中，但完整走 FTS5 查询路径）
$toolCallPattern = 'event'

# 启动延迟候选命令（全部经源码核对为纯本地、无网络、无 LLM；doctor 的 LLM 维按 ADR-272
# 只做配置解析校验，不探测连通性）
$startupCommands = @(
    @{ name = 'version'; args = '--no-banner --version'; primary = $false }
    @{ name = 'config_path'; args = '--no-banner config path'; primary = $false }
    @{ name = 'config_show'; args = '--no-banner config show'; primary = $true }
    @{ name = 'cost'; args = '--no-banner cost'; primary = $false }
    @{ name = 'doctor'; args = '--no-banner doctor'; primary = $false }
)

# ---------------------------------------------------------------------------
# 2. 辅助函数
# ---------------------------------------------------------------------------
function Write-TextFile {
    param([string]$Path, [string]$Content)
    $dir = Split-Path -Parent $Path
    if ($dir -and -not (Test-Path $dir)) { New-Item -ItemType Directory -Force -Path $dir | Out-Null }
    $enc = New-Object System.Text.UTF8Encoding($false)
    [System.IO.File]::WriteAllText($Path, $Content, $enc)
}

function Write-JsonFile {
    param([string]$Path, $Object, [int]$Depth = 8)
    Write-TextFile -Path $Path -Content ($Object | ConvertTo-Json -Depth $Depth)
}

function Get-Stats {
    # 统计口径：n / min / median / p95(nearest-rank) / max / mean
    # p95 仅在 n >= MinP95 时给出，否则 null + 原因（禁止用 max 冒充）。
    param(
        [double[]]$Values,
        [int]$MinP95 = 20,
        [int]$Round = 3
    )
    $arr = @($Values | Where-Object { $null -ne $_ })
    $n = $arr.Count
    if ($n -eq 0) {
        return [ordered]@{
            n = 0; min = $null; median = $null; p95 = $null; max = $null; mean = $null
            p95_note = 'n=0：无样本（零执行）'
        }
    }
    $sorted = @($arr | Sort-Object)
    $sum = 0.0
    foreach ($v in $arr) { $sum += [double]$v }
    $mean = $sum / $n
    if ($n % 2 -eq 1) {
        $median = $sorted[[int][Math]::Floor(($n - 1) / 2)]
    } else {
        $median = ($sorted[[int]($n / 2) - 1] + $sorted[[int]($n / 2)]) / 2.0
    }
    $p95 = $null
    $note = $null
    if ($n -ge $MinP95) {
        $idx = [int][Math]::Ceiling(0.95 * $n) - 1
        if ($idx -lt 0) { $idx = 0 }
        $p95 = $sorted[$idx]
    } else {
        $note = "n=$n < $MinP95：样本数不足以估计 p95（按口径置 null，禁止用 max 冒充）"
    }
    $p95r = $null
    if ($null -ne $p95) { $p95r = [Math]::Round([double]$p95, $Round) }
    return [ordered]@{
        n        = $n
        min      = [Math]::Round([double]$sorted[0], $Round)
        median   = [Math]::Round([double]$median, $Round)
        p95      = $p95r
        max      = [Math]::Round([double]$sorted[$n - 1], $Round)
        mean     = [Math]::Round([double]$mean, $Round)
        p95_note = $note
    }
}

function Invoke-Sample {
    # 单次被测进程采样：wall / 首字节 / PeakWorkingSet64 / CPU 时间 / 退出码
    param(
        [string]$Exe,
        [string]$Arguments,
        [string]$WorkingDirectory,
        [int]$TimeoutSec = 300
    )
    $res = [ordered]@{
        exit_code       = $null
        status          = 'error'
        wall_ms         = $null
        first_output_ms = $null
        first_stdout_ms = $null
        peak_rss_bytes  = 0L
        cpu_s           = $null
        stdout_bytes    = 0L
        stderr_bytes    = 0L
        polls           = 0
        error           = $null
    }
    $psi = New-Object System.Diagnostics.ProcessStartInfo
    $psi.FileName = $Exe
    $psi.Arguments = $Arguments
    $psi.UseShellExecute = $false
    $psi.RedirectStandardOutput = $true
    $psi.RedirectStandardError = $true
    $psi.CreateNoWindow = $true
    $psi.WorkingDirectory = $WorkingDirectory

    $proc = $null
    $sw = [System.Diagnostics.Stopwatch]::StartNew()
    try {
        $proc = [System.Diagnostics.Process]::Start($psi)
    } catch {
        $res.error = $_.Exception.Message
        $sw.Stop()
        return $res
    }

    $peak = 0L
    $polls = 0
    try { $proc.Refresh(); $peak = $proc.PeakWorkingSet64; $polls++ } catch { }

    $obuf = New-Object byte[] 8192
    $ebuf = New-Object byte[] 8192
    $outLen = 0L
    $errLen = 0L
    $firstOut = $null
    $firstStdout = $null
    $outTask = $proc.StandardOutput.BaseStream.ReadAsync($obuf, 0, $obuf.Length)
    $errTask = $proc.StandardError.BaseStream.ReadAsync($ebuf, 0, $ebuf.Length)
    $outDone = $false
    $errDone = $false
    $timedOut = $false
    while (-not ($outDone -and $errDone)) {
        if (-not $outDone -and $outTask.Wait(5)) {
            $nread = $outTask.Result
            if ($nread -le 0) { $outDone = $true }
            else {
                if ($null -eq $firstOut) { $firstOut = $sw.Elapsed.TotalMilliseconds }
                if ($null -eq $firstStdout) { $firstStdout = $sw.Elapsed.TotalMilliseconds }
                $outLen += $nread
                $outTask = $proc.StandardOutput.BaseStream.ReadAsync($obuf, 0, $obuf.Length)
            }
        }
        if (-not $errDone -and $errTask.Wait(5)) {
            $nread = $errTask.Result
            if ($nread -le 0) { $errDone = $true }
            else {
                if ($null -eq $firstOut) { $firstOut = $sw.Elapsed.TotalMilliseconds }
                $errLen += $nread
                $errTask = $proc.StandardError.BaseStream.ReadAsync($ebuf, 0, $ebuf.Length)
            }
        }
        try {
            $proc.Refresh()
            $p = $proc.PeakWorkingSet64
            if ($p -gt $peak) { $peak = $p }
            $polls++
        } catch { }
        if ($sw.Elapsed.TotalSeconds -gt $TimeoutSec) {
            $timedOut = $true
            try { $proc.Kill() } catch { }
            break
        }
    }
    try { $proc.WaitForExit(10000) | Out-Null } catch { }
    $sw.Stop()

    $res.wall_ms = [Math]::Round($sw.Elapsed.TotalMilliseconds, 3)
    if ($null -ne $firstOut) { $res.first_output_ms = [Math]::Round($firstOut, 3) }
    if ($null -ne $firstStdout) { $res.first_stdout_ms = [Math]::Round($firstStdout, 3) }
    $res.peak_rss_bytes = $peak
    $res.stdout_bytes = $outLen
    $res.stderr_bytes = $errLen
    $res.polls = $polls
    try { $res.cpu_s = [Math]::Round($proc.TotalProcessorTime.TotalSeconds, 6) } catch { $res.cpu_s = $null }
    try { $res.exit_code = $proc.ExitCode } catch { $res.exit_code = $null }
    if ($timedOut) { $res.status = 'timeout' }
    elseif ($null -ne $res.exit_code) { $res.status = 'exited' }
    else { $res.status = 'unknown' }
    try { $proc.Dispose() } catch { }
    return $res
}

function Invoke-Series {
    # 连续 n 次采样同一命令；返回逐样本数组 + 统计
    # W-V8 Phase 2：采样前先跑 -Warmup 次预热；预热样本不计入任何统计、不写主 CSV。
    param(
        [string]$SeriesName,
        [string]$Exe,
        [string]$Arguments,
        [int]$N,
        [string]$CsvPath,
        [string]$WorkingDirectory,
        [int]$Warmup = 0
    )
    $rows = New-Object System.Collections.ArrayList
    $firstOut = New-Object System.Collections.ArrayList
    $wall = New-Object System.Collections.ArrayList
    $peakMb = New-Object System.Collections.ArrayList
    $cpuRatio = New-Object System.Collections.ArrayList
    $failFlags = New-Object System.Collections.ArrayList
    $failures = 0
    $noOutput = 0
    $unmeasurableRss = 0
    $totalWallS = 0.0
    $successOps = 0

    # ---- 预热（不计入统计）----
    $warmRows = New-Object System.Collections.ArrayList
    $warmFirst = New-Object System.Collections.ArrayList
    $warmWall = New-Object System.Collections.ArrayList
    $warmFailures = 0
    for ($w = 1; $w -le $Warmup; $w++) {
        $wr = Invoke-Sample -Exe $Exe -Arguments $Arguments -WorkingDirectory $WorkingDirectory
        $wFailed = $false
        if ($wr.status -ne 'exited' -or $null -eq $wr.exit_code -or $wr.exit_code -ne 0) { $wFailed = $true }
        if ($wFailed) { $warmFailures++ }
        if ($null -ne $wr.first_output_ms) { [void]$warmFirst.Add([double]$wr.first_output_ms) }
        if ($null -ne $wr.wall_ms) { [void]$warmWall.Add([double]$wr.wall_ms) }
        [void]$warmRows.Add([pscustomobject]@{
                idx             = $w
                exit_code       = $wr.exit_code
                status          = $wr.status
                wall_ms         = $wr.wall_ms
                first_output_ms = $wr.first_output_ms
                error           = $wr.error
            })
    }
    $warmFirstStats = Get-Stats -Values $warmFirst.ToArray() -Round 3
    $warmWallStats = Get-Stats -Values $warmWall.ToArray() -Round 3
    $warmupCsv = $null
    if ($CsvPath -and $Warmup -gt 0) {
        $warmupCsv = [System.IO.Path]::ChangeExtension($CsvPath, '.warmup.csv')
        $wlines = New-Object System.Collections.Generic.List[string]
        $wlines.Add('idx,exit_code,status,wall_ms,first_output_ms,error')
        foreach ($wrow in $warmRows) {
            $wlines.Add(('{0},{1},{2},{3},{4},{5}' -f `
                        $wrow.idx, $wrow.exit_code, $wrow.status, $wrow.wall_ms, $wrow.first_output_ms, ($wrow.error -replace ',', ';')))
        }
        Write-TextFile -Path $warmupCsv -Content ($wlines -join "`n")
    }

    for ($i = 1; $i -le $N; $i++) {
        $r = Invoke-Sample -Exe $Exe -Arguments $Arguments -WorkingDirectory $WorkingDirectory
        $failed = $false
        if ($r.status -ne 'exited' -or $null -eq $r.exit_code -or $r.exit_code -ne 0) { $failed = $true }
        if ($failed) { $failures++ } else { $successOps++ }
        if ($null -eq $r.first_output_ms) { $noOutput++ } else { [void]$firstOut.Add([double]$r.first_output_ms) }
        if ($null -ne $r.wall_ms) {
            [void]$wall.Add([double]$r.wall_ms)
            $totalWallS += ([double]$r.wall_ms / 1000.0)
        }
        if ($r.peak_rss_bytes -gt 0) { [void]$peakMb.Add([double]$r.peak_rss_bytes / 1MB) }
        else { $unmeasurableRss++ }
        if ($null -ne $r.cpu_s -and $r.cpu_s -ge 0 -and $null -ne $r.wall_ms -and $r.wall_ms -gt 0) {
            [void]$cpuRatio.Add([double]$r.cpu_s / ([double]$r.wall_ms / 1000.0))
        }
        [void]$failFlags.Add($(if ($failed) { 1.0 } else { 0.0 }))
        [void]$rows.Add([pscustomobject]@{
                idx             = $i
                exit_code       = $r.exit_code
                status          = $r.status
                wall_ms         = $r.wall_ms
                first_output_ms = $r.first_output_ms
                first_stdout_ms = $r.first_stdout_ms
                peak_rss_bytes  = $r.peak_rss_bytes
                cpu_s           = $r.cpu_s
                stdout_bytes    = $r.stdout_bytes
                stderr_bytes    = $r.stderr_bytes
                polls           = $r.polls
                error           = $r.error
            })
    }

    if ($CsvPath) {
        $lines = New-Object System.Collections.Generic.List[string]
        $lines.Add('idx,exit_code,status,wall_ms,first_output_ms,first_stdout_ms,peak_rss_bytes,cpu_s,stdout_bytes,stderr_bytes,polls,error')
        foreach ($row in $rows) {
            $lines.Add(('{0},{1},{2},{3},{4},{5},{6},{7},{8},{9},{10},{11}' -f `
                        $row.idx, $row.exit_code, $row.status, $row.wall_ms, $row.first_output_ms, `
                        $row.first_stdout_ms, $row.peak_rss_bytes, $row.cpu_s, $row.stdout_bytes, `
                        $row.stderr_bytes, $row.polls, ($row.error -replace ',', ';')))
        }
        Write-TextFile -Path $CsvPath -Content ($lines -join "`n")
    }

    return [pscustomobject]@{
        name             = $SeriesName
        arguments        = $Arguments
        requested_n      = $N
        samples          = $rows
        failures         = $failures
        success_ops      = $successOps
        no_output        = $noOutput
        unmeasurable_rss = $unmeasurableRss
        total_wall_s     = [Math]::Round($totalWallS, 3)
        first_output     = $firstOut
        wall             = $wall
        peak_mb          = $peakMb
        cpu_ratio        = $cpuRatio
        fail_flags       = $failFlags
        warmup           = [ordered]@{
            n                 = $Warmup
            counted_in_stats  = $false
            failures          = $warmFailures
            first_output_ms   = $warmFirstStats
            wall_ms           = $warmWallStats
            raw_csv           = $warmupCsv
        }
    }
}

function Invoke-Native {
    # 外部命令（cargo）执行：记录 wall / rc / 日志；不让 stderr 触发终止
    param(
        [string]$Name,
        [string]$LogFile,
        [string]$Exe,
        [string[]]$Arguments
    )
    $prev = $ErrorActionPreference
    $ErrorActionPreference = 'Continue'
    $sw = [System.Diagnostics.Stopwatch]::StartNew()
    $rc = $null
    $err = $null
    try {
        & $Exe @Arguments 2>&1 | Tee-Object -FilePath $LogFile | Out-Host
        $rc = $LASTEXITCODE
    } catch {
        $err = $_.Exception.Message
        $rc = -1
    } finally {
        $sw.Stop()
        $ErrorActionPreference = $prev
    }
    return [pscustomobject]@{
        name     = $Name
        exit_code = $rc
        wall_s   = [Math]::Round($sw.Elapsed.TotalSeconds, 3)
        log      = $LogFile
        error    = $err
    }
}

function Invoke-CargoCapture {
    # 被测二进制确定性构建专用：stdout / stderr 分离捕获（stdout 为 --message-format=json 的
    # 机器可读流，不能与 stderr 进度混流，也不能经 Tee-Object 落成 UTF-16）。
    param(
        [string]$Exe,
        [string[]]$Arguments,
        [string]$WorkingDirectory
    )
    $psi = New-Object System.Diagnostics.ProcessStartInfo
    $psi.FileName = $Exe
    $psi.Arguments = ($Arguments -join ' ')
    $psi.UseShellExecute = $false
    $psi.RedirectStandardOutput = $true
    $psi.RedirectStandardError = $true
    $psi.CreateNoWindow = $true
    $psi.WorkingDirectory = $WorkingDirectory

    $sw = [System.Diagnostics.Stopwatch]::StartNew()
    $rc = $null
    $err = $null
    $outText = ''
    $errText = ''
    try {
        $proc = [System.Diagnostics.Process]::Start($psi)
        $outTask = $proc.StandardOutput.ReadToEndAsync()
        $errTask = $proc.StandardError.ReadToEndAsync()
        $proc.WaitForExit()
        $outText = $outTask.GetAwaiter().GetResult()
        $errText = $errTask.GetAwaiter().GetResult()
        $rc = $proc.ExitCode
        try { $proc.Dispose() } catch { }
    } catch {
        $err = $_.Exception.Message
        $rc = -1
    } finally {
        $sw.Stop()
    }
    return [pscustomobject]@{
        exit_code = $rc
        wall_s    = [Math]::Round($sw.Elapsed.TotalSeconds, 3)
        stdout    = $outText
        stderr    = $errText
        error     = $err
    }
}

function New-Metric {
    param(
        [string]$Id,
        [string]$Unit,
        [string]$MeasuredObject,
        [string]$SamplePoint,
        [string]$Method,
        [string]$FailureCriterion
    )
    return [ordered]@{
        id                = $Id
        unit              = $Unit
        measured_object   = $MeasuredObject
        sample_point      = $SamplePoint
        method            = $Method
        failure_criterion = $FailureCriterion
        executed          = $false
        skipped_by_flag   = $false
        failure_reason    = $null
        n                 = 0
        min               = $null
        median            = $null
        p95               = $null
        max               = $null
        mean              = $null
        p95_note          = $null
        threshold         = $null
        threshold_status  = '待校准'
    }
}

# ---------------------------------------------------------------------------
# 3. 硬前置检查（任一不过 => 立即非零退出，不产出成功报告）
# ---------------------------------------------------------------------------
Write-Host "`n=== 0. 硬前置检查 ===" -ForegroundColor Cyan

$precheck = [ordered]@{
    checked_at       = (Get-Date).ToString('o')
    repo_root        = $repoRoot
    out_dir          = $OutDir
    min_free_gib     = $minFreeGiB
    toolchain_ok     = $false
    disk_ok          = $false
    workspace_ok     = $false
    rustc            = $null
    cargo            = $null
    disk_free_gib    = $null
    failures         = @()
}
$preFailures = New-Object System.Collections.ArrayList

# 3.1 workspace 根
$rootManifest = Join-Path $repoRoot 'Cargo.toml'
if (Test-Path $rootManifest) {
    $manifestText = [System.IO.File]::ReadAllText($rootManifest)
    if ($manifestText -match '(?m)^\s*\[workspace\]') { $precheck.workspace_ok = $true }
    else { [void]$preFailures.Add('根 Cargo.toml 存在但不含 [workspace] 段：当前目录不是 workspace 根') }
} else {
    [void]$preFailures.Add("未找到根 Cargo.toml：$rootManifest（当前目录不是 workspace 根）")
}

# 3.2 工具链
try {
    $precheck.rustc = (& rustc --version 2>&1 | Out-String).Trim()
    $precheck.cargo = (& cargo --version 2>&1 | Out-String).Trim()
    if ($precheck.rustc -match '^rustc ' -and $precheck.cargo -match '^cargo ') { $precheck.toolchain_ok = $true }
    else { [void]$preFailures.Add("工具链版本输出异常：rustc=[$($precheck.rustc)] cargo=[$($precheck.cargo)]") }
} catch {
    [void]$preFailures.Add("工具链不可用：$($_.Exception.Message)")
}

# 3.3 磁盘
try {
    $drive = Get-PSDrive D -ErrorAction Stop
    $precheck.disk_free_gib = [Math]::Round($drive.Free / 1GB, 2)
    if ($precheck.disk_free_gib -ge $minFreeGiB) { $precheck.disk_ok = $true }
    else {
        [void]$preFailures.Add((("磁盘可用量不足：{0} GiB < 阈值 {1} GiB。清理指引：先跑 scripts/cleanup_disk_space.ps1 -Diagnose，" +
                "再按需 SafeClean / ProjectClean（target/ 受保护清单管辖，需人工确认）") -f $precheck.disk_free_gib, $minFreeGiB))
    }
} catch {
    [void]$preFailures.Add("无法读取 D 盘可用量：$($_.Exception.Message)")
}

# 3.4 产物目录可写（不通过同样拒绝执行）
$outDirAbs = $null
try {
    if ([System.IO.Path]::IsPathRooted($OutDir)) { $outDirAbs = [System.IO.Path]::GetFullPath($OutDir) }
    else { $outDirAbs = [System.IO.Path]::GetFullPath((Join-Path $repoRoot $OutDir)) }
    New-Item -ItemType Directory -Force -Path $outDirAbs | Out-Null
    $probeFile = Join-Path $outDirAbs '.write-probe'
    [System.IO.File]::WriteAllText($probeFile, 'ok')
    Remove-Item $probeFile -Force
} catch {
    [void]$preFailures.Add("产物目录不可写：$OutDir（$($_.Exception.Message)）")
}

$precheck.failures = @($preFailures)
if ($preFailures.Count -gt 0) {
    Write-Host "[FAIL] 硬前置未通过，拒绝执行（不产出 summary.json / report.md）：" -ForegroundColor Red
    foreach ($f in $preFailures) { Write-Host "  - $f" -ForegroundColor Red }
    try { Write-JsonFile -Path (Join-Path $outDirAbs 'precheck.json') -Object $precheck } catch { }
    exit 2
}
Write-Host ("[ OK ] 工具链={0} / 磁盘={1} GiB >= {2} GiB / workspace 根确认" -f `
        $precheck.rustc, $precheck.disk_free_gib, $minFreeGiB) -ForegroundColor Green

# ---------------------------------------------------------------------------
# 4. 元数据
# ---------------------------------------------------------------------------
Write-Host "`n=== 1. 元数据 ===" -ForegroundColor Cyan
$steps = New-Object System.Collections.ArrayList
$metrics = [ordered]@{}

$runCount = 1
$prevSummary = Join-Path $outDirAbs 'summary.json'
if (Test-Path $prevSummary) {
    try {
        # 必须显式 UTF-8：Windows PowerShell 5.1 的 Get-Content 对无 BOM 文件按 ANSI(GBK) 解码，
        # 含中文的 summary.json 会被解成乱码并让 ConvertFrom-Json 抛 "Invalid object passed in"，
        # 静默把 run_count 重置为 1（本脚本实测踩过）。
        $prev = [System.IO.File]::ReadAllText($prevSummary, [System.Text.Encoding]::UTF8) | ConvertFrom-Json
        if ($prev.PSObject.Properties.Name -contains 'run_count' -and $prev.run_count) { $runCount = [int]$prev.run_count + 1 }
    } catch { $runCount = 1 }
}

$commit = ''
$branch = ''
$dirtyCount = 0
try { $commit = (git rev-parse HEAD 2>&1 | Out-String).Trim() } catch { $commit = 'unknown' }
try { $branch = (git rev-parse --abbrev-ref HEAD 2>&1 | Out-String).Trim() } catch { $branch = 'unknown' }
try { $dirtyCount = @(git status --porcelain 2>&1).Count } catch { $dirtyCount = -1 }

$binExists = Test-Path $cliBin
$binMtime = $null
$binSha = $null
$binSize = $null
if ($binExists) {
    $bi = Get-Item $cliBin
    $binMtime = $bi.LastWriteTime.ToString('o')
    $binSize = $bi.Length
    try { $binSha = (Get-FileHash -Path $cliBin -Algorithm SHA256).Hash } catch { $binSha = $null }
}

$metadata = [ordered]@{
    schema_version     = 1
    run_count          = $runCount
    started_at         = (Get-Date).ToString('o')
    repo_root          = $repoRoot
    commit             = $commit
    branch             = $branch
    dirty_files        = $dirtyCount
    quick              = [bool]$Quick
    skip_build         = [bool]$SkipBuild
    n_per_series       = $nPerSeries
    bench_warmup_s     = $benchWarmup
    bench_measure_s    = $benchMeasure
    bench_sample_size  = $benchSampleSize
    cpu_logical        = [Environment]::ProcessorCount
    rustc              = $precheck.rustc
    cargo              = $precheck.cargo
    disk_free_gib      = $precheck.disk_free_gib
    min_free_gib       = $minFreeGiB
    cli_bin            = $cliBin
    cli_bin_exists     = $binExists
    cli_bin_mtime      = $binMtime
    cli_bin_bytes      = $binSize
    cli_bin_sha256     = $binSha
    tool_call_command  = "--no-banner grep $toolCallPattern"
    tool_call_pattern  = $toolCallPattern
    startup_commands   = @($startupCommands | ForEach-Object { $_.args })
    precheck           = $precheck
}
Write-JsonFile -Path (Join-Path $outDirAbs 'metadata.json') -Object $metadata
Write-Host ("commit={0} branch={1} dirty={2} n_per_series={3} run_count={4}" -f `
        $commit, $branch, $dirtyCount, $nPerSeries, $runCount)

function Add-Step {
    param([string]$Name, [bool]$Ok, [string]$Error, [double]$DurationS, [string]$Log)
    [void]$steps.Add([ordered]@{
            name       = $Name
            ok         = $Ok
            error      = $Error
            duration_s = [Math]::Round($DurationS, 3)
            log        = $Log
        })
}

# ---------------------------------------------------------------------------
# 5. 构建时间
# ---------------------------------------------------------------------------
Write-Host "`n=== 2. 构建时间 ===" -ForegroundColor Cyan
$mBuild = New-Metric -Id 'build_time' -Unit 's' `
    -MeasuredObject 'workspace 全量类型检查 / 全量构建（cargo check / cargo build）' `
    -SamplePoint 'cargo 进程整体（spawn -> 退出）' `
    -Method 'Stopwatch 记录单次 cargo 命令 wall time + 退出码；check 连跑两次（第二次为纯增量），非 Quick 档追加 cargo build' `
    -FailureCriterion '任一 cargo 命令 rc != 0；或采样数 n=0（构建失败/被杀）=> executed=false'
$buildRuns = New-Object System.Collections.ArrayList
$buildWall = New-Object System.Collections.ArrayList

if ($SkipBuild) {
    $mBuild.skipped_by_flag = $true
    $mBuild.failure_reason = '显式 -SkipBuild：复用既有产物，未采集构建时间'
    Write-Host '[SKIP] -SkipBuild：跳过构建步骤（build_time 记 executed=false + skipped_by_flag）' -ForegroundColor Yellow
} else {
    $buildDir = Join-Path $outDirAbs 'build'
    New-Item -ItemType Directory -Force -Path $buildDir | Out-Null
    $plan = @(
        @{ name = 'check_run1'; args = @('check', '--workspace', '--jobs', '2') }
        @{ name = 'check_run2_incremental'; args = @('check', '--workspace', '--jobs', '2') }
    )
    if (-not $Quick) {
        $plan += @{ name = 'build_full'; args = @('build', '--workspace', '--jobs', '2') }
    }
    foreach ($p in $plan) {
        $log = Join-Path $buildDir ("$($p.name).log")
        $r = Invoke-Native -Name $p.name -LogFile $log -Exe 'cargo' -Arguments $p.args
        $ok = ($r.exit_code -eq 0)
        [void]$buildRuns.Add([ordered]@{
                name      = $p.name
                command   = ('cargo ' + ($p.args -join ' '))
                exit_code = $r.exit_code
                wall_s    = $r.wall_s
                log       = $log
                error     = $r.error
            })
        if ($null -ne $r.wall_s) { [void]$buildWall.Add([double]$r.wall_s) }
        Add-Step -Name ("build-" + $p.name) -Ok $ok -Error $(if ($ok) { $null } else { "exit=$($r.exit_code) $($r.error)" }) -DurationS $r.wall_s -Log $log
        if ($ok) { Write-Host ("[ OK ] build-{0} ({1}s)" -f $p.name, $r.wall_s) -ForegroundColor Green }
        else { Write-Host ("[FAIL] build-{0} exit={1}" -f $p.name, $r.exit_code) -ForegroundColor Red }
    }
    if ($buildWall.Count -gt 0) {
        $st = Get-Stats -Values $buildWall.ToArray() -Round 3
        $mBuild.executed = $true
        $mBuild.n = $st.n; $mBuild.min = $st.min; $mBuild.median = $st.median
        $mBuild.p95 = $st.p95; $mBuild.max = $st.max; $mBuild.mean = $st.mean; $mBuild.p95_note = $st.p95_note
    } else {
        $mBuild.failure_reason = '零执行：未采到任何构建 wall time'
    }
}
$mBuild['runs'] = @($buildRuns)
Write-JsonFile -Path (Join-Path $outDirAbs 'build/build_time.json') -Object $mBuild
$metrics['build_time'] = $mBuild

# ---------------------------------------------------------------------------
# 5b. 被测二进制确定性构建（W-V8 Phase 2：杜绝「上一次测试运行的副作用产物」）
# ---------------------------------------------------------------------------
Write-Host "`n=== 2b. 被测二进制确定性构建 ===" -ForegroundColor Cyan
$buildDir2 = Join-Path $outDirAbs 'build'
New-Item -ItemType Directory -Force -Path $buildDir2 | Out-Null

$cliBinFull = [System.IO.Path]::GetFullPath($cliBin)
$defaultBinFull = [System.IO.Path]::GetFullPath((Join-Path $repoRoot 'target/debug/chimera.exe'))
$isDefaultBin = ($cliBinFull.TrimEnd('\') -ieq $defaultBinFull.TrimEnd('\'))

$binBuildArgs = @('build', '-p', $cliBuildPackage, '--bin', $cliBuildBinName,
    '--profile', $cliBuildProfile, '--jobs', '2', '--message-format=json')
$binBuildCommand = ('cargo ' + ($binBuildArgs -join ' '))
$binBuildJsonLog = Join-Path $buildDir2 'cli_binary_build.stdout.json'
$binBuildErrLog = Join-Path $buildDir2 'cli_binary_build.stderr.log'
$binBuildRecordPath = Join-Path $buildDir2 'cli_binary_build.json'

$binBuildRecord = [ordered]@{
    command                 = $binBuildCommand
    profile                 = $cliBuildProfile
    package                 = $cliBuildPackage
    bin                     = $cliBuildBinName
    skipped_by_flag         = [bool]$SkipBuild
    pre_removed_bin         = $false
    exit_code               = $null
    wall_s                  = $null
    artifact_executable     = $null
    artifact_fresh          = $null
    artifact_profile        = $null
    measured_bin            = $cliBin
    measured_bin_is_default = $isDefaultBin
    measured_bin_exists     = $null
    measured_bin_bytes      = $null
    measured_bin_sha256     = $null
    measured_bin_mtime      = $null
    json_log                = $binBuildJsonLog
    stderr_log              = $binBuildErrLog
    error                   = $null
    note                    = '本构建不计入 build_time 统计（build_time 口径保持不变）'
}
$binGuardReason = $null

if ($SkipBuild) {
    Write-Host '[SKIP] -SkipBuild：跳过被测二进制确定性构建（复用既有产物，二进制身份仍记录）' -ForegroundColor Yellow
} else {
    # 构建前删除被测路径：dev / test 两个 profile 共用 target/debug 输出目录，被测二进制
    # 取决于「上一次跑过什么」；删除后 cargo 即使 unit fresh 也会重新 uplift（已实测），
    # 从而保证被测二进制一定是本次确定性构建的产物。
    if ($isDefaultBin -and (Test-Path $cliBinFull)) {
        try { Remove-Item $cliBinFull -Force; $binBuildRecord.pre_removed_bin = $true } catch { }
    }
    $r = Invoke-CargoCapture -Exe 'cargo' -Arguments $binBuildArgs -WorkingDirectory $repoRoot
    $binBuildRecord.exit_code = $r.exit_code
    $binBuildRecord.wall_s = $r.wall_s
    $binBuildRecord.error = $r.error
    Write-TextFile -Path $binBuildJsonLog -Content $r.stdout
    Write-TextFile -Path $binBuildErrLog -Content $r.stderr
    $artifact = $null
    foreach ($line in ($r.stdout -split "`r?`n")) {
        if (-not $line) { continue }
        try { $j = $line | ConvertFrom-Json } catch { continue }
        if ($j.reason -ne 'compiler-artifact') { continue }
        if ($j.target.name -ne $cliBuildBinName) { continue }
        if (@($j.target.kind) -notcontains 'bin') { continue }
        $artifact = $j
    }
    if ($null -ne $artifact) {
        $binBuildRecord.artifact_executable = $artifact.executable
        $binBuildRecord.artifact_fresh = [bool]$artifact.fresh
        $binBuildRecord.artifact_profile = $artifact.profile
    }
    $binOk = ($r.exit_code -eq 0) -and (Test-Path $cliBinFull)
    if (-not $binOk) {
        $binGuardReason = "零执行：被测二进制确定性构建失败（command=$binBuildCommand exit=$($r.exit_code)）"
    }
    Add-Step -Name 'build-cli-binary' -Ok $binOk `
        -Error $(if ($binOk) { $null } else { "exit=$($r.exit_code) $($r.error)" }) `
        -DurationS $r.wall_s -Log $binBuildJsonLog
    Write-Host ("[ {0} ] build-cli-binary profile={1} wall={2}s fresh={3}" -f `
            $(if ($binOk) { ' OK ' } else { 'FAIL' }), $cliBuildProfile, $r.wall_s, $binBuildRecord.artifact_fresh) `
        -ForegroundColor $(if ($binOk) { 'Green' } else { 'Red' })
}

# 构建后重新读取被测二进制身份，写入 metadata.json 与 build/cli_binary_build.json
$binExists = Test-Path $cliBinFull
$binMtime = $null
$binSize = $null
$binSha = $null
if ($binExists) {
    $bi = Get-Item $cliBinFull
    $binMtime = $bi.LastWriteTime.ToString('o')
    $binSize = $bi.Length
    try { $binSha = (Get-FileHash -Path $cliBinFull -Algorithm SHA256).Hash } catch { $binSha = $null }
}
$binBuildRecord.measured_bin_exists = $binExists
$binBuildRecord.measured_bin_bytes = $binSize
$binBuildRecord.measured_bin_sha256 = $binSha
$binBuildRecord.measured_bin_mtime = $binMtime
Write-JsonFile -Path $binBuildRecordPath -Object $binBuildRecord -Depth 8

$metadata.cli_bin = $cliBin
$metadata.cli_bin_exists = $binExists
$metadata.cli_bin_mtime = $binMtime
$metadata.cli_bin_bytes = $binSize
$metadata.cli_bin_sha256 = $binSha
$metadata['cli_bin_build'] = $binBuildRecord
$metadata['rustflags'] = $(if ($env:RUSTFLAGS) { $env:RUSTFLAGS } else { $null })
$metadata['warmup_per_series'] = $warmupPerSeries
Write-JsonFile -Path (Join-Path $outDirAbs 'metadata.json') -Object $metadata

Write-Host ("被测二进制：{0}（profile={1}）bytes={2} mtime={3}" -f $cliBin, $cliBuildProfile, $binSize, $binMtime)
Write-Host ("被测二进制 SHA256：{0}" -f $binSha)
if ($null -ne $binGuardReason) { Write-Host "[FAIL] $binGuardReason" -ForegroundColor Red }

# ---------------------------------------------------------------------------
# 6. 启动延迟
# ---------------------------------------------------------------------------
Write-Host "`n=== 3. 启动延迟 ===" -ForegroundColor Cyan
$mStartup = New-Metric -Id 'startup_latency' -Unit 'ms' `
    -MeasuredObject 'chimera CLI 冷启动（纯本地、无网络、无 LLM 的子命令）' `
    -SamplePoint '进程 spawn -> 任一输出流（stdout/stderr）首字节到达' `
    -Method 'System.Diagnostics.Process 启动 + 双流 ReadAsync 记录首字节时刻；每命令独立 n 次；峰值 RSS 与 CPU 时间同批采集' `
    -FailureCriterion '任一调用 rc != 0 或 status != exited 计入失败率；n=0 => executed=false'
$startupDir = Join-Path $outDirAbs 'startup'
New-Item -ItemType Directory -Force -Path $startupDir | Out-Null
$startupSeries = @()
$primaryStats = $null
$startupFailures = 0
$startupTotal = 0
$startupAllFailFlags = New-Object System.Collections.ArrayList

if (-not $binExists) {
    $mStartup.failure_reason = $(if ($null -ne $binGuardReason) { $binGuardReason } else { "零执行：被测二进制不存在 $cliBin" })
    Write-Host ("[FAIL] {0}" -f $mStartup.failure_reason) -ForegroundColor Red
} else {
    foreach ($c in $startupCommands) {
        $csv = Join-Path $startupDir ("$($c.name).raw.csv")
        $t0 = Get-Date
        $s = Invoke-Series -SeriesName $c.name -Exe $cliBin -Arguments $c.args -N $nPerSeries -CsvPath $csv -WorkingDirectory $repoRoot -Warmup $warmupPerSeries
        $dur = ((Get-Date) - $t0).TotalSeconds
        $st = Get-Stats -Values $s.first_output.ToArray() -Round 3
        $stWall = Get-Stats -Values $s.wall.ToArray() -Round 3
        $startupFailures += $s.failures
        $startupTotal += $s.requested_n
        foreach ($f in $s.fail_flags) { [void]$startupAllFailFlags.Add($f) }
        $rec = [ordered]@{
            name              = $c.name
            arguments         = $c.args
            primary           = [bool]$c.primary
            requested_n       = $s.requested_n
            failures          = $s.failures
            no_output_samples = $s.no_output
            first_output_ms   = $st
            wall_ms           = $stWall
            warmup            = $s.warmup
            raw_csv           = $csv
        }
        $startupSeries += $rec
        if ($c.primary) { $primaryStats = $st }
        Add-Step -Name ("startup-" + $c.name) -Ok ($s.failures -eq 0 -and $st.n -gt 0) `
            -Error $(if ($s.failures -gt 0) { "failures=$($s.failures)/$($s.requested_n)" } elseif ($st.n -eq 0) { '零执行' } else { $null }) `
            -DurationS $dur -Log $csv
        Write-Host ("[ {0} ] startup-{1} n={2} median_first_output={3}ms failures={4}" -f `
                $(if ($s.failures -eq 0 -and $st.n -gt 0) { ' OK ' } else { 'FAIL' }), $c.name, $st.n, $st.median, $s.failures) `
            -ForegroundColor $(if ($s.failures -eq 0 -and $st.n -gt 0) { 'Green' } else { 'Red' })
        Write-Host ("        warmup k={0}（不计入统计）first_output 范围 {1}~{2} ms / wall 范围 {3}~{4} ms / failures={5}" -f `
                $s.warmup.n, $s.warmup.first_output_ms.min, $s.warmup.first_output_ms.max, `
                $s.warmup.wall_ms.min, $s.warmup.wall_ms.max, $s.warmup.failures) -ForegroundColor DarkGray
    }
    if ($null -ne $primaryStats -and $primaryStats.n -gt 0) {
        $mStartup.executed = $true
        $mStartup.n = $primaryStats.n; $mStartup.min = $primaryStats.min; $mStartup.median = $primaryStats.median
        $mStartup.p95 = $primaryStats.p95; $mStartup.max = $primaryStats.max; $mStartup.mean = $primaryStats.mean
        $mStartup.p95_note = $primaryStats.p95_note
    } else {
        $mStartup.failure_reason = '零执行：主系列（config show）未采到任何首字节样本'
    }
}
$mStartup['primary_series'] = 'config_show'
$mStartup['primary_note'] = '指标级统计取主系列 config_show（完整组合根启动路径）；其余命令为辅助系列，见 series'
$mStartup['series'] = @($startupSeries)
Write-JsonFile -Path (Join-Path $outDirAbs 'startup/startup_latency.json') -Object $mStartup
$metrics['startup_latency'] = $mStartup

# ---------------------------------------------------------------------------
# 7. 工具调用延迟（+ 同批采集 CPU / 内存 / 吞吐原始样本）
# ---------------------------------------------------------------------------
Write-Host "`n=== 4. 工具调用延迟 ===" -ForegroundColor Cyan
$mTool = New-Metric -Id 'tool_call_latency' -Unit 'ms' `
    -MeasuredObject "确定性本地工具调用路径：chimera --no-banner grep $toolCallPattern（FTS5 知识通道检索，无网络）" `
    -SamplePoint '进程 spawn -> 退出（单次调用端到端 wall time）' `
    -Method '与启动延迟同一采样器；n 次独立进程；同批采集 peak RSS / CPU 时间 / 退出码' `
    -FailureCriterion '任一调用 rc != 0 或 status != exited 计入失败率；n=0 => executed=false'
$toolDir = Join-Path $outDirAbs 'toolcall'
New-Item -ItemType Directory -Force -Path $toolDir | Out-Null
$toolSeries = $null
$toolStats = $null

if (-not $binExists) {
    $mTool.failure_reason = $(if ($null -ne $binGuardReason) { $binGuardReason } else { "零执行：被测二进制不存在 $cliBin" })
    Write-Host ("[FAIL] {0}" -f $mTool.failure_reason) -ForegroundColor Red
} else {
    $toolCsv = Join-Path $toolDir 'tool_call.raw.csv'
    $t0 = Get-Date
    $toolArgs = "--no-banner grep $toolCallPattern"
    $toolSeries = Invoke-Series -SeriesName 'grep' -Exe $cliBin -Arguments $toolArgs -N $nPerSeries -CsvPath $toolCsv -WorkingDirectory $repoRoot -Warmup $warmupPerSeries
    $dur = ((Get-Date) - $t0).TotalSeconds
    $toolStats = Get-Stats -Values $toolSeries.wall.ToArray() -Round 3
    if ($toolStats.n -gt 0) {
        $mTool.executed = $true
        $mTool.n = $toolStats.n; $mTool.min = $toolStats.min; $mTool.median = $toolStats.median
        $mTool.p95 = $toolStats.p95; $mTool.max = $toolStats.max; $mTool.mean = $toolStats.mean
        $mTool.p95_note = $toolStats.p95_note
    } else {
        $mTool.failure_reason = '零执行：未采到任何工具调用 wall time'
    }
    Add-Step -Name 'toolcall-grep' -Ok ($toolSeries.failures -eq 0 -and $toolStats.n -gt 0) `
        -Error $(if ($toolSeries.failures -gt 0) { "failures=$($toolSeries.failures)/$($toolSeries.requested_n)" } elseif ($toolStats.n -eq 0) { '零执行' } else { $null }) `
        -DurationS $dur -Log $toolCsv
    Write-Host ("[ {0} ] toolcall-grep n={1} median={2}ms p95={3}ms failures={4}" -f `
            $(if ($toolSeries.failures -eq 0 -and $toolStats.n -gt 0) { ' OK ' } else { 'FAIL' }), `
            $toolStats.n, $toolStats.median, $toolStats.p95, $toolSeries.failures) `
        -ForegroundColor $(if ($toolSeries.failures -eq 0 -and $toolStats.n -gt 0) { 'Green' } else { 'Red' })
    Write-Host ("        warmup k={0}（不计入统计）first_output 范围 {1}~{2} ms / wall 范围 {3}~{4} ms / failures={5}" -f `
            $toolSeries.warmup.n, $toolSeries.warmup.first_output_ms.min, $toolSeries.warmup.first_output_ms.max, `
            $toolSeries.warmup.wall_ms.min, $toolSeries.warmup.wall_ms.max, $toolSeries.warmup.failures) -ForegroundColor DarkGray
}
$mTool['command'] = "--no-banner grep $toolCallPattern"
$mTool['warmup'] = $(if ($null -ne $toolSeries) { $toolSeries.warmup } else { $null })
$mTool['raw_csv'] = (Join-Path $toolDir 'tool_call.raw.csv')
Write-JsonFile -Path (Join-Path $toolDir 'tool_call_latency.json') -Object $mTool
$metrics['tool_call_latency'] = $mTool

# ---------------------------------------------------------------------------
# 8. 系统吞吐量
# ---------------------------------------------------------------------------
Write-Host "`n=== 5. 系统吞吐量 ===" -ForegroundColor Cyan
$mTps = New-Metric -Id 'throughput' -Unit 'ops/sec' `
    -MeasuredObject "与 #3 同路径：chimera --no-banner grep $toolCallPattern" `
    -SamplePoint '串行连续 n 次调用的 wall time 之和（不含采样器自身开销）' `
    -Method 'ops_per_sec = 成功调用数 / 测量窗口（各次调用 wall time 之和）；n/min/median/p95/max/mean 描述构成该吞吐的单次操作 wall time 分布（ms）' `
    -FailureCriterion '成功调用数 = 0 或测量窗口 = 0 => executed=false'
if ($null -ne $toolSeries -and $toolSeries.success_ops -gt 0 -and $toolSeries.total_wall_s -gt 0) {
    $ops = [Math]::Round($toolSeries.success_ops / $toolSeries.total_wall_s, 4)
    $mTps.executed = $true
    $mTps.n = $toolStats.n; $mTps.min = $toolStats.min; $mTps.median = $toolStats.median
    $mTps.p95 = $toolStats.p95; $mTps.max = $toolStats.max; $mTps.mean = $toolStats.mean
    $mTps.p95_note = $toolStats.p95_note
    $mTps['ops_per_sec'] = $ops
    $mTps['measurement_window_s'] = $toolSeries.total_wall_s
    $mTps['successful_ops'] = $toolSeries.success_ops
    $mTps['requested_ops'] = $toolSeries.requested_n
} else {
    $mTps.failure_reason = '零执行：无成功调用或测量窗口为 0'
    $mTps['ops_per_sec'] = $null
    $mTps['measurement_window_s'] = $null
}
Write-JsonFile -Path (Join-Path $toolDir 'throughput.json') -Object $mTps
$metrics['throughput'] = $mTps

# ---------------------------------------------------------------------------
# 9. CPU 利用率
# ---------------------------------------------------------------------------
Write-Host "`n=== 6. CPU 利用率 ===" -ForegroundColor Cyan
$mCpu = New-Metric -Id 'cpu_utilization' -Unit 'ratio (cpu_time / wall_time)' `
    -MeasuredObject "与 #3 同路径被测进程：chimera --no-banner grep $toolCallPattern" `
    -SamplePoint '进程 TotalProcessorTime（user+kernel）差分 / 同一次调用的 wall time' `
    -Method '每次调用取 TotalProcessorTime / wall_time；多线程进程该比值可 > 1' `
    -FailureCriterion 'CPU 时间不可得或 n=0 => executed=false'
if ($null -ne $toolSeries -and $toolSeries.cpu_ratio.Count -gt 0) {
    $st = Get-Stats -Values $toolSeries.cpu_ratio.ToArray() -Round 4
    $mCpu.executed = $true
    $mCpu.n = $st.n; $mCpu.min = $st.min; $mCpu.median = $st.median
    $mCpu.p95 = $st.p95; $mCpu.max = $st.max; $mCpu.mean = $st.mean; $mCpu.p95_note = $st.p95_note
} else {
    $mCpu.failure_reason = '零执行：未采到任何 CPU 时间样本'
}
Write-JsonFile -Path (Join-Path $toolDir 'cpu.json') -Object $mCpu
$metrics['cpu_utilization'] = $mCpu

# ---------------------------------------------------------------------------
# 10. 内存占用
# ---------------------------------------------------------------------------
Write-Host "`n=== 7. 内存占用 ===" -ForegroundColor Cyan
$mMem = New-Metric -Id 'memory_peak_rss' -Unit 'MB' `
    -MeasuredObject "与 #3 同路径被测进程：chimera --no-banner grep $toolCallPattern" `
    -SamplePoint '进程 PeakWorkingSet64（进程生命周期峰值，采样期内轮询取 max）' `
    -Method '沿用 scripts/measure_rss.ps1 口径：启动即轮询 PeakWorkingSet64 取峰值；进程退出后该值不可读，故轮询间隔 5ms 且启动即采一次' `
    -FailureCriterion '全部样本 peak_rss_bytes = 0（进程退出后不可读 / 未采到）=> executed=false'
if ($null -ne $toolSeries -and $toolSeries.peak_mb.Count -gt 0) {
    $st = Get-Stats -Values $toolSeries.peak_mb.ToArray() -Round 2
    $mMem.executed = $true
    $mMem.n = $st.n; $mMem.min = $st.min; $mMem.median = $st.median
    $mMem.p95 = $st.p95; $mMem.max = $st.max; $mMem.mean = $st.mean; $mMem.p95_note = $st.p95_note
    $mMem['unmeasurable_samples'] = $toolSeries.unmeasurable_rss
} else {
    $mMem.failure_reason = '零执行：全部样本 PeakWorkingSet64 不可读（进程退出后不可读）'
    $mMem['unmeasurable_samples'] = $(if ($null -ne $toolSeries) { $toolSeries.unmeasurable_rss } else { $null })
}
Write-JsonFile -Path (Join-Path $toolDir 'memory.json') -Object $mMem
$metrics['memory_peak_rss'] = $mMem

# ---------------------------------------------------------------------------
# 11. 调度开销（criterion bench）
# ---------------------------------------------------------------------------
Write-Host "`n=== 8. 调度开销 ===" -ForegroundColor Cyan
$mSched = New-Metric -Id 'scheduling_overhead' -Unit 'ms' `
    -MeasuredObject 'repo-wiki 工作流调度器（chain64 / wide64 / mixed48 三形状，零 IO 内存桩 handler）' `
    -SamplePoint 'submit -> 终态快照可见的端到端墙钟（criterion 每次迭代）' `
    -Method ('cargo bench -p repo-wiki --bench workflow_scheduler；读 target/criterion/workflow_scheduler/<shape>/new/sample.json 的 times/iters 还原逐迭代耗时' +
        "（criterion 参数：--warm-up-time $benchWarmup --measurement-time $benchMeasure --sample-size $benchSampleSize）") `
    -FailureCriterion 'bench rc != 0 或未产出任何 criterion 样本 => executed=false'
$mSched['pure_work_separation'] = 'unavailable：bench handler 为零 IO 内存桩且只暴露 submit->终态，纯工作耗时无法从 bench 输出分离；故只报端到端，端到端即调度开销上界（含 1ms 快照轮询粒度）'
$mSched['overhead_estimate'] = 'submit->终态端到端（纯工作理论 ≈ 0，未单独计时）'

$benchDir = Join-Path $outDirAbs 'bench'
New-Item -ItemType Directory -Force -Path $benchDir | Out-Null
$benchLog = Join-Path $benchDir 'bench.log'
$benchArgs = @('bench', '-p', 'repo-wiki', '--bench', 'workflow_scheduler', '--jobs', '2', '--',
    '--warm-up-time', "$benchWarmup", '--measurement-time', "$benchMeasure", '--sample-size', "$benchSampleSize")
$benchRun = Invoke-Native -Name 'bench-workflow_scheduler' -LogFile $benchLog -Exe 'cargo' -Arguments $benchArgs
$benchOk = ($benchRun.exit_code -eq 0)
Add-Step -Name 'bench-workflow_scheduler' -Ok $benchOk -Error $(if ($benchOk) { $null } else { "exit=$($benchRun.exit_code)" }) -DurationS $benchRun.wall_s -Log $benchLog

$criterionSrc = Join-Path $repoRoot 'target/criterion/workflow_scheduler'
$shapeSeries = @()
$pooled = New-Object System.Collections.ArrayList
if (Test-Path $criterionSrc) {
    $criterionDst = Join-Path $benchDir 'criterion-workflow_scheduler'
    if (Test-Path $criterionDst) { Remove-Item $criterionDst -Recurse -Force }
    Copy-Item $criterionSrc $criterionDst -Recurse -Force
}
if ($benchOk -and (Test-Path $criterionSrc)) {
    foreach ($shape in @('chain64', 'wide64', 'mixed48')) {
        $sampleFile = Join-Path $criterionSrc (Join-Path $shape 'new/sample.json')
        if (-not (Test-Path $sampleFile)) { continue }
        try {
            $j = [System.IO.File]::ReadAllText($sampleFile, [System.Text.Encoding]::UTF8) | ConvertFrom-Json
            $iters = @($j.iters)
            $times = @($j.times)
            $perIter = New-Object System.Collections.ArrayList
            for ($i = 0; $i -lt $times.Count; $i++) {
                $it = [double]$iters[$i]
                if ($it -le 0) { continue }
                $ms = ([double]$times[$i] / $it) / 1e6
                [void]$perIter.Add($ms)
                [void]$pooled.Add($ms)
            }
            $st = Get-Stats -Values $perIter.ToArray() -Round 4
            $shapeSeries += [ordered]@{
                shape           = $shape
                samples         = $st.n
                iters_per_sample = $(if ($iters.Count -gt 0) { [double]$iters[0] } else { $null })
                stats_ms        = $st
                raw_sample_file = $sampleFile
            }
        } catch { }
    }
}

# bench 单行采样打印（人工观测，[待校准]）
$singleShot = @()
if (Test-Path $benchLog) {
    foreach ($rawLine in [System.IO.File]::ReadAllLines($benchLog, [System.Text.Encoding]::UTF8)) {
        # cargo 在某些宿主（WSL 互操作等）会给输出加 ANSI 颜色码，必须先剥掉再匹配
        $line = $rawLine -replace "\x1b\[[0-9;]*[A-Za-z]", ""
        if ($line -match 'workflow_scheduler/(\w+):\s*([0-9.]+)(ns|µs|us|ms|s)\s') {
            $val = [double]$Matches[2]
            switch ($Matches[3]) {
                'ns' { $val = $val / 1e6 }
                'µs' { $val = $val / 1e3 }
                'us' { $val = $val / 1e3 }
                'ms' { }
                's' { $val = $val * 1000.0 }
            }
            $singleShot += [ordered]@{ shape = $Matches[1]; submit_to_terminal_ms = [Math]::Round($val, 4) }
        }
    }
}

if ($pooled.Count -gt 0) {
    $st = Get-Stats -Values $pooled.ToArray() -Round 4
    $mSched.executed = $true
    $mSched.n = $st.n; $mSched.min = $st.min; $mSched.median = $st.median
    $mSched.p95 = $st.p95; $mSched.max = $st.max; $mSched.mean = $st.mean; $mSched.p95_note = $st.p95_note
    $mSched['pooling_note'] = '指标级统计为三形状逐迭代耗时的合并样本（n=各形状样本数之和）；形状间不可直接比较，逐形状见 series'
} else {
    $mSched.failure_reason = '零执行：bench 未产出任何 criterion 样本'
}
$mSched['series'] = @($shapeSeries)
$mSched['single_shot_prints'] = @($singleShot)
$mSched['bench_command'] = ('cargo ' + ($benchArgs -join ' '))
Write-JsonFile -Path (Join-Path $benchDir 'scheduling_overhead.json') -Object $mSched
$metrics['scheduling_overhead'] = $mSched
Write-Host ("[ {0} ] bench-workflow_scheduler n_pooled={1} median={2}ms" -f `
        $(if ($mSched.executed) { ' OK ' } else { 'FAIL' }), $mSched.n, $mSched.median) `
    -ForegroundColor $(if ($mSched.executed) { 'Green' } else { 'Red' })

# ---------------------------------------------------------------------------
# 12. 失败率（含 repo-wiki 回归基线）
# ---------------------------------------------------------------------------
Write-Host "`n=== 9. 失败率 ===" -ForegroundColor Cyan
$mFail = New-Metric -Id 'failure_rate' -Unit 'ratio' `
    -MeasuredObject '本次采样过程中全部被测调用（启动延迟 5 系列 + 工具调用系列）' `
    -SamplePoint '逐次调用的退出码 / 进程状态' `
    -Method '失败率 = 失败调用数 / 总调用数；stats 描述逐次调用的失败指示量（0/1），其 mean 即失败率' `
    -FailureCriterion '总调用数 = 0 => executed=false；回归测试 rc != 0 记为步骤失败'
$allFailFlags = New-Object System.Collections.ArrayList
foreach ($f in $startupAllFailFlags) { [void]$allFailFlags.Add($f) }
$totalCalls = $startupTotal
$failedCalls = $startupFailures
if ($null -ne $toolSeries) {
    foreach ($f in $toolSeries.fail_flags) { [void]$allFailFlags.Add($f) }
    $totalCalls += $toolSeries.requested_n
    $failedCalls += $toolSeries.failures
}
if ($totalCalls -gt 0 -and $allFailFlags.Count -gt 0) {
    $st = Get-Stats -Values $allFailFlags.ToArray() -Round 4
    $mFail.executed = $true
    $mFail.n = $st.n; $mFail.min = $st.min; $mFail.median = $st.median
    $mFail.p95 = $st.p95; $mFail.max = $st.max; $mFail.mean = $st.mean; $mFail.p95_note = $st.p95_note
    $mFail['total_calls'] = $totalCalls
    $mFail['failed_calls'] = $failedCalls
    $mFail['failure_rate'] = [Math]::Round([double]$failedCalls / [double]$totalCalls, 6)
} else {
    $mFail.failure_reason = '零执行：没有任何被测调用样本'
    $mFail['total_calls'] = $totalCalls
    $mFail['failed_calls'] = $failedCalls
    $mFail['failure_rate'] = $null
}

$regDir = Join-Path $outDirAbs 'regression'
New-Item -ItemType Directory -Force -Path $regDir | Out-Null
$regLog = Join-Path $regDir 'repo_wiki_test.log'
$regRun = Invoke-Native -Name 'regression-repo-wiki' -LogFile $regLog -Exe 'cargo' `
    -Arguments @('test', '-p', 'repo-wiki', '--no-fail-fast', '--jobs', '2')
$regOk = ($regRun.exit_code -eq 0)
Add-Step -Name 'regression-repo-wiki' -Ok $regOk -Error $(if ($regOk) { $null } else { "exit=$($regRun.exit_code)" }) -DurationS $regRun.wall_s -Log $regLog

$targets = 0
$passed = 0
$failed = 0
$ignored = 0
$resultLines = 0
if (Test-Path $regLog) {
    foreach ($rawLine in [System.IO.File]::ReadAllLines($regLog, [System.Text.Encoding]::UTF8)) {
        $line = $rawLine -replace "\x1b\[[0-9;]*[A-Za-z]", ""
        if ($line -match '^\s*(Running|Doc-tests)\s') { $targets++ }
        if ($line -match 'test result:\s*\w+\.\s*(\d+)\s+passed;\s*(\d+)\s+failed;\s*(\d+)\s+ignored') {
            $resultLines++
            $passed += [int]$Matches[1]
            $failed += [int]$Matches[2]
            $ignored += [int]$Matches[3]
        }
    }
}
$mFail['regression'] = [ordered]@{
    command       = 'cargo test -p repo-wiki --no-fail-fast --jobs 2'
    exit_code     = $regRun.exit_code
    wall_s        = $regRun.wall_s
    targets       = $resultLines
    result_lines  = $resultLines
    running_lines = $targets
    passed        = $passed
    failed        = $failed
    ignored       = $ignored
    log           = $regLog
    executed      = ($resultLines -gt 0)
}
Write-JsonFile -Path (Join-Path $regDir 'failure_rate.json') -Object $mFail
$metrics['failure_rate'] = $mFail
Write-Host ("[ {0} ] failure_rate calls={1} failed={2} regression targets={3} passed={4} failed={5} ignored={6}" -f `
        $(if ($mFail.executed -and $regOk) { ' OK ' } else { 'FAIL' }), $totalCalls, $failedCalls, $targets, $passed, $failed, $ignored) `
    -ForegroundColor $(if ($mFail.executed -and $regOk) { 'Green' } else { 'Red' })

# ---------------------------------------------------------------------------
# 13. 聚合 summary.json + report.md
# ---------------------------------------------------------------------------
Write-Host "`n=== 10. 聚合 ===" -ForegroundColor Cyan

$failedSteps = @($steps | Where-Object { -not $_.ok })
$zeroExec = @()
foreach ($k in $metrics.Keys) {
    $m = $metrics[$k]
    if (-not $m.executed -and -not $m.skipped_by_flag) { $zeroExec += $k }
}
$overallOk = ($failedSteps.Count -eq 0) -and ($zeroExec.Count -eq 0)

$summary = [ordered]@{
    schema_version   = 1
    generated_at     = (Get-Date).ToString('o')
    run_count        = $runCount
    overall_ok       = $overallOk
    mode             = [ordered]@{ quick = [bool]$Quick; skip_build = [bool]$SkipBuild; n_per_series = $nPerSeries }
    metadata         = $metadata
    steps            = @($steps)
    failed_steps     = @($failedSteps | ForEach-Object { $_.name })
    zero_execution   = @($zeroExec)
    metrics          = $metrics
    threshold_policy = [ordered]@{
        status  = '待校准'
        rule    = '全部指标 threshold=null；本脚本绝不写 scripts/perf_thresholds.toml / scripts/gate_manifest.toml'
        plan    = '首跑采集 -> 观察期（连续多轮）-> 按 ADR-252 先例走「量级绊线 + CI 首跑收紧」后另立门禁'
    }
    calibration_note = '无历史基线：本轮为首次采集，所有数值仅作基线登记，不作通过/失败判据'
}
Write-JsonFile -Path (Join-Path $outDirAbs 'summary.json') -Object $summary -Depth 12

$lines = New-Object System.Collections.Generic.List[string]
$lines.Add("# L5 八项核心指标基线 — $(Get-Date -Format 'yyyy-MM-dd HH:mm:ss')")
$lines.Add('')
$lines.Add("- 归档目录：``$outDirAbs``")
$lines.Add("- commit ``$commit`` / branch ``$branch`` / dirty files $dirtyCount / run_count $runCount")
$lines.Add("- rustc ``$($precheck.rustc)`` / cargo ``$($precheck.cargo)``")
$lines.Add("- 磁盘可用 $($precheck.disk_free_gib) GiB（预检阈值 $minFreeGiB GiB）")
$lines.Add("- 被测二进制：``$cliBin``（mtime=$binMtime，bytes=$binSize）")
$lines.Add("- 被测二进制 SHA256：``$binSha``")
$lines.Add("- 被测二进制构建命令：``$binBuildCommand``（profile=$cliBuildProfile，rc=$($binBuildRecord.exit_code)，wall=$($binBuildRecord.wall_s)s，fresh=$($binBuildRecord.artifact_fresh)；不计入 build_time 统计）")
$lines.Add("- 采样前预热：每系列 k=$warmupPerSeries 次，**不计入任何统计**（warmup 原始样本见 ``<series>.warmup.csv``）")
$lines.Add("- 模式：quick=$([bool]$Quick) skip_build=$([bool]$SkipBuild) n_per_series=$nPerSeries")
$lines.Add("- **整体结果：$(if ($overallOk) { 'PASS' } else { 'FAIL' })**")
$lines.Add('')
$lines.Add('## 阈值纪律')
$lines.Add('')
$lines.Add('- 全部 8 项指标 `threshold = null`、`threshold_status = 待校准`。')
$lines.Add('- 无历史基线：本轮为首次采集，数值仅作基线登记，**不作通过/失败判据**。')
$lines.Add('- 校准方案：首跑采集 → 观察期（连续多轮）→ 按 ADR-252 先例走「量级绊线 + CI 首跑收紧」，之后另立门禁。')
$lines.Add('- 本脚本**绝不**写 `scripts/perf_thresholds.toml` / `scripts/gate_manifest.toml`（那会把待校准值变成硬门）。')
$lines.Add('')
$lines.Add('## 八项指标')
$lines.Add('')
foreach ($k in $metrics.Keys) {
    $m = $metrics[$k]
    $lines.Add("### $k")
    $lines.Add('')
    $lines.Add("- 被测对象：$($m.measured_object)")
    $lines.Add("- 采样点位置：$($m.sample_point)")
    $lines.Add("- 采样方法：$($m.method)")
    $lines.Add("- 单位：$($m.unit)")
    $lines.Add("- 失败判据：$($m.failure_criterion)")
    $lines.Add("- executed：$($m.executed)$(if ($m.skipped_by_flag) { '（显式跳过）' } else { '' })")
    if ($m.failure_reason) { $lines.Add("- 失败原因：$($m.failure_reason)") }
    $lines.Add("- 实测：n=$($m.n) min=$($m.min) median=$($m.median) p95=$($m.p95) max=$($m.max) mean=$($m.mean)")
    if ($m.p95_note) { $lines.Add("- p95 说明：$($m.p95_note)") }
    $lines.Add("- 阈值：null（$($m.threshold_status)）")
    $lines.Add('')
}
$lines.Add('## 步骤状态')
$lines.Add('')
$lines.Add('| step | ok | duration s | error |')
$lines.Add('|---|---|---:|---|')
foreach ($s in $steps) { $lines.Add("| $($s.name) | $($s.ok) | $($s.duration_s) | $($s.error) |") }
$lines.Add('')
if ($zeroExec.Count -gt 0) {
    $lines.Add('## 零执行指标（不得记为通过）')
    $lines.Add('')
    foreach ($z in $zeroExec) { $lines.Add("- $z") }
    $lines.Add('')
}
$lines.Add("原始数据：``$outDirAbs``")
Write-TextFile -Path (Join-Path $outDirAbs 'report.md') -Content ($lines -join "`n")

Write-Host "`n产物目录: $outDirAbs" -ForegroundColor Cyan
if (-not $overallOk) {
    Write-Host ("RESULT: FAIL（failed_steps={0} zero_execution={1}；已保留全部已产出数据）" -f `
            ($failedSteps.Count), ($zeroExec -join ',')) -ForegroundColor Red
    exit 1
}
Write-Host 'RESULT: PASS（8 项指标全部 executed=true 且全部步骤 rc=0；阈值全部待校准）' -ForegroundColor Green
exit 0
