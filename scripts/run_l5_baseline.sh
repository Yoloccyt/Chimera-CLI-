#!/usr/bin/env bash
# run_l5_baseline.sh - L5 八项核心指标基线采集（W-V7 / SubTask 8.2，bash 孪生）
#
# 与 scripts/run_l5_baseline.ps1 语义等价：同样的参数、同样的硬前置、同样的步骤顺序、
# 同样的 summary.json / report.md 口径。两版差异只在采样后端：
#   - powershell 后端（Windows/MSYS2 无 GNU time 时自动选用）：生成 _sampler.ps1，
#     采样算法与 .ps1 版逐字同款（System.Diagnostics.Process + 双流 ReadAsync +
#     PeakWorkingSet64 轮询）；
#   - bash 后端（Linux/CI，/usr/bin/time -v 可用时自动选用）：FIFO 阻塞读记录首字节，
#     GNU time 提供 peak RSS 与 user+sys CPU；无 GNU time 时 RSS/CPU 采不到 =>
#     对应指标 executed=false + 整体非零退出（不伪造数值）。
#
# 测量有效性（W-V8 Phase 2 修正，两项；与 .ps1 版同口径）：
#   1. 被测二进制**显式、确定性构建**：采样前执行
#      `cargo build -p chimera-cli --bin chimera --profile test --jobs 2 --message-format=json`，
#      构建前先删除被测路径（保证 cargo uplift 一定发生，杜绝「上一次测试运行的副作用产物」）。
#      构建命令 / profile / 产物路径 / 字节数 / SHA256 / mtime 写入 metadata.json 与
#      build/cli_binary_build.json；该构建**不计入 build_time 统计**（build_time 口径不变）。
#   2. **采样前预热**：每个系列先跑 k 次预热（本脚本 k=5），预热样本**不计入任何统计**、
#      不写入主 CSV（另存 <series>.warmup.csv），脚本输出显式打印预热次数与预热读数范围。
#      预热不改变 primary_series / n / p95 口径。
#
# 硬纪律（不得放宽）：
#   1. 硬前置：工具链 + 磁盘可用量 >= 阈值（默认 40 GiB）+ workspace 根；任一不过 =>
#      立即非零退出，且不产出 summary.json / report.md。
#   2. 零执行防护：n=0 => executed=false + failure_reason + 整体非零退出。
#   3. p95：n < 20 时置 null 并写明原因；禁止用 max 冒充。
#   4. 阈值一律待校准：threshold=null + threshold_status="待校准"；绝不写
#      scripts/perf_thresholds.toml / scripts/gate_manifest.toml。
#   5. 可重入：按日期分目录；同日重跑覆盖本目录并在 summary.json 记 run_count。
#
# 用法：
#   bash scripts/run_l5_baseline.sh --help
#   bash scripts/run_l5_baseline.sh --quick --out-dir tmp/l5-baseline-2026-12-11
#   bash scripts/run_l5_baseline.sh --skip-build
#
# 环境变量：
#   L5_MIN_FREE_GIB  磁盘预检阈值（GiB），默认 40
#   L5_CLI_BIN       被测 CLI 二进制路径
#   L5_SAMPLER       auto | powershell | bash（默认 auto）
#
# 退出码：0 全绿 / 1 有步骤失败或零执行 / 2 硬前置拒绝

set -uo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$REPO_ROOT" || exit 2

QUICK=0
SKIP_BUILD=0
HELP=0
OUT_DIR=""
for arg in "$@"; do
    case "$arg" in
        --quick) QUICK=1 ;;
        --skip-build) SKIP_BUILD=1 ;;
        --help|-h) HELP=1 ;;
        --out-dir) OUT_DIR_NEXT=1 ;;
        --out-dir=*) OUT_DIR="${arg#*=}" ;;
        *)
            if [ "${OUT_DIR_NEXT:-0}" -eq 1 ]; then
                OUT_DIR="$arg"; OUT_DIR_NEXT=0
            else
                echo "unknown argument: $arg" >&2
                exit 2
            fi
            ;;
    esac
done

if [ "$HELP" -eq 1 ]; then
    cat <<'USAGE'
run_l5_baseline.sh - L5 八项核心指标基线采集（W-V7 / SubTask 8.2）

参数：
  --out-dir <path>  产物目录（缺省 tmp/l5-baseline-<YYYY-MM-DD>）
  --quick           自检小档：每系列 n=100；build_time 只跑 cargo check ×2；bench 用短测量窗口
                    （被测二进制的确定性构建独立于 build_time 统计，quick / 非 quick 均执行）
  --skip-build      跳过构建步骤，复用既有产物（build_time 记 executed=false + skipped_by_flag；
                    被测二进制确定性构建同样跳过，但二进制身份仍记录）
  --help            显示本帮助

环境变量：
  L5_MIN_FREE_GIB   磁盘预检阈值（GiB），默认 40
  L5_CLI_BIN        被测 CLI 二进制路径（覆盖时不做确定性构建覆写）
  L5_SAMPLER        auto | powershell | bash（默认 auto）

步骤顺序：
  元数据 -> 构建时间 -> 被测二进制确定性构建 -> 启动延迟（含预热）-> 工具调用延迟（含预热）
  -> 吞吐 -> CPU -> 内存 -> 调度开销 -> 失败率 -> 聚合 summary.json + report.md

退出码：0 全绿 / 1 有步骤失败或零执行 / 2 硬前置拒绝（不产出成功报告）
USAGE
    exit 0
fi

# ---- 环境 -------------------------------------------------------------------
# 路径规范化：父进程可能是 Windows（CARGO_HOME 形如 D:\...），而本脚本可能跑在
# WSL / MSYS 的 POSIX 视图下；采样器还要把 POSIX 路径转回 Windows 形式喂给 powershell。
posix_path() {
    local p="$1"
    case "$p" in
        [A-Za-z]:*|*\\*)
            if command -v wslpath >/dev/null 2>&1; then wslpath -u "$p" 2>/dev/null || printf '%s' "$p"
            elif command -v cygpath >/dev/null 2>&1; then cygpath -u "$p" 2>/dev/null || printf '%s' "$p"
            else printf '%s' "$p"; fi ;;
        *) printf '%s' "$p" ;;
    esac
}
win_path() {
    local p="$1"
    if command -v cygpath >/dev/null 2>&1; then cygpath -w "$p" 2>/dev/null || printf '%s' "$p"
    elif command -v wslpath >/dev/null 2>&1; then wslpath -w "$p" 2>/dev/null || printf '%s' "$p"
    else printf '%s' "$p"; fi
}

CARGO_HOME_POSIX="$(posix_path "${CARGO_HOME:-$REPO_ROOT/.toolchain/cargo}")"
RUSTUP_HOME_POSIX="$(posix_path "${RUSTUP_HOME:-$REPO_ROOT/.toolchain/rustup}")"
export PATH="$CARGO_HOME_POSIX/bin:$PATH"
export RUST_MIN_STACK="${RUST_MIN_STACK:-33554432}"
export CARGO_INCREMENTAL=0
mkdir -p "$REPO_ROOT/tmp" 2>/dev/null || true

if command -v cargo >/dev/null 2>&1; then CARGO_BIN="cargo"
elif [ -x "$CARGO_HOME_POSIX/bin/cargo.exe" ]; then CARGO_BIN="$CARGO_HOME_POSIX/bin/cargo.exe"
elif [ -x "$CARGO_HOME_POSIX/bin/cargo" ]; then CARGO_BIN="$CARGO_HOME_POSIX/bin/cargo"
else CARGO_BIN=""; fi
if command -v rustc >/dev/null 2>&1; then RUSTC_BIN="rustc"
elif [ -x "$CARGO_HOME_POSIX/bin/rustc.exe" ]; then RUSTC_BIN="$CARGO_HOME_POSIX/bin/rustc.exe"
elif [ -x "$CARGO_HOME_POSIX/bin/rustc" ]; then RUSTC_BIN="$CARGO_HOME_POSIX/bin/rustc"
else RUSTC_BIN=""; fi

# 子进程若是 Windows 二进制，env 里的路径必须是 Windows 形式（POSIX 形式它读不懂）
case "$CARGO_BIN" in
    *.exe)
        export CARGO_HOME="$(win_path "$CARGO_HOME_POSIX")"
        export RUSTUP_HOME="$(win_path "$RUSTUP_HOME_POSIX")"
        export TMP="$(win_path "$REPO_ROOT/tmp")"
        export TEMP="$TMP"
        ;;
    *)
        export CARGO_HOME="$CARGO_HOME_POSIX"
        export RUSTUP_HOME="$RUSTUP_HOME_POSIX"
        export TMP="$REPO_ROOT/tmp"
        export TEMP="$TMP"
        ;;
esac

if [ "$QUICK" -eq 1 ]; then N_PER_SERIES=100; BENCH_WARMUP=1; BENCH_MEASURE=2
else N_PER_SERIES=300; BENCH_WARMUP=3; BENCH_MEASURE=5; fi
BENCH_SAMPLE_SIZE=100

# 测量有效性参数（W-V8 Phase 2）
# - 每个系列采样前的预热次数：预热样本不计入任何统计，不写主 CSV。
WARMUP_PER_SERIES=5
# - 被测二进制的确定性构建口径：固定 --profile test，与历史被测二进制同 profile
#   （.cargo/config.toml [profile.test] = opt-level 0 / codegen-units 16 / debug 0），
#   保证读数可与历史基线对拍；改 profile 会让读数口径跳变。
CLI_BUILD_PROFILE="test"
CLI_BUILD_PACKAGE="chimera-cli"
CLI_BUILD_BIN="chimera"
CLI_BIN_IS_DEFAULT=1
if [ -n "${L5_CLI_BIN:-}" ]; then CLI_BIN_IS_DEFAULT=0; fi

MIN_FREE_GIB="${L5_MIN_FREE_GIB:-40}"
if ! printf '%s' "$MIN_FREE_GIB" | grep -Eq '^[0-9]+(\.[0-9]+)?$'; then
    echo "[FAIL] L5_MIN_FREE_GIB 不是数字: $MIN_FREE_GIB" >&2
    exit 2
fi

if [ -n "${L5_CLI_BIN:-}" ]; then
    CLI_BIN="$L5_CLI_BIN"
elif [ -x "$REPO_ROOT/target/debug/chimera.exe" ]; then
    CLI_BIN="$REPO_ROOT/target/debug/chimera.exe"
else
    CLI_BIN="$REPO_ROOT/target/debug/chimera"
fi
TOOL_CALL_PATTERN="event"
TOOL_CALL_ARGS="--no-banner grep $TOOL_CALL_PATTERN"

TODAY="$(date +%Y-%m-%d)"
if [ -z "$OUT_DIR" ]; then OUT_DIR="tmp/l5-baseline-$TODAY"; fi
if [[ "$OUT_DIR" = /* ]] || [[ "$OUT_DIR" =~ ^[A-Za-z]: ]]; then
    OUT_ABS="$OUT_DIR"
else
    OUT_ABS="$REPO_ROOT/$OUT_DIR"
fi

STEPS_TSV="$OUT_ABS/steps.tsv"

log_step() { printf '\n=== %s ===\n' "$1"; }

record_step() {
    # name ok duration_s error
    printf '%s\t%s\t%s\t%s\n' "$1" "$2" "$3" "${4:-}" >> "$STEPS_TSV"
}

# ---- 采样后端选择 -----------------------------------------------------------
GNU_TIME_OK=0
if [ -x /usr/bin/time ] && /usr/bin/time -v true >/dev/null 2>&1; then GNU_TIME_OK=1; fi
PS_SHELL=""
if command -v pwsh >/dev/null 2>&1; then PS_SHELL="pwsh"
elif command -v powershell >/dev/null 2>&1; then PS_SHELL="powershell"
else
    for cand in \
        "/mnt/c/Windows/System32/WindowsPowerShell/v1.0/powershell.exe" \
        "/c/Windows/System32/WindowsPowerShell/v1.0/powershell.exe" \
        "/mnt/c/Program Files/PowerShell/7/pwsh.exe" \
        "/c/Program Files/PowerShell/7/pwsh.exe"; do
        if [ -x "$cand" ]; then PS_SHELL="$cand"; break; fi
    done
fi

SAMPLER="${L5_SAMPLER:-auto}"
if [ "$SAMPLER" = "auto" ]; then
    if [ "$GNU_TIME_OK" -eq 1 ]; then SAMPLER="bash"; elif [ -n "$PS_SHELL" ]; then SAMPLER="powershell"; else SAMPLER="none"; fi
fi
if [ "$SAMPLER" != "bash" ] && [ "$SAMPLER" != "powershell" ]; then
    echo "[FAIL] 无可用采样后端（L5_SAMPLER=$SAMPLER；需要 /usr/bin/time -v 或 powershell/pwsh）" >&2
    exit 2
fi
if [ "$SAMPLER" = "powershell" ] && [ -z "$PS_SHELL" ]; then
    echo "[FAIL] L5_SAMPLER=powershell 但找不到 powershell/pwsh" >&2
    exit 2
fi

# ---- 0. 硬前置 --------------------------------------------------------------
log_step "0. 硬前置检查"
PRE_FAIL=0
PRE_FAILURES=""
add_pre_failure() { PRE_FAILURES="${PRE_FAILURES}$1
"; PRE_FAIL=1; }

if [ -f "$REPO_ROOT/Cargo.toml" ] && grep -q '^\[workspace\]' "$REPO_ROOT/Cargo.toml"; then
    WORKSPACE_OK=true
else
    WORKSPACE_OK=false
    add_pre_failure "当前目录不是 workspace 根（缺根 Cargo.toml 或无 [workspace] 段）"
fi

RUSTC_VER="$([ -n "$RUSTC_BIN" ] && "$RUSTC_BIN" --version 2>&1 || true)"
CARGO_VER="$([ -n "$CARGO_BIN" ] && "$CARGO_BIN" --version 2>&1 || true)"
if printf '%s' "$RUSTC_VER" | grep -q '^rustc ' && printf '%s' "$CARGO_VER" | grep -q '^cargo '; then
    TOOLCHAIN_OK=true
else
    TOOLCHAIN_OK=false
    add_pre_failure "工具链不可用：rustc=[$RUSTC_VER] cargo=[$CARGO_VER]"
fi

DISK_FREE_KIB="$(df -Pk "$REPO_ROOT" 2>/dev/null | awk 'NR==2 {print $4}')"
if [ -z "$DISK_FREE_KIB" ]; then
    DISK_FREE_GIB="null"
    DISK_OK=false
    add_pre_failure "无法读取磁盘可用量（df -Pk 失败）"
else
    DISK_FREE_GIB="$(awk -v k="$DISK_FREE_KIB" 'BEGIN { printf "%.2f", k/1048576 }')"
    if awk -v f="$DISK_FREE_GIB" -v m="$MIN_FREE_GIB" 'BEGIN { exit !(f+0 >= m+0) }'; then
        DISK_OK=true
    else
        DISK_OK=false
        add_pre_failure "磁盘可用量不足：${DISK_FREE_GIB} GiB < 阈值 ${MIN_FREE_GIB} GiB。清理指引：先跑 scripts/cleanup_disk_space.ps1 -Diagnose，再按需 SafeClean / ProjectClean（target/ 受保护清单管辖，需人工确认）"
    fi
fi

if mkdir -p "$OUT_ABS" 2>/dev/null && : > "$OUT_ABS/.write-probe" 2>/dev/null; then
    rm -f "$OUT_ABS/.write-probe"
else
    add_pre_failure "产物目录不可写：$OUT_DIR"
fi

if [ "$PRE_FAIL" -ne 0 ]; then
    echo "[FAIL] 硬前置未通过，拒绝执行（不产出 summary.json / report.md）：" >&2
    printf '%s' "$PRE_FAILURES" | while IFS= read -r line; do [ -n "$line" ] && echo "  - $line" >&2; done
    {
        echo "{"
        echo "  \"checked_at\": \"$(date -Iseconds)\","
        echo "  \"repo_root\": \"$REPO_ROOT\","
        echo "  \"out_dir\": \"$OUT_DIR\","
        echo "  \"min_free_gib\": $MIN_FREE_GIB,"
        echo "  \"toolchain_ok\": $TOOLCHAIN_OK,"
        echo "  \"disk_ok\": $DISK_OK,"
        echo "  \"workspace_ok\": $WORKSPACE_OK,"
        echo "  \"disk_free_gib\": $DISK_FREE_GIB,"
        echo "  \"rustc\": \"$(printf '%s' "$RUSTC_VER" | sed 's/"/\\"/g')\","
        echo "  \"cargo\": \"$(printf '%s' "$CARGO_VER" | sed 's/"/\\"/g')\""
        echo "}"
    } > "$OUT_ABS/precheck.json" 2>/dev/null || true
    exit 2
fi
echo "[ OK ] 工具链=$RUSTC_VER / 磁盘=$DISK_FREE_GIB GiB >= $MIN_FREE_GIB GiB / workspace 根确认"

: > "$STEPS_TSV"

# ---- 1. 元数据 --------------------------------------------------------------
log_step "1. 元数据"
COMMIT="$(git rev-parse HEAD 2>/dev/null || echo unknown)"
BRANCH="$(git rev-parse --abbrev-ref HEAD 2>/dev/null || echo unknown)"
DIRTY="$(git status --porcelain 2>/dev/null | wc -l | tr -d ' ')"
BIN_EXISTS=false
BIN_MTIME=""
BIN_SHA=""
BIN_BYTES=""
if [ -f "$CLI_BIN" ]; then
    BIN_EXISTS=true
    BIN_MTIME="$(date -Iseconds -r "$CLI_BIN" 2>/dev/null || echo '')"
    BIN_BYTES="$(wc -c < "$CLI_BIN" | tr -d ' ')"
    BIN_SHA="$(sha256sum "$CLI_BIN" 2>/dev/null | awk '{print $1}')"
fi
RUN_COUNT=1
if [ -f "$OUT_ABS/summary.json" ]; then
    PREV_RC="$(python3 - "$OUT_ABS/summary.json" <<'PY'
import json, sys
try:
    with open(sys.argv[1], encoding="utf-8") as fh:
        d = json.load(fh)
    print(int(d.get("run_count", 0)) + 1)
except Exception:
    print(1)
PY
)"
    RUN_COUNT="$PREV_RC"
fi

json_escape() { printf '%s' "$1" | sed -e 's/\\/\\\\/g' -e 's/"/\\"/g'; }

# 被测二进制确定性构建记录（W-V8 Phase 2）：step 1 先置空，2b 构建后回填并重发 metadata.json
CLI_BUILD_CMD="cargo build -p $CLI_BUILD_PACKAGE --bin $CLI_BUILD_BIN --profile $CLI_BUILD_PROFILE --jobs 2 --message-format=json"
BIN_PRE_REMOVED=false
BIN_BUILD_RC=""
BIN_BUILD_WALL=""
BIN_ARTIFACT_EXE=""
BIN_ARTIFACT_FRESH=""
BIN_JSON_LOG=""
BIN_ERR_LOG=""
BIN_GUARD_REASON=""

emit_metadata() {
    {
        echo "{"
        echo "  \"schema_version\": 1,"
        echo "  \"run_count\": $RUN_COUNT,"
        echo "  \"started_at\": \"$(date -Iseconds)\","
        echo "  \"repo_root\": \"$REPO_ROOT\","
        echo "  \"commit\": \"$COMMIT\","
        echo "  \"branch\": \"$BRANCH\","
        echo "  \"dirty_files\": $DIRTY,"
        echo "  \"quick\": $([ "$QUICK" -eq 1 ] && echo true || echo false),"
        echo "  \"skip_build\": $([ "$SKIP_BUILD" -eq 1 ] && echo true || echo false),"
        echo "  \"n_per_series\": $N_PER_SERIES,"
        echo "  \"bench_warmup_s\": $BENCH_WARMUP,"
        echo "  \"bench_measure_s\": $BENCH_MEASURE,"
        echo "  \"bench_sample_size\": $BENCH_SAMPLE_SIZE,"
        echo "  \"cpu_logical\": $(getconf _NPROCESSORS_ONLN 2>/dev/null || echo 0),"
        echo "  \"rustc\": \"$(printf '%s' "$RUSTC_VER" | sed 's/"/\\"/g')\","
        echo "  \"cargo\": \"$(printf '%s' "$CARGO_VER" | sed 's/"/\\"/g')\","
        echo "  \"disk_free_gib\": $DISK_FREE_GIB,"
        echo "  \"min_free_gib\": $MIN_FREE_GIB,"
        echo "  \"cli_bin\": \"$(json_escape "$CLI_BIN")\","
        echo "  \"cli_bin_exists\": $BIN_EXISTS,"
        echo "  \"cli_bin_mtime\": \"$BIN_MTIME\","
        echo "  \"cli_bin_bytes\": \"$BIN_BYTES\","
        echo "  \"cli_bin_sha256\": \"$BIN_SHA\","
        echo "  \"tool_call_command\": \"$TOOL_CALL_ARGS\","
        echo "  \"tool_call_pattern\": \"$TOOL_CALL_PATTERN\","
        echo "  \"sampler_backend\": \"$SAMPLER\","
        echo "  \"gnu_time_available\": $([ "$GNU_TIME_OK" -eq 1 ] && echo true || echo false),"
        echo "  \"warmup_per_series\": $WARMUP_PER_SERIES,"
        echo "  \"rustflags\": \"$(json_escape "${RUSTFLAGS:-}")\","
        echo "  \"cli_bin_build\": {"
        echo "    \"command\": \"$(json_escape "$CLI_BUILD_CMD")\","
        echo "    \"profile\": \"$CLI_BUILD_PROFILE\","
        echo "    \"package\": \"$CLI_BUILD_PACKAGE\","
        echo "    \"bin\": \"$CLI_BUILD_BIN\","
        echo "    \"skipped_by_flag\": $([ "$SKIP_BUILD" -eq 1 ] && echo true || echo false),"
        echo "    \"pre_removed_bin\": $BIN_PRE_REMOVED,"
        echo "    \"exit_code\": $([ -n "$BIN_BUILD_RC" ] && echo "$BIN_BUILD_RC" || echo null),"
        echo "    \"wall_s\": $([ -n "$BIN_BUILD_WALL" ] && echo "$BIN_BUILD_WALL" || echo null),"
        echo "    \"artifact_executable\": \"$(json_escape "$BIN_ARTIFACT_EXE")\","
        echo "    \"artifact_fresh\": $([ -n "$BIN_ARTIFACT_FRESH" ] && echo "$BIN_ARTIFACT_FRESH" || echo null),"
        echo "    \"measured_bin\": \"$(json_escape "$CLI_BIN")\","
        echo "    \"measured_bin_is_default\": $([ "$CLI_BIN_IS_DEFAULT" -eq 1 ] && echo true || echo false),"
        echo "    \"measured_bin_exists\": $BIN_EXISTS,"
        echo "    \"measured_bin_bytes\": \"$BIN_BYTES\","
        echo "    \"measured_bin_sha256\": \"$BIN_SHA\","
        echo "    \"measured_bin_mtime\": \"$BIN_MTIME\","
        echo "    \"stdout_log\": \"$(json_escape "$BIN_JSON_LOG")\","
        echo "    \"stderr_log\": \"$(json_escape "$BIN_ERR_LOG")\","
        echo "    \"guard_reason\": \"$(json_escape "$BIN_GUARD_REASON")\","
        echo "    \"note\": \"本构建不计入 build_time 统计（build_time 口径保持不变）\""
        echo "  }"
        echo "}"
    } > "$OUT_ABS/metadata.json"
}
emit_metadata
echo "commit=$COMMIT branch=$BRANCH dirty=$DIRTY n_per_series=$N_PER_SERIES run_count=$RUN_COUNT sampler=$SAMPLER"

# ---- 采样器 -----------------------------------------------------------------
CSV_HEADER='idx,exit_code,status,wall_ms,first_output_ms,first_stdout_ms,peak_rss_bytes,cpu_s,stdout_bytes,stderr_bytes,polls,error'

if [ "$SAMPLER" = "powershell" ]; then
    cat > "$OUT_ABS/_sampler.ps1" <<'PSSAMPLER'
# generated by run_l5_baseline.sh (ASCII only: PowerShell 5.1 reads BOM-less files as ANSI)
param(
    [string]$Exe,
    [string]$Arguments,
    [int]$N,
    [string]$Csv,
    [string]$WorkDir,
    [string]$WarmupCsv = '',
    [int]$Warmup = 0,
    [int]$TimeoutSec = 300
)
$ErrorActionPreference = 'Stop'
$header = 'idx,exit_code,status,wall_ms,first_output_ms,first_stdout_ms,peak_rss_bytes,cpu_s,stdout_bytes,stderr_bytes,polls,error'

function Invoke-OneSample {
    param([int]$Idx)
    $psi = New-Object System.Diagnostics.ProcessStartInfo
    $psi.FileName = $Exe
    $psi.Arguments = $Arguments
    $psi.UseShellExecute = $false
    $psi.RedirectStandardOutput = $true
    $psi.RedirectStandardError = $true
    $psi.CreateNoWindow = $true
    $psi.WorkingDirectory = $WorkDir
    $sw = [System.Diagnostics.Stopwatch]::StartNew()
    $status = 'error'
    $exit = ''
    $wall = ''
    $firstOut = ''
    $firstStdout = ''
    $peak = 0L
    $cpu = ''
    $outLen = 0L
    $errLen = 0L
    $polls = 0
    $errMsg = ''
    $proc = $null
    try {
        $proc = [System.Diagnostics.Process]::Start($psi)
    } catch {
        $errMsg = $_.Exception.Message
    }
    if ($null -ne $proc) {
        try { $proc.Refresh(); $peak = $proc.PeakWorkingSet64; $polls++ } catch { }
        $obuf = New-Object byte[] 8192
        $ebuf = New-Object byte[] 8192
        $fo = $null
        $fs = $null
        $outTask = $proc.StandardOutput.BaseStream.ReadAsync($obuf, 0, $obuf.Length)
        $errTask = $proc.StandardError.BaseStream.ReadAsync($ebuf, 0, $ebuf.Length)
        $outDone = $false
        $errDone = $false
        $timedOut = $false
        while (-not ($outDone -and $errDone)) {
            if (-not $outDone -and $outTask.Wait(5)) {
                $nr = $outTask.Result
                if ($nr -le 0) { $outDone = $true }
                else {
                    if ($null -eq $fo) { $fo = $sw.Elapsed.TotalMilliseconds }
                    if ($null -eq $fs) { $fs = $sw.Elapsed.TotalMilliseconds }
                    $outLen += $nr
                    $outTask = $proc.StandardOutput.BaseStream.ReadAsync($obuf, 0, $obuf.Length)
                }
            }
            if (-not $errDone -and $errTask.Wait(5)) {
                $nr = $errTask.Result
                if ($nr -le 0) { $errDone = $true }
                else {
                    if ($null -eq $fo) { $fo = $sw.Elapsed.TotalMilliseconds }
                    $errLen += $nr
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
        $wall = [Math]::Round($sw.Elapsed.TotalMilliseconds, 3)
        if ($null -ne $fo) { $firstOut = [Math]::Round($fo, 3) }
        if ($null -ne $fs) { $firstStdout = [Math]::Round($fs, 3) }
        try { $cpu = [Math]::Round($proc.TotalProcessorTime.TotalSeconds, 6) } catch { $cpu = '' }
        try { $exit = $proc.ExitCode } catch { $exit = '' }
        if ($timedOut) { $status = 'timeout' }
        elseif ("$exit" -ne '') { $status = 'exited' }
        else { $status = 'unknown' }
        try { $proc.Dispose() } catch { }
    } else {
        $sw.Stop()
        $wall = [Math]::Round($sw.Elapsed.TotalMilliseconds, 3)
    }
    $errSafe = ("$errMsg" -replace ',', ';')
    return "$Idx,$exit,$status,$wall,$firstOut,$firstStdout,$peak,$cpu,$outLen,$errLen,$polls,$errSafe"
}

$warmLines = New-Object System.Collections.Generic.List[string]
for ($w = 1; $w -le $Warmup; $w++) { $warmLines.Add((Invoke-OneSample -Idx $w)) }
if ($Warmup -gt 0) {
    if ($WarmupCsv) {
        $header | Set-Content -Path $WarmupCsv -Encoding UTF8
        $warmLines | Add-Content -Path $WarmupCsv -Encoding UTF8
    }
    $wf = @()
    foreach ($ln in $warmLines) {
        $parts = $ln -split ','
        if ($parts.Count -gt 4 -and $parts[4] -ne '') { $wf += [double]$parts[4] }
    }
    if ($wf.Count -gt 0) {
        $lo = ($wf | Measure-Object -Minimum).Minimum
        $hi = ($wf | Measure-Object -Maximum).Maximum
        Write-Host ("warmup k={0} (not counted) first_output range {1}~{2} ms" -f $Warmup, $lo, $hi)
    } else {
        Write-Host ("warmup k={0} (not counted) first_output range n/a" -f $Warmup)
    }
}
$header | Set-Content -Path $Csv -Encoding UTF8
for ($i = 1; $i -le $N; $i++) {
    Invoke-OneSample -Idx $i | Add-Content -Path $Csv -Encoding UTF8
}
PSSAMPLER
fi

sample_one() {
    # name idx exe args -> stdout 打印一行 CSV（bash 后端单次采样）
    local name="$1" idx="$2" exe="$3" args="$4"
    local base="$OUT_ABS/.sample_${name}_$idx"
    local fifo="$base.fifo" outf="$base.out" errf="$base.err" timef="$base.time"
    rm -f "$fifo" "$outf" "$errf" "$timef"
    mkfifo "$fifo" || return 1
    local t0 t1 t2 pid rc
    t0=$(date +%s%N)
    if [ "$GNU_TIME_OK" -eq 1 ]; then
        ( cd "$REPO_ROOT" && exec /usr/bin/time -v -o "$timef" "$exe" $args > "$fifo" 2> "$errf" ) &
    else
        ( cd "$REPO_ROOT" && exec "$exe" $args > "$fifo" 2> "$errf" ) &
    fi
    pid=$!
    exec 3< "$fifo"
    IFS= read -r -t 300 _first_line <&3 || true
    t1=$(date +%s%N)
    cat <&3 > "$outf" 2>/dev/null || true
    exec 3<&-
    wait "$pid"; rc=$?
    t2=$(date +%s%N)
    local wall_ms first_ms peak cpu out_bytes
    wall_ms=$(awk -v a="$t0" -v b="$t2" 'BEGIN { printf "%.3f", (b-a)/1000000 }')
    first_ms=$(awk -v a="$t0" -v b="$t1" 'BEGIN { printf "%.3f", (b-a)/1000000 }')
    out_bytes=$(wc -c < "$outf" 2>/dev/null | tr -d ' ')
    peak=0
    cpu=""
    if [ "$GNU_TIME_OK" -eq 1 ] && [ -f "$timef" ]; then
        local maxrss
        maxrss=$(grep 'Maximum resident set size' "$timef" | awk '{print $NF}' | tail -n1)
        if [ -n "$maxrss" ]; then peak=$(( maxrss * 1024 )); fi
        local usr sys
        usr=$(grep 'User time (seconds)' "$timef" | awk '{print $NF}' | tail -n1)
        sys=$(grep 'System time (seconds)' "$timef" | awk '{print $NF}' | tail -n1)
        if [ -n "$usr" ] && [ -n "$sys" ]; then cpu=$(awk -v u="$usr" -v s="$sys" 'BEGIN { printf "%.6f", u+s }'); fi
    fi
    printf '%s,%s,%s,%s,%s,,%s,%s,%s,0,0,\n' "$idx" "$rc" "exited" "$wall_ms" "$first_ms" "$peak" "$cpu" "$out_bytes"
    rm -f "$fifo" "$outf" "$errf" "$timef"
    return 0
}

run_series() {
    # name exe args csv
    local name="$1" exe="$2" args="$3" csv="$4"
    rm -f "$csv" "$csv.warmup.csv" "$csv.stdout"
    if [ "$SAMPLER" = "powershell" ]; then
        "$PS_SHELL" -NoProfile -ExecutionPolicy Bypass -File "$(win_path "$OUT_ABS/_sampler.ps1")" \
            -Exe "$(win_path "$exe")" -Arguments "$args" -N "$N_PER_SERIES" -Csv "$(win_path "$csv")" \
            -WorkDir "$(win_path "$REPO_ROOT")" -Warmup "$WARMUP_PER_SERIES" \
            -WarmupCsv "$(win_path "$csv.warmup.csv")" >"$csv.stdout" 2>"$csv.stderr"
        local ps_rc=$?
        grep -a '^warmup ' "$csv.stdout" || true
        return $ps_rc
    fi
    # ---- bash 后端：FIFO 阻塞读 + GNU time（可选）----
    printf '%s\n' "$CSV_HEADER" > "$csv"
    # ---- 预热（W-V8 Phase 2：不计入任何统计、不写主 CSV）----
    if [ "$WARMUP_PER_SERIES" -gt 0 ]; then
        printf '%s\n' "$CSV_HEADER" > "$csv.warmup.csv"
        local w wmin="" wmax="" wrow wfm
        for w in $(seq 1 "$WARMUP_PER_SERIES"); do
            wrow="$(sample_one "$name" "w$w" "$exe" "$args")" || return 1
            printf '%s' "$wrow" >> "$csv.warmup.csv"
            wfm="$(printf '%s' "$wrow" | awk -F, '{print $5}')"
            if [ -n "$wfm" ]; then
                if [ -z "$wmin" ] || awk -v a="$wfm" -v b="$wmin" 'BEGIN { exit !(a+0 < b+0) }'; then wmin="$wfm"; fi
                if [ -z "$wmax" ] || awk -v a="$wfm" -v b="$wmax" 'BEGIN { exit !(a+0 > b+0) }'; then wmax="$wfm"; fi
            fi
        done
        echo "        warmup k=$WARMUP_PER_SERIES (not counted) first_output range ${wmin:-n/a}~${wmax:-n/a} ms"
    fi
    local i
    for i in $(seq 1 "$N_PER_SERIES"); do
        sample_one "$name" "$i" "$exe" "$args" >> "$csv" || return 1
    done
    return 0
}

# ---- 2. 构建时间 ------------------------------------------------------------
log_step "2. 构建时间"
mkdir -p "$OUT_ABS/build"
BUILD_RUNS_FILE="$OUT_ABS/build/runs.tsv"
: > "$BUILD_RUNS_FILE"
if [ "$SKIP_BUILD" -eq 1 ]; then
    echo "[SKIP] --skip-build：跳过构建步骤（build_time 记 executed=false + skipped_by_flag）"
else
    run_cargo() {
        # name log args...
        local name="$1" logf="$2"; shift 2
        local t0 t1 rc
        t0=$(date +%s)
        "$@" > "$logf" 2>&1
        rc=$?
        t1=$(date +%s)
        local dur=$(( t1 - t0 ))
        printf '%s\t%s\t%s\t%s\n' "$name" "$rc" "$dur" "$logf" >> "$BUILD_RUNS_FILE"
        record_step "build-$name" "$([ "$rc" -eq 0 ] && echo true || echo false)" "$dur" "$([ "$rc" -eq 0 ] || echo "exit=$rc")"
        if [ "$rc" -eq 0 ]; then echo "[ OK ] build-$name (${dur}s)"; else echo "[FAIL] build-$name exit=$rc"; fi
    }
    run_cargo "check_run1" "$OUT_ABS/build/check_run1.log" "$CARGO_BIN" check --workspace --jobs 2
    run_cargo "check_run2_incremental" "$OUT_ABS/build/check_run2_incremental.log" "$CARGO_BIN" check --workspace --jobs 2
    if [ "$QUICK" -eq 0 ]; then
        run_cargo "build_full" "$OUT_ABS/build/build_full.log" "$CARGO_BIN" build --workspace --jobs 2
    fi
fi

# ---- 2b. 被测二进制确定性构建（W-V8 Phase 2）-------------------------------
log_step "2b. 被测二进制确定性构建"
mkdir -p "$OUT_ABS/build"
BIN_JSON_LOG="$OUT_ABS/build/cli_binary_build.stdout.json"
BIN_ERR_LOG="$OUT_ABS/build/cli_binary_build.stderr.log"
BIN_RECORD_PATH="$OUT_ABS/build/cli_binary_build.json"

if [ "$SKIP_BUILD" -eq 1 ]; then
    echo "[SKIP] --skip-build：跳过被测二进制确定性构建（复用既有产物，二进制身份仍记录）"
else
    # 构建前删除被测路径：dev / test 两个 profile 共用 target/debug 输出目录，被测二进制
    # 取决于「上一次跑过什么」；删除后 cargo 即使 unit fresh 也会重新 uplift（已实测），
    # 从而保证被测二进制一定是本次确定性构建的产物。
    if [ "$CLI_BIN_IS_DEFAULT" -eq 1 ] && [ -f "$CLI_BIN" ]; then
        rm -f "$CLI_BIN" && BIN_PRE_REMOVED=true
    fi
    t0=$(date +%s)
    "$CARGO_BIN" build -p "$CLI_BUILD_PACKAGE" --bin "$CLI_BUILD_BIN" --profile "$CLI_BUILD_PROFILE" \
        --jobs 2 --message-format=json > "$BIN_JSON_LOG" 2> "$BIN_ERR_LOG"
    BIN_BUILD_RC=$?
    BIN_BUILD_WALL=$(( $(date +%s) - t0 ))
    BIN_ARTIFACT_LINE="$(grep -a '"reason":"compiler-artifact"' "$BIN_JSON_LOG" 2>/dev/null | grep -a "\"name\":\"$CLI_BUILD_BIN\"" | tail -n 1)"
    if [ -n "$BIN_ARTIFACT_LINE" ]; then
        BIN_ARTIFACT_EXE="$(printf '%s' "$BIN_ARTIFACT_LINE" | sed -n 's/.*"executable":"\([^"]*\)".*/\1/p')"
        BIN_ARTIFACT_FRESH="$(printf '%s' "$BIN_ARTIFACT_LINE" | sed -n 's/.*"fresh":\(true\|false\).*/\1/p')"
    fi
    if [ "$BIN_BUILD_RC" -ne 0 ] || [ ! -f "$CLI_BIN" ]; then
        BIN_GUARD_REASON="零执行：被测二进制确定性构建失败（command=$CLI_BUILD_CMD exit=$BIN_BUILD_RC）"
    fi
    record_step "build-cli-binary" "$([ -z "$BIN_GUARD_REASON" ] && echo true || echo false)" "$BIN_BUILD_WALL" "${BIN_GUARD_REASON:-}"
    echo "[ $([ -z "$BIN_GUARD_REASON" ] && echo ' OK ' || echo 'FAIL') ] build-cli-binary profile=$CLI_BUILD_PROFILE wall=${BIN_BUILD_WALL}s fresh=${BIN_ARTIFACT_FRESH:-n/a}"
fi

# 构建后重新读取被测二进制身份，重发 metadata.json 并落 build/cli_binary_build.json
BIN_EXISTS=false
BIN_MTIME=""
BIN_SHA=""
BIN_BYTES=""
if [ -f "$CLI_BIN" ]; then
    BIN_EXISTS=true
    BIN_MTIME="$(date -Iseconds -r "$CLI_BIN" 2>/dev/null || echo '')"
    BIN_BYTES="$(wc -c < "$CLI_BIN" | tr -d ' ')"
    BIN_SHA="$(sha256sum "$CLI_BIN" 2>/dev/null | awk '{print $1}')"
fi
if [ -n "$BIN_GUARD_REASON" ]; then BIN_EXISTS=false; fi
emit_metadata
{
    echo "{"
    echo "  \"command\": \"$(json_escape "$CLI_BUILD_CMD")\","
    echo "  \"profile\": \"$CLI_BUILD_PROFILE\","
    echo "  \"package\": \"$CLI_BUILD_PACKAGE\","
    echo "  \"bin\": \"$CLI_BUILD_BIN\","
    echo "  \"skipped_by_flag\": $([ "$SKIP_BUILD" -eq 1 ] && echo true || echo false),"
    echo "  \"pre_removed_bin\": $BIN_PRE_REMOVED,"
    echo "  \"exit_code\": $([ -n "$BIN_BUILD_RC" ] && echo "$BIN_BUILD_RC" || echo null),"
    echo "  \"wall_s\": $([ -n "$BIN_BUILD_WALL" ] && echo "$BIN_BUILD_WALL" || echo null),"
    echo "  \"artifact_executable\": \"$(json_escape "$BIN_ARTIFACT_EXE")\","
    echo "  \"artifact_fresh\": $([ -n "$BIN_ARTIFACT_FRESH" ] && echo "$BIN_ARTIFACT_FRESH" || echo null),"
    echo "  \"measured_bin\": \"$(json_escape "$CLI_BIN")\","
    echo "  \"measured_bin_is_default\": $([ "$CLI_BIN_IS_DEFAULT" -eq 1 ] && echo true || echo false),"
    echo "  \"measured_bin_exists\": $BIN_EXISTS,"
    echo "  \"measured_bin_bytes\": \"$BIN_BYTES\","
    echo "  \"measured_bin_sha256\": \"$BIN_SHA\","
    echo "  \"measured_bin_mtime\": \"$BIN_MTIME\","
    echo "  \"stdout_log\": \"$(json_escape "$BIN_JSON_LOG")\","
    echo "  \"stderr_log\": \"$(json_escape "$BIN_ERR_LOG")\","
    echo "  \"guard_reason\": \"$(json_escape "$BIN_GUARD_REASON")\","
    echo "  \"note\": \"本构建不计入 build_time 统计（build_time 口径保持不变）\""
    echo "}"
} > "$BIN_RECORD_PATH"
echo "被测二进制：$CLI_BIN（profile=$CLI_BUILD_PROFILE）bytes=$BIN_BYTES mtime=$BIN_MTIME"
echo "被测二进制 SHA256：$BIN_SHA"
if [ -n "$BIN_GUARD_REASON" ]; then echo "[FAIL] $BIN_GUARD_REASON"; fi

# ---- 3. 启动延迟 ------------------------------------------------------------
log_step "3. 启动延迟"
mkdir -p "$OUT_ABS/startup"
STARTUP_SERIES_FILE="$OUT_ABS/startup/series.tsv"
: > "$STARTUP_SERIES_FILE"
STARTUP_NAMES=("version" "config_path" "config_show" "cost" "doctor")
STARTUP_ARGS=("--no-banner --version" "--no-banner config path" "--no-banner config show" "--no-banner cost" "--no-banner doctor")
STARTUP_PRIMARY=("false" "false" "true" "false" "false")
if [ "$BIN_EXISTS" = "true" ]; then
    for idx in "${!STARTUP_NAMES[@]}"; do
        sname="${STARTUP_NAMES[$idx]}"
        sargs="${STARTUP_ARGS[$idx]}"
        csv="$OUT_ABS/startup/$sname.raw.csv"
        t0=$(date +%s)
        run_series "$sname" "$CLI_BIN" "$sargs" "$csv"
        rc=$?
        dur=$(( $(date +%s) - t0 ))
        printf '%s\t%s\t%s\t%s\t%s\n' "$sname" "$sargs" "${STARTUP_PRIMARY[$idx]}" "$csv" "$dur" >> "$STARTUP_SERIES_FILE"
        record_step "startup-$sname" "$([ "$rc" -eq 0 ] && echo true || echo false)" "$dur" "$([ "$rc" -eq 0 ] || echo "sampler exit=$rc")"
        echo "[ $([ "$rc" -eq 0 ] && echo ' OK ' || echo 'FAIL') ] startup-$sname (${dur}s)"
    done
else
    echo "[FAIL] 被测二进制不存在：$CLI_BIN"
fi

# ---- 4. 工具调用延迟（+ 吞吐 / CPU / 内存 同批样本）-------------------------
log_step "4. 工具调用延迟"
mkdir -p "$OUT_ABS/toolcall"
TOOL_CSV="$OUT_ABS/toolcall/tool_call.raw.csv"
if [ "$BIN_EXISTS" = "true" ]; then
    t0=$(date +%s)
    run_series "grep" "$CLI_BIN" "$TOOL_CALL_ARGS" "$TOOL_CSV"
    rc=$?
    dur=$(( $(date +%s) - t0 ))
    record_step "toolcall-grep" "$([ "$rc" -eq 0 ] && echo true || echo false)" "$dur" "$([ "$rc" -eq 0 ] || echo "sampler exit=$rc")"
    echo "[ $([ "$rc" -eq 0 ] && echo ' OK ' || echo 'FAIL') ] toolcall-grep (${dur}s)"
else
    echo "[FAIL] 被测二进制不存在：$CLI_BIN"
fi

# ---- 8. 调度开销（criterion bench）-----------------------------------------
log_step "8. 调度开销"
mkdir -p "$OUT_ABS/bench"
BENCH_LOG="$OUT_ABS/bench/bench.log"
t0=$(date +%s)
"$CARGO_BIN" bench -p repo-wiki --bench workflow_scheduler --jobs 2 -- \
    --warm-up-time "$BENCH_WARMUP" --measurement-time "$BENCH_MEASURE" --sample-size "$BENCH_SAMPLE_SIZE" \
    > "$BENCH_LOG" 2>&1
BENCH_RC=$?
BENCH_DUR=$(( $(date +%s) - t0 ))
record_step "bench-workflow_scheduler" "$([ "$BENCH_RC" -eq 0 ] && echo true || echo false)" "$BENCH_DUR" "$([ "$BENCH_RC" -eq 0 ] || echo "exit=$BENCH_RC")"
echo "[ $([ "$BENCH_RC" -eq 0 ] && echo ' OK ' || echo 'FAIL') ] bench-workflow_scheduler (${BENCH_DUR}s)"
if [ -d "$REPO_ROOT/target/criterion/workflow_scheduler" ]; then
    rm -rf "$OUT_ABS/bench/criterion-workflow_scheduler"
    cp -R "$REPO_ROOT/target/criterion/workflow_scheduler" "$OUT_ABS/bench/criterion-workflow_scheduler"
fi

# ---- 9. 失败率（含 repo-wiki 回归基线）-------------------------------------
log_step "9. 失败率"
mkdir -p "$OUT_ABS/regression"
REG_LOG="$OUT_ABS/regression/repo_wiki_test.log"
t0=$(date +%s)
"$CARGO_BIN" test -p repo-wiki --no-fail-fast --jobs 2 > "$REG_LOG" 2>&1
REG_RC=$?
REG_DUR=$(( $(date +%s) - t0 ))
record_step "regression-repo-wiki" "$([ "$REG_RC" -eq 0 ] && echo true || echo false)" "$REG_DUR" "$([ "$REG_RC" -eq 0 ] || echo "exit=$REG_RC")"
echo "[ $([ "$REG_RC" -eq 0 ] && echo ' OK ' || echo 'FAIL') ] regression-repo-wiki (${REG_DUR}s)"

# ---- 10. 聚合（python3）----------------------------------------------------
log_step "10. 聚合"
python3 - "$OUT_ABS" "$SAMPLER" "$N_PER_SERIES" "$BENCH_WARMUP" "$BENCH_MEASURE" "$BENCH_SAMPLE_SIZE" \
    "$TOOL_CALL_ARGS" "$BENCH_RC" "$REG_RC" "$REG_DUR" "$BENCH_DUR" "$SKIP_BUILD" "$QUICK" <<'PY'
import csv, json, math, os, pathlib, re, sys

out = pathlib.Path(sys.argv[1])
sampler = sys.argv[2]
n_per_series = int(sys.argv[3])
bench_warmup, bench_measure, bench_sample = int(sys.argv[4]), int(sys.argv[5]), int(sys.argv[6])
tool_args = sys.argv[7]
bench_rc, reg_rc = int(sys.argv[8]), int(sys.argv[9])
reg_dur, bench_dur = int(sys.argv[10]), int(sys.argv[11])
skip_build = sys.argv[12] == "1"
quick = sys.argv[13] == "1"

MIN_P95 = 20
ANSI_RE = re.compile(r"\x1b\[[0-9;]*[A-Za-z]")


def stats(values, rnd=3):
    arr = [v for v in values if v is not None]
    n = len(arr)
    if n == 0:
        return {"n": 0, "min": None, "median": None, "p95": None, "max": None, "mean": None,
                "p95_note": "n=0：无样本（零执行）"}
    s = sorted(arr)
    mean = sum(arr) / n
    if n % 2 == 1:
        median = s[(n - 1) // 2]
    else:
        median = (s[n // 2 - 1] + s[n // 2]) / 2.0
    p95 = None
    note = None
    if n >= MIN_P95:
        idx = max(0, math.ceil(0.95 * n) - 1)
        p95 = s[idx]
    else:
        note = "n=%d < %d：样本数不足以估计 p95（按口径置 null，禁止用 max 冒充）" % (n, MIN_P95)
    return {"n": n, "min": round(s[0], rnd), "median": round(median, rnd),
            "p95": None if p95 is None else round(p95, rnd),
            "max": round(s[-1], rnd), "mean": round(mean, rnd), "p95_note": note}


def read_csv(path):
    rows = []
    if not path.exists():
        return rows
    with path.open(encoding="utf-8-sig", newline="") as fh:
        for row in csv.DictReader(fh):
            rows.append(row)
    return rows


def f(row, key):
    v = row.get(key, "")
    if v is None or v == "":
        return None
    try:
        return float(v)
    except ValueError:
        return None


def metric(mid, unit, obj, point, method, criterion):
    return {"id": mid, "unit": unit, "measured_object": obj, "sample_point": point,
            "method": method, "failure_criterion": criterion, "executed": False,
            "skipped_by_flag": False, "failure_reason": None, "n": 0, "min": None,
            "median": None, "p95": None, "max": None, "mean": None, "p95_note": None,
            "threshold": None, "threshold_status": "待校准"}


def apply(m, st):
    m["executed"] = True
    for k in ("n", "min", "median", "p95", "max", "mean", "p95_note"):
        m[k] = st[k]


steps = []
steps_file = out / "steps.tsv"
if steps_file.exists():
    for line in steps_file.read_text(encoding="utf-8").splitlines():
        if not line.strip():
            continue
        parts = line.split("\t")
        name = parts[0]
        ok = parts[1] == "true"
        dur = float(parts[2]) if len(parts) > 2 and parts[2] else 0.0
        err = parts[3] if len(parts) > 3 and parts[3] else None
        steps.append({"name": name, "ok": ok, "error": err, "duration_s": dur, "log": None})

metadata = json.loads((out / "metadata.json").read_text(encoding="utf-8"))
metrics = {}

# ---- build_time ----
m_build = metric("build_time", "s", "workspace 全量类型检查 / 全量构建（cargo check / cargo build）",
                 "cargo 进程整体（spawn -> 退出）",
                 "date 记录单次 cargo 命令 wall time + 退出码；check 连跑两次（第二次为纯增量），非 Quick 档追加 cargo build",
                 "任一 cargo 命令 rc != 0；或采样数 n=0（构建失败/被杀）=> executed=false")
runs = []
build_walls = []
runs_file = out / "build" / "runs.tsv"
if runs_file.exists():
    for line in runs_file.read_text(encoding="utf-8").splitlines():
        if not line.strip():
            continue
        name, rc, dur, logf = (line.split("\t") + ["", "", "", ""])[:4]
        runs.append({"name": name, "command": name, "exit_code": int(rc), "wall_s": float(dur), "log": logf, "error": None})
        build_walls.append(float(dur))
if skip_build:
    m_build["skipped_by_flag"] = True
    m_build["failure_reason"] = "显式 --skip-build：复用既有产物，未采集构建时间"
elif build_walls:
    apply(m_build, stats(build_walls, 3))
else:
    m_build["failure_reason"] = "零执行：未采到任何构建 wall time"
m_build["runs"] = runs
metrics["build_time"] = m_build
(out / "build" / "build_time.json").write_text(json.dumps(m_build, ensure_ascii=False, indent=2), encoding="utf-8")

# ---- startup_latency ----
m_start = metric("startup_latency", "ms", "chimera CLI 冷启动（纯本地、无网络、无 LLM 的子命令）",
                 "进程 spawn -> 任一输出流（stdout/stderr）首字节到达",
                 "与 .ps1 同款采样算法（powershell 后端）/ FIFO 阻塞读（bash 后端）；每命令独立 n 次",
                 "任一调用 rc != 0 或 status != exited 计入失败率；n=0 => executed=false")
series = []
primary_stats = None
all_fail_flags = []
total_calls = 0
failed_calls = 0
series_file = out / "startup" / "series.tsv"
if series_file.exists():
    for line in series_file.read_text(encoding="utf-8").splitlines():
        if not line.strip():
            continue
        name, args, primary, csvp, dur = (line.split("\t") + ["", "", "", "", ""])[:5]
        rows = read_csv(pathlib.Path(csvp)) if csvp else []
        first = [f(r, "first_output_ms") for r in rows]
        wall = [f(r, "wall_ms") for r in rows]
        fails = []
        for r in rows:
            bad = (r.get("status") != "exited") or (r.get("exit_code", "").strip() == "") or (r.get("exit_code", "").strip() != "0")
            fails.append(1.0 if bad else 0.0)
        st_first = stats(first, 3)
        st_wall = stats(wall, 3)
        no_output = sum(1 for v in first if v is None)
        nfail = int(sum(fails))
        total_calls += len(rows)
        failed_calls += nfail
        all_fail_flags.extend(fails)
        warm_rows = read_csv(pathlib.Path(csvp + ".warmup.csv")) if csvp else []
        series.append({"name": name, "arguments": args, "primary": primary == "true",
                       "requested_n": len(rows), "failures": nfail, "no_output_samples": no_output,
                       "first_output_ms": st_first, "wall_ms": st_wall, "raw_csv": csvp,
                       "warmup": {"n": len(warm_rows), "counted_in_stats": False,
                                  "first_output_ms": stats([f(r, "first_output_ms") for r in warm_rows], 3),
                                  "wall_ms": stats([f(r, "wall_ms") for r in warm_rows], 3),
                                  "raw_csv": (csvp + ".warmup.csv") if csvp else None}})
        if primary == "true":
            primary_stats = st_first
if primary_stats and primary_stats["n"] > 0:
    apply(m_start, primary_stats)
elif metadata.get("cli_bin_exists") is False:
    _guard = (metadata.get("cli_bin_build") or {}).get("guard_reason")
    m_start["failure_reason"] = _guard or ("零执行：被测二进制不存在 %s" % metadata.get("cli_bin"))
else:
    m_start["failure_reason"] = "零执行：主系列（config show）未采到任何首字节样本"
m_start["primary_series"] = "config_show"
m_start["primary_note"] = "指标级统计取主系列 config_show（完整组合根启动路径）；其余命令为辅助系列，见 series"
m_start["series"] = series
metrics["startup_latency"] = m_start
(out / "startup" / "startup_latency.json").write_text(json.dumps(m_start, ensure_ascii=False, indent=2), encoding="utf-8")

# ---- tool_call_latency / throughput / cpu / memory ----
tool_rows = read_csv(out / "toolcall" / "tool_call.raw.csv")
tool_wall = [f(r, "wall_ms") for r in tool_rows]
tool_first = [f(r, "first_output_ms") for r in tool_rows]
tool_peak = [f(r, "peak_rss_bytes") for r in tool_rows]
tool_cpu = [f(r, "cpu_s") for r in tool_rows]
tool_fail_flags = []
for r in tool_rows:
    bad = (r.get("status") != "exited") or (r.get("exit_code", "").strip() == "") or (r.get("exit_code", "").strip() != "0")
    tool_fail_flags.append(1.0 if bad else 0.0)
total_calls += len(tool_rows)
failed_calls += int(sum(tool_fail_flags))
all_fail_flags.extend(tool_fail_flags)

m_tool = metric("tool_call_latency", "ms",
                "确定性本地工具调用路径：chimera %s（FTS5 知识通道检索，无网络）" % tool_args,
                "进程 spawn -> 退出（单次调用端到端 wall time）",
                "与启动延迟同一采样器；n 次独立进程；同批采集 peak RSS / CPU 时间 / 退出码",
                "任一调用 rc != 0 或 status != exited 计入失败率；n=0 => executed=false")
st_tool = stats(tool_wall, 3)
if st_tool["n"] > 0:
    apply(m_tool, st_tool)
elif metadata.get("cli_bin_exists") is False:
    _guard_t = (metadata.get("cli_bin_build") or {}).get("guard_reason")
    m_tool["failure_reason"] = _guard_t or ("零执行：被测二进制不存在 %s" % metadata.get("cli_bin"))
else:
    m_tool["failure_reason"] = "零执行：未采到任何工具调用 wall time"
m_tool["command"] = tool_args
_tool_warm = read_csv(out / "toolcall" / "tool_call.raw.csv.warmup.csv")
m_tool["warmup"] = {"n": len(_tool_warm), "counted_in_stats": False,
                    "first_output_ms": stats([f(r, "first_output_ms") for r in _tool_warm], 3),
                    "wall_ms": stats([f(r, "wall_ms") for r in _tool_warm], 3),
                    "raw_csv": str(out / "toolcall" / "tool_call.raw.csv.warmup.csv")}
m_tool["raw_csv"] = str(out / "toolcall" / "tool_call.raw.csv")
metrics["tool_call_latency"] = m_tool
(out / "toolcall" / "tool_call_latency.json").write_text(json.dumps(m_tool, ensure_ascii=False, indent=2), encoding="utf-8")

m_tps = metric("throughput", "ops/sec", "与 #3 同路径：chimera %s" % tool_args,
               "串行连续 n 次调用的 wall time 之和（不含采样器自身开销）",
               "ops_per_sec = 成功调用数 / 测量窗口（各次调用 wall time 之和）；n/min/median/p95/max/mean 描述构成该吞吐的单次操作 wall time 分布（ms）",
               "成功调用数 = 0 或测量窗口 = 0 => executed=false")
success_ops = int(len(tool_rows) - sum(tool_fail_flags))
window_s = sum(v for v in tool_wall if v is not None) / 1000.0
if success_ops > 0 and window_s > 0:
    apply(m_tps, st_tool)
    m_tps["ops_per_sec"] = round(success_ops / window_s, 4)
    m_tps["measurement_window_s"] = round(window_s, 3)
    m_tps["successful_ops"] = success_ops
    m_tps["requested_ops"] = len(tool_rows)
else:
    m_tps["failure_reason"] = "零执行：无成功调用或测量窗口为 0"
    m_tps["ops_per_sec"] = None
    m_tps["measurement_window_s"] = None
metrics["throughput"] = m_tps
(out / "toolcall" / "throughput.json").write_text(json.dumps(m_tps, ensure_ascii=False, indent=2), encoding="utf-8")

m_cpu = metric("cpu_utilization", "ratio (cpu_time / wall_time)",
               "与 #3 同路径被测进程：chimera %s" % tool_args,
               "进程 CPU 时间（user+kernel）/ 同一次调用的 wall time",
               "每次调用取 CPU 时间 / wall_time；多线程进程该比值可 > 1",
               "CPU 时间不可得或 n=0 => executed=false")
ratios = []
for r in tool_rows:
    c = f(r, "cpu_s")
    w = f(r, "wall_ms")
    if c is not None and c >= 0 and w is not None and w > 0:
        ratios.append(c / (w / 1000.0))
st_cpu = stats(ratios, 4)
if st_cpu["n"] > 0:
    apply(m_cpu, st_cpu)
else:
    m_cpu["failure_reason"] = "零执行：未采到任何 CPU 时间样本（bash 后端无 GNU time 时 CPU 时间不可得）"
metrics["cpu_utilization"] = m_cpu
(out / "toolcall" / "cpu.json").write_text(json.dumps(m_cpu, ensure_ascii=False, indent=2), encoding="utf-8")

m_mem = metric("memory_peak_rss", "MB",
               "与 #3 同路径被测进程：chimera %s" % tool_args,
               "进程峰值常驻集（PeakWorkingSet64 / GNU time Maximum resident set size）",
               "沿用 scripts/measure_rss.ps1 口径：轮询取进程生命周期峰值",
               "全部样本 peak_rss_bytes = 0（进程退出后不可读 / 未采到）=> executed=false")
peak_mb = [v / 1048576.0 for v in tool_peak if v is not None and v > 0]
unmeasurable = sum(1 for v in tool_peak if v is None or v <= 0)
st_mem = stats(peak_mb, 2)
if st_mem["n"] > 0:
    apply(m_mem, st_mem)
    m_mem["unmeasurable_samples"] = unmeasurable
else:
    m_mem["failure_reason"] = "零执行：全部样本峰值常驻集不可读（bash 后端无 GNU time 时不可得）"
    m_mem["unmeasurable_samples"] = unmeasurable
metrics["memory_peak_rss"] = m_mem
(out / "toolcall" / "memory.json").write_text(json.dumps(m_mem, ensure_ascii=False, indent=2), encoding="utf-8")

# ---- scheduling_overhead ----
m_sched = metric("scheduling_overhead", "ms",
                 "repo-wiki 工作流调度器（chain64 / wide64 / mixed48 三形状，零 IO 内存桩 handler）",
                 "submit -> 终态快照可见的端到端墙钟（criterion 每次迭代）",
                 "cargo bench -p repo-wiki --bench workflow_scheduler；读 target/criterion/workflow_scheduler/<shape>/new/sample.json 的 times/iters 还原逐迭代耗时"
                 "（criterion 参数：--warm-up-time %d --measurement-time %d --sample-size %d）" % (bench_warmup, bench_measure, bench_sample),
                 "bench rc != 0 或未产出任何 criterion 样本 => executed=false")
m_sched["pure_work_separation"] = "unavailable：bench handler 为零 IO 内存桩且只暴露 submit->终态，纯工作耗时无法从 bench 输出分离；故只报端到端，端到端即调度开销上界（含 1ms 快照轮询粒度）"
m_sched["overhead_estimate"] = "submit->终态端到端（纯工作理论 ≈ 0，未单独计时）"
shape_series = []
pooled = []
crit_root = out / "bench" / "criterion-workflow_scheduler"
if crit_root.exists():
    for shape in ("chain64", "wide64", "mixed48"):
        sf = crit_root / shape / "new" / "sample.json"
        if not sf.exists():
            continue
        try:
            j = json.loads(sf.read_text(encoding="utf-8"))
        except Exception:
            continue
        iters = j.get("iters", [])
        times = j.get("times", [])
        per = []
        for t, it in zip(times, iters):
            if it and it > 0:
                ms = (float(t) / float(it)) / 1e6
                per.append(ms)
                pooled.append(ms)
        shape_series.append({"shape": shape, "samples": len(per),
                             "iters_per_sample": float(iters[0]) if iters else None,
                             "stats_ms": stats(per, 4), "raw_sample_file": str(sf)})
single_shot = []
bench_log = out / "bench" / "bench.log"
if bench_log.exists():
    pat = re.compile(r"workflow_scheduler/(\w+):\s*([0-9.]+)(ns|µs|us|ms|s)\s")
    for line in bench_log.read_text(encoding="utf-8", errors="replace").splitlines():
        mm = pat.search(ANSI_RE.sub("", line))
        if not mm:
            continue
        val = float(mm.group(2))
        unit = mm.group(3)
        if unit == "ns":
            val /= 1e6
        elif unit in ("µs", "us"):
            val /= 1e3
        elif unit == "s":
            val *= 1000.0
        single_shot.append({"shape": mm.group(1), "submit_to_terminal_ms": round(val, 4)})
if pooled:
    apply(m_sched, stats(pooled, 4))
    m_sched["pooling_note"] = "指标级统计为三形状逐迭代耗时的合并样本（n=各形状样本数之和）；形状间不可直接比较，逐形状见 series"
else:
    m_sched["failure_reason"] = "零执行：bench 未产出任何 criterion 样本"
m_sched["series"] = shape_series
m_sched["single_shot_prints"] = single_shot
metrics["scheduling_overhead"] = m_sched
(out / "bench" / "scheduling_overhead.json").write_text(json.dumps(m_sched, ensure_ascii=False, indent=2), encoding="utf-8")

# ---- failure_rate ----
m_fail = metric("failure_rate", "ratio", "本次采样过程中全部被测调用（启动延迟 5 系列 + 工具调用系列）",
                "逐次调用的退出码 / 进程状态",
                "失败率 = 失败调用数 / 总调用数；stats 描述逐次调用的失败指示量（0/1），其 mean 即失败率",
                "总调用数 = 0 => executed=false；回归测试 rc != 0 记为步骤失败")
if total_calls > 0 and all_fail_flags:
    st = stats(all_fail_flags, 4)
    apply(m_fail, st)
    m_fail["total_calls"] = total_calls
    m_fail["failed_calls"] = failed_calls
    m_fail["failure_rate"] = round(failed_calls / total_calls, 6)
else:
    m_fail["failure_reason"] = "零执行：没有任何被测调用样本"
    m_fail["total_calls"] = total_calls
    m_fail["failed_calls"] = failed_calls
    m_fail["failure_rate"] = None

targets = passed = failed = ignored = result_lines = 0
reg_log = out / "regression" / "repo_wiki_test.log"
ANSI_RE = re.compile(r"\x1b\[[0-9;]*[A-Za-z]")
if reg_log.exists():
    for raw in reg_log.read_text(encoding="utf-8", errors="replace").splitlines():
        line = ANSI_RE.sub("", raw)
        if re.match(r"^\s*(Running|Doc-tests)\s", line):
            targets += 1
        mm = re.search(r"test result:\s*\w+\.\s*(\d+)\s+passed;\s*(\d+)\s+failed;\s*(\d+)\s+ignored", line)
        if mm:
            result_lines += 1
            passed += int(mm.group(1))
            failed += int(mm.group(2))
            ignored += int(mm.group(3))
m_fail["regression"] = {"command": "cargo test -p repo-wiki --no-fail-fast --jobs 2",
                        "exit_code": reg_rc, "wall_s": reg_dur, "targets": result_lines,
                        "result_lines": result_lines, "running_lines": targets,
                        "passed": passed, "failed": failed,
                        "ignored": ignored, "log": str(reg_log), "executed": result_lines > 0}
metrics["failure_rate"] = m_fail
(out / "regression" / "failure_rate.json").write_text(json.dumps(m_fail, ensure_ascii=False, indent=2), encoding="utf-8")

# ---- summary + report ----
failed_steps = [s["name"] for s in steps if not s["ok"]]
zero_exec = [k for k, m in metrics.items() if (not m["executed"]) and (not m["skipped_by_flag"])]
overall_ok = (not failed_steps) and (not zero_exec)

summary = {
    "schema_version": 1,
    "generated_at": __import__("datetime").datetime.now().astimezone().isoformat(),
    "run_count": metadata.get("run_count", 1),
    "overall_ok": overall_ok,
    "mode": {"quick": quick, "skip_build": skip_build, "n_per_series": n_per_series,
             "sampler_backend": sampler},
    "metadata": metadata,
    "steps": steps,
    "failed_steps": failed_steps,
    "zero_execution": zero_exec,
    "metrics": metrics,
    "threshold_policy": {
        "status": "待校准",
        "rule": "全部指标 threshold=null；本脚本绝不写 scripts/perf_thresholds.toml / scripts/gate_manifest.toml",
        "plan": "首跑采集 -> 观察期（连续多轮）-> 按 ADR-252 先例走「量级绊线 + CI 首跑收紧」后另立门禁",
    },
    "calibration_note": "无历史基线：本轮为首次采集，所有数值仅作基线登记，不作通过/失败判据",
}
(out / "summary.json").write_text(json.dumps(summary, ensure_ascii=False, indent=2), encoding="utf-8")

lines = []
lines.append("# L5 八项核心指标基线 — %s" % summary["generated_at"])
lines.append("")
lines.append("- 归档目录：`%s`" % out)
lines.append("- commit `%s` / branch `%s` / dirty files %s / run_count %s" %
             (metadata.get("commit"), metadata.get("branch"), metadata.get("dirty_files"), metadata.get("run_count")))
lines.append("- rustc `%s` / cargo `%s`" % (metadata.get("rustc"), metadata.get("cargo")))
lines.append("- 磁盘可用 %s GiB（预检阈值 %s GiB）" % (metadata.get("disk_free_gib"), metadata.get("min_free_gib")))
lines.append("- 被测二进制：`%s`（mtime=%s，bytes=%s）" % (metadata.get("cli_bin"), metadata.get("cli_bin_mtime"), metadata.get("cli_bin_bytes")))
lines.append("- 被测二进制 SHA256：`%s`" % metadata.get("cli_bin_sha256"))
_bbuild = metadata.get("cli_bin_build") or {}
lines.append("- 被测二进制构建命令：`%s`（profile=%s，rc=%s，wall=%ss，fresh=%s；不计入 build_time 统计）" %
             (_bbuild.get("command"), _bbuild.get("profile"), _bbuild.get("exit_code"),
              _bbuild.get("wall_s"), _bbuild.get("artifact_fresh")))
lines.append("- 采样前预热：每系列 k=%s 次，**不计入任何统计**（warmup 原始样本见 `<series>.warmup.csv`）" %
             metadata.get("warmup_per_series"))
lines.append("- 模式：quick=%s skip_build=%s n_per_series=%s sampler=%s" % (quick, skip_build, n_per_series, sampler))
lines.append("- **整体结果：%s**" % ("PASS" if overall_ok else "FAIL"))
lines.append("")
lines.append("## 阈值纪律")
lines.append("")
lines.append("- 全部 8 项指标 `threshold = null`、`threshold_status = 待校准`。")
lines.append("- 无历史基线：本轮为首次采集，数值仅作基线登记，**不作通过/失败判据**。")
lines.append("- 校准方案：首跑采集 → 观察期（连续多轮）→ 按 ADR-252 先例走「量级绊线 + CI 首跑收紧」，之后另立门禁。")
lines.append("- 本脚本**绝不**写 `scripts/perf_thresholds.toml` / `scripts/gate_manifest.toml`（那会把待校准值变成硬门）。")
lines.append("")
lines.append("## 八项指标")
lines.append("")
for k, m in metrics.items():
    lines.append("### %s" % k)
    lines.append("")
    lines.append("- 被测对象：%s" % m["measured_object"])
    lines.append("- 采样点位置：%s" % m["sample_point"])
    lines.append("- 采样方法：%s" % m["method"])
    lines.append("- 单位：%s" % m["unit"])
    lines.append("- 失败判据：%s" % m["failure_criterion"])
    lines.append("- executed：%s%s" % (m["executed"], "（显式跳过）" if m["skipped_by_flag"] else ""))
    if m["failure_reason"]:
        lines.append("- 失败原因：%s" % m["failure_reason"])
    lines.append("- 实测：n=%s min=%s median=%s p95=%s max=%s mean=%s" %
                 (m["n"], m["min"], m["median"], m["p95"], m["max"], m["mean"]))
    if m["p95_note"]:
        lines.append("- p95 说明：%s" % m["p95_note"])
    lines.append("- 阈值：null（%s）" % m["threshold_status"])
    lines.append("")
lines.append("## 步骤状态")
lines.append("")
lines.append("| step | ok | duration s | error |")
lines.append("|---|---|---:|---|")
for s in steps:
    lines.append("| %s | %s | %s | %s |" % (s["name"], s["ok"], s["duration_s"], s["error"]))
lines.append("")
if zero_exec:
    lines.append("## 零执行指标（不得记为通过）")
    lines.append("")
    for z in zero_exec:
        lines.append("- %s" % z)
    lines.append("")
lines.append("原始数据：`%s`" % out)
(out / "report.md").write_text("\n".join(lines), encoding="utf-8")

print()
print("产物目录: %s" % out)
if not overall_ok:
    print("RESULT: FAIL（failed_steps=%d zero_execution=%s；已保留全部已产出数据）" %
          (len(failed_steps), ",".join(zero_exec)))
    sys.exit(1)
print("RESULT: PASS（8 项指标全部 executed=true 且全部步骤 rc=0；阈值全部待校准）")
sys.exit(0)
PY
AGG_RC=$?

exit "$AGG_RC"
