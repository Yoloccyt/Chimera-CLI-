# run_l5_hnsw_scale.ps1 - L5 HNSW 重建规模证据一键复跑（基准 / RSS / 不变式 / 归档）
#
# 用途：复现 ADR-358/359 与 docs/reports/l5-followup-progress.md W-V4/W-V5 的规模数据。
# 设计原则：
#   1. 任一步失败 => 整体非零退出，但已产出数据全部保留（不删 tmp 归档）；
#   2. 基准 / RSS / 不变式**串行**执行（criterion median 与 PeakWorkingSet64 会被并发负载污染）；
#   3. 1M 档已按内存算术否决（见测试与 bench 文件头），本脚本不提供 1M 入口；
#   4. 50K/100K 档需显式 -Full；内存预检不足时显式 SKIP 并写入 summary，不记为 PASS。
#
# 用法：
#   pwsh scripts/run_l5_hnsw_scale.ps1                 # 1K~20K 基准 + 10K RSS + 10K 不变式
#   pwsh scripts/run_l5_hnsw_scale.ps1 -Full           # 追加 50K/100K 基准与 RSS、50K 不变式
#   pwsh scripts/run_l5_hnsw_scale.ps1 -SkipInvariants # 只跑基准与 RSS
#   pwsh scripts/run_l5_hnsw_scale.ps1 -SkipRss        # 只跑基准与不变式
#   pwsh scripts/run_l5_hnsw_scale.ps1 -RssRuns 1      # 调试用：每档只采样 1 次
#
# 产物：tmp/l5-hnsw-scale-<yyyyMMdd-HHmmss>/
#   metadata.json / benchmark.log / rss_*.json / invariants_*.log /
#   criterion/（target/criterion/hnsw_rebuild_scale 快照）/ summary.json / report.md

[CmdletBinding()]
param(
    [switch]$Full,
    [switch]$Include100K,
    [switch]$SkipBench,
    [switch]$SkipRss,
    [switch]$SkipInvariants,
    [int]$RssRuns = 3,
    [int]$AvailableMemMiB = 0,
    [string]$OutRoot = "tmp",
    # 传给规模测试的单用例筛选（如 recall_quality）；留空跑全部六条。
    [ValidateSet("", "single_flight", "write_during_build", "deadline_cancelled",
        "storm_degrade", "storm_fail_closed", "recall_quality")]
    [string]$ScaleCase = "",
    # 仅用于脚本自身端到端自检：覆盖 RSS 档位（逗号分隔），不影响基准档位。
    [string]$RssTiersOverride = ""
)

$ErrorActionPreference = "Stop"
$repoRoot = (Resolve-Path (Join-Path $PSScriptRoot "..")).Path
Set-Location $repoRoot

# ---- 工具链环境（与 AGENTS.md 附录 B 一致；不覆盖调用方已设置的 CARGO_HOME）----
if (-not $env:CARGO_HOME) { $env:CARGO_HOME = Join-Path $repoRoot ".toolchain/cargo" }
if (-not $env:RUSTUP_HOME) { $env:RUSTUP_HOME = Join-Path $repoRoot ".toolchain/rustup" }
$env:TMP = Join-Path $repoRoot "tmp"
$env:TEMP = $env:TMP
$env:RUST_MIN_STACK = "33554432"
$env:CARGO_INCREMENTAL = "0"
$env:CARGO_PROFILE_DEV_DEBUG = "0"
$env:PATH = "$(Join-Path $env:CARGO_HOME 'bin');D:\msys64\mingw64\bin;$env:PATH"
if ($AvailableMemMiB -gt 0) { $env:CHIMERA_TEST_AVAILABLE_MEM_MIB = "$AvailableMemMiB" }

$stamp = Get-Date -Format "yyyyMMdd-HHmmss"
$outDir = Join-Path $OutRoot "l5-hnsw-scale-$stamp"
New-Item -ItemType Directory -Force -Path $outDir | Out-Null

$steps = New-Object System.Collections.ArrayList
$failed = $false

function Write-Step([string]$message) {
    Write-Host "`n=== $message ===" -ForegroundColor Cyan
}

function Invoke-Step {
    param(
        [string]$Name,
        [scriptblock]$Action,
        [string]$LogFile
    )
    $started = Get-Date
    $ok = $false
    $errorText = ""
    try {
        & $Action 2>&1 | Tee-Object -FilePath $LogFile | Out-Host
        $ok = ($LASTEXITCODE -eq 0)
        if (-not $ok) { $errorText = "exit=$LASTEXITCODE" }
    } catch {
        $errorText = $_.Exception.Message
    }
    $record = [ordered]@{
        name       = $Name
        ok         = $ok
        started_at = $started.ToString("o")
        duration_s = [Math]::Round(((Get-Date) - $started).TotalSeconds, 3)
        log        = (Resolve-Path $LogFile -ErrorAction SilentlyContinue).Path
        error      = $errorText
    }
    [void]$steps.Add($record)
    if (-not $ok) {
        $script:failed = $true
        Write-Host "[FAIL] $Name : $errorText（继续执行后续独立步骤，保留已产出数据）" -ForegroundColor Red
    } else {
        Write-Host "[ OK ] $Name ($($record.duration_s)s)" -ForegroundColor Green
    }
}

# ---- 0. 预检与元数据 -------------------------------------------------------
Write-Step "0. 环境预检与元数据"
$drive = Get-PSDrive D -ErrorAction SilentlyContinue
$freeGiB = if ($drive) { [Math]::Round($drive.Free / 1GB, 2) } else { $null }
$os = Get-CimInstance Win32_OperatingSystem
$totalRamGiB = [Math]::Round($os.TotalVisibleMemorySize / 1MB, 2)
$freeRamGiB = [Math]::Round($os.FreePhysicalMemory / 1MB, 2)
$commit = (git rev-parse HEAD).Trim()
$branch = (git rev-parse --abbrev-ref HEAD).Trim()
$dirty = @(git status --porcelain)
$rustc = (rustc --version) 2>&1
$cargo = (cargo --version) 2>&1

$metadata = [ordered]@{
    commit            = $commit
    branch            = $branch
    dirty_files       = $dirty.Count
    dirty_sample      = @($dirty | Select-Object -First 30)
    cpu_logical       = [Environment]::ProcessorCount
    ram_total_gib     = $totalRamGiB
    ram_free_gib      = $freeRamGiB
    disk_free_gib     = $freeGiB
    rustc             = "$rustc"
    cargo             = "$cargo"
    profile           = "test (unoptimized, debug=0) for RSS/invariants; criterion bench profile for timings"
    benchmark_command = "cargo bench -p repo-wiki --bench hnsw_rebuild_scale"
    full              = [bool]$Full
    rss_runs          = $RssRuns
    started_at        = (Get-Date).ToString("o")
}
$metadata | ConvertTo-Json -Depth 5 | Set-Content (Join-Path $outDir "metadata.json") -Encoding UTF8
Write-Host ("commit={0} dirty={1} RAM free={2}/{3} GiB disk free={4} GiB" -f `
        $commit.Substring(0, 8), $dirty.Count, $freeRamGiB, $totalRamGiB, $freeGiB)

if ($freeGiB -ne $null -and $freeGiB -lt 8) {
    Write-Warning "D 盘剩余 < 8 GiB：bench/编译可能因磁盘耗尽产生零执行假绿；脚本继续但结果须复核。"
}

# ---- 1. 编译（构建与运行解耦，ADR-225 D-2-2）-------------------------------
if (-not $SkipRss -or -not $SkipInvariants) {
    Invoke-Step -Name "build-test-binaries" -LogFile (Join-Path $outDir "build-tests.log") -Action {
        cargo test -p repo-wiki --test hnsw_rebuild_rss_probe --test hnsw_rebuild_scale --no-run --jobs 2
    }
    if ($failed) {
        Write-Host "编译失败：跳过依赖二进制的 RSS/不变式步骤。" -ForegroundColor Yellow
        $SkipRss = $true
        $SkipInvariants = $true
    }
}

# ---- 2. criterion 基准（串行，禁止与 RSS/不变式并行）-----------------------
if (-not $SkipBench) {
    Invoke-Step -Name "criterion-bench" -LogFile (Join-Path $outDir "benchmark.log") -Action {
        $env:CHIMERA_HNSW_REBUILD_BENCH_FULL = if ($Full) { "1" } else { "0" }
        cargo bench -p repo-wiki --bench hnsw_rebuild_scale --jobs 2
    }
    $criterionSrc = Join-Path $repoRoot "target/criterion/hnsw_rebuild_scale"
    if (Test-Path $criterionSrc) {
        $criterionDst = Join-Path $outDir "criterion"
        Copy-Item $criterionSrc $criterionDst -Recurse -Force
        Write-Host "criterion estimates 已归档 -> $criterionDst"
    }
}

# ---- 3. 峰值 RSS（逐档独立进程 × RssRuns）----------------------------------
if (-not $SkipRss) {
    $probeExe = Get-ChildItem (Join-Path $repoRoot "target/debug/deps") `
        -Filter "hnsw_rebuild_rss_probe-*.exe" -ErrorAction SilentlyContinue |
        Sort-Object LastWriteTime -Descending | Select-Object -First 1
    if (-not $probeExe) {
        Write-Host "[FAIL] 找不到 hnsw_rebuild_rss_probe 可执行文件" -ForegroundColor Red
        $failed = $true
        [void]$steps.Add([ordered]@{ name = "rss"; ok = $false; error = "probe exe missing" })
    } else {
        $rssTiers = @(10000)
        if ($Full) { $rssTiers += @(50000) }
        if ($Include100K) { $rssTiers += @(100000) }
        if ($RssTiersOverride) {
            $rssTiers = @($RssTiersOverride.Split(',') | ForEach-Object { [int]$_.Trim() })
        }
        foreach ($n in $rssTiers) {
            for ($run = 1; $run -le $RssRuns; $run++) {
                # 注意：不可命名为 $name —— Invoke-Step 的参数 $Name 在 PowerShell
                # 大小写不敏感的作用域里会遮蔽它（实测把采样名变成 rss-rss_...）。
                $rssName = "hnsw_s${n}_r${run}"
                $rssOut = Join-Path $outDir "rss"
                New-Item -ItemType Directory -Force -Path $rssOut | Out-Null
                Invoke-Step -Name "rss-$rssName" -LogFile (Join-Path $outDir "rss_$rssName.log") -Action {
                    $env:CHIMERA_L5_RSS_N = "$n"
                    # measure_rss.ps1 固定写 tmp/rss_<Name>.json；先在 tmp 生成再移动归档。
                    & pwsh -NoProfile -File scripts/measure_rss.ps1 -Name $rssName `
                        -Executable $probeExe.FullName `
                        -Arguments '--ignored --exact rebuild_rss_probe --nocapture --test-threads=1' `
                        -TimeoutSec 7200
                    $generated = Join-Path $repoRoot "tmp/rss_$rssName.json"
                    if (-not (Test-Path $generated)) {
                        throw "measure_rss.ps1 未产出 $generated"
                    }
                    $rssJson = Get-Content $generated -Raw | ConvertFrom-Json
                    # measure_rss.ps1 只记录子进程 exit_code，不传播其退出码；
                    # 必须在此显式判定，否则探针 panic/超时会被记成 [OK]（假绿）。
                    if ($rssJson.status -ne "exited" -or $rssJson.exit_code -ne 0) {
                        throw "探针失败：status=$($rssJson.status) exit=$($rssJson.exit_code)"
                    }
                    Move-Item $generated (Join-Path $rssOut "rss_$rssName.json") -Force
                }
            }
        }
    }
}

# ---- 4. 不变式规模档（默认仅 10K；-Full 追加 50K）--------------------------
if (-not $SkipInvariants) {
    $tiers = @("10k")
    if ($Full) { $tiers += @("50k") }
    if ($Include100K) { $tiers += @("100k") }
    foreach ($tier in $tiers) {
        Invoke-Step -Name "invariants-$tier" -LogFile (Join-Path $outDir "invariants_$tier.log") -Action {
            $env:CHIMERA_L5_SCALE_CASE = $ScaleCase
            cargo test -p repo-wiki --test hnsw_rebuild_scale --jobs 2 -- `
                --ignored --nocapture --test-threads=1 --exact "rebuild_scale_${tier}_all_invariants"
        }
    }
    if (-not $Include100K) {
        Write-Host "[SKIP] 100K 不变式默认不跑：需 >=4 GiB 可用内存且整档约 2 小时；" -ForegroundColor Yellow
        Write-Host "       显式开启：-Include100K -AvailableMemMiB 4096（或更高）"
    }
}

# ---- 5. 聚合 summary + 人读报告 -------------------------------------------
Write-Step "5. 聚合 summary"
$rssRecords = @()
Get-ChildItem (Join-Path $outDir "rss") -Filter "rss_*.json" -ErrorAction SilentlyContinue | ForEach-Object {
    $j = Get-Content $_.FullName -Raw | ConvertFrom-Json
    $rssRecords += [ordered]@{
        tier       = ([regex]::Match($j.name, '_s(\d+)_')).Groups[1].Value
        run        = ([regex]::Match($j.name, '_r(\d+)$')).Groups[1].Value
        peak_rss_mb = $j.peak_rss_mb
        duration_s = $j.duration_s
        exit_code  = $j.exit_code
        status     = $j.status
    }
}

$benchRecords = @()
Get-ChildItem (Join-Path $outDir "criterion") -Recurse -Filter "estimates.json" -ErrorAction SilentlyContinue | ForEach-Object {
    $j = Get-Content $_.FullName -Raw | ConvertFrom-Json
    $tier = $_.Directory.Parent.Name
    if ($tier -match '^\d+$') {
        $benchRecords += [ordered]@{
            tier       = [int]$tier
            median_ms  = [Math]::Round($j.median.point_estimate / 1e6, 1)
            ci_low_ms  = [Math]::Round($j.median.confidence_interval.lower_bound / 1e6, 1)
            ci_high_ms = [Math]::Round($j.median.confidence_interval.upper_bound / 1e6, 1)
        }
    }
}
$benchRecords = @($benchRecords | Sort-Object tier -Unique)

$skipped = New-Object System.Collections.Generic.List[string]
$skipped.Add("1M: 算术否决（峰值估算 9.12 GB，x2.0 安全系数 18.25 GB > 本机总内存；见文件头）")
if (-not $Full) {
    $skipped.Add("50K/100K benchmark+RSS: 需 -Full")
    $skipped.Add("50K invariants: 需 -Full")
}
$skipped.Add("100K invariants: 仅手动，需 >=8 GiB 独占机器")

$summary = [ordered]@{
    schema_version = 1
    metadata       = $metadata
    steps          = @($steps)
    benchmark      = $benchRecords
    rss            = $rssRecords
    skipped        = @($skipped)
    generated_at   = (Get-Date).ToString("o")
}
$summary | ConvertTo-Json -Depth 8 | Set-Content (Join-Path $outDir "summary.json") -Encoding UTF8

$lines = New-Object System.Collections.Generic.List[string]
$lines.Add("# L5 HNSW 重建规模证据 — $stamp")
$lines.Add("")
$lines.Add("- commit: ``$commit``；dirty files: $($dirty.Count)")
$lines.Add("- RAM: free $freeRamGiB / total $totalRamGiB GiB；D: free $freeGiB GiB")
$lines.Add("- rustc: $rustc")
$lines.Add("")
$lines.Add("## 基准（criterion median，ms）")
$lines.Add("")
$lines.Add("| n | median ms | CI low | CI high |")
$lines.Add("|---:|---:|---:|---:|")
foreach ($b in $benchRecords) {
    $lines.Add("| $($b.tier) | $($b.median_ms) | $($b.ci_low_ms) | $($b.ci_high_ms) |")
}
$lines.Add("")
$lines.Add("## 峰值 RSS（MB，每档 $RssRuns 次独立进程）")
$lines.Add("")
$lines.Add("| n | run | peak RSS MB | duration s | exit |")
$lines.Add("|---:|---:|---:|---:|---:|")
foreach ($r in $rssRecords) {
    $lines.Add("| $($r.tier) | $($r.run) | $($r.peak_rss_mb) | $($r.duration_s) | $($r.exit_code) |")
}
$lines.Add("")
$lines.Add("## 步骤状态")
$lines.Add("")
$lines.Add("| step | ok | duration s | error |")
$lines.Add("|---|---|---:|---|")
foreach ($s in $steps) {
    $lines.Add("| $($s.name) | $($s.ok) | $($s.duration_s) | $($s.error) |")
}
$lines.Add("")
$lines.Add("## 显式跳过（不得记为通过）")
foreach ($s in $summary.skipped) { if ($s) { $lines.Add("- $s") } }
$lines.Add("")
$lines.Add("原始数据：``$outDir``")
$lines | Set-Content (Join-Path $outDir "report.md") -Encoding UTF8

Write-Host "`n产物目录: $outDir" -ForegroundColor Cyan
if ($failed) {
    Write-Host "RESULT: FAIL（已保留数据；按上方 [FAIL] 步骤排查）" -ForegroundColor Red
    exit 1
}
Write-Host "RESULT: PASS（所有已执行步骤 rc=0；跳过项见 report.md）" -ForegroundColor Green
exit 0
