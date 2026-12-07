#!/usr/bin/env bash
# run_l5_hnsw_scale.sh - L5 HNSW 重建规模证据一键复跑（Linux/macOS CI 侧）
#
# 与 scripts/run_l5_hnsw_scale.ps1 同口径：串行执行基准 / RSS / 不变式，
# 任一步失败整体非零退出但保留已产出数据；1M 档已算术否决，不提供入口。
#
# 用法：
#   bash scripts/run_l5_hnsw_scale.sh                 # 1K~20K + 10K RSS + 10K 不变式
#   bash scripts/run_l5_hnsw_scale.sh --full          # 追加 50K/100K 基准与 RSS、50K 不变式
#   bash scripts/run_l5_hnsw_scale.sh --skip-invariants
#   bash scripts/run_l5_hnsw_scale.sh --skip-rss
#
# 产物：tmp/l5-hnsw-scale-<timestamp>/（metadata.json / benchmark.log /
#       rss_*.json / invariants_*.log / criterion/ / summary.json / report.md）
#
# RSS 口径：GNU /usr/bin/time -v 的 "Maximum resident set size (kbytes)"；
# macOS 无该参数时退化为不采 RSS 并在 summary 标 SKIP（不伪造数值）。

set -uo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$REPO_ROOT" || exit 2

FULL=0
INCLUDE_100K=0
SKIP_BENCH=0
SKIP_RSS=0
SKIP_INVARIANTS=0
RSS_RUNS="${RSS_RUNS:-3}"
SCALE_CASE=""

for arg in "$@"; do
    case "$arg" in
        --full) FULL=1 ;;
        --include-100k) INCLUDE_100K=1 ;;
        --scale-case) shift_next=1 ;;
        --scale-case=*) SCALE_CASE="${arg#*=}" ;;
        --skip-bench) SKIP_BENCH=1 ;;
        --skip-rss) SKIP_RSS=1 ;;
        --skip-invariants) SKIP_INVARIANTS=1 ;;
        *)
            if [ "${shift_next:-0}" -eq 1 ]; then
                SCALE_CASE="$arg"; shift_next=0
            else
                echo "unknown argument: $arg" >&2; exit 2
            fi
            ;;
    esac
done
case "$SCALE_CASE" in
    ""|single_flight|write_during_build|deadline_cancelled|storm_degrade|storm_fail_closed|recall_quality) ;;
    *) echo "invalid --scale-case: $SCALE_CASE" >&2; exit 2 ;;
esac

export TMP="$REPO_ROOT/tmp"
export TEMP="$TMP"
export RUST_MIN_STACK="${RUST_MIN_STACK:-33554432}"
export CARGO_INCREMENTAL=0
export CARGO_PROFILE_DEV_DEBUG=0
mkdir -p "$TMP"

STAMP="$(date +%Y%m%d-%H%M%S)"
OUT_DIR="$TMP/l5-hnsw-scale-$STAMP"
mkdir -p "$OUT_DIR/rss"

FAILED=0
STEPS_FILE="$OUT_DIR/steps.tsv"
: > "$STEPS_FILE"

log_step() { printf '\n=== %s ===\n' "$1"; }

run_step() {
    local name="$1" logfile="$2"; shift 2
    local started duration rc
    started="$(date +%s)"
    log_step "$name"
    "$@" 2>&1 | tee "$logfile"
    rc=${PIPESTATUS[0]}
    duration=$(( $(date +%s) - started ))
    printf '%s\t%s\t%s\n' "$name" "$rc" "$duration" >> "$STEPS_FILE"
    if [ "$rc" -ne 0 ]; then
        FAILED=1
        echo "[FAIL] $name (exit=$rc, ${duration}s)；保留数据并继续独立步骤" >&2
    else
        echo "[ OK ] $name (${duration}s)"
    fi
    return "$rc"
}

# ---- 0. 元数据 -------------------------------------------------------------
COMMIT="$(git rev-parse HEAD)"
BRANCH="$(git rev-parse --abbrev-ref HEAD)"
DIRTY="$(git status --porcelain | wc -l | tr -d ' ')"
{
    echo "{"
    echo "  \"commit\": \"$COMMIT\","
    echo "  \"branch\": \"$BRANCH\","
    echo "  \"dirty_files\": $DIRTY,"
    echo "  \"cpu_logical\": $(getconf _NPROCESSORS_ONLN 2>/dev/null || echo 0),"
    echo "  \"memory_total_kib\": $(awk '/MemTotal/ {print $2}' /proc/meminfo 2>/dev/null || echo 0),"
    echo "  \"disk_free_kib\": $(df -Pk "$REPO_ROOT" | awk 'NR==2 {print $4}'),"
    echo "  \"rustc\": \"$(rustc --version 2>&1)\","
    echo "  \"cargo\": \"$(cargo --version 2>&1)\","
    echo "  \"profile\": \"test (unoptimized, debug=0) for RSS/invariants; criterion bench for timings\","
    echo "  \"full\": $([ "$FULL" -eq 1 ] && echo true || echo false),"
    echo "  \"rss_runs\": $RSS_RUNS,"
    echo "  \"started_at\": \"$(date -Iseconds)\""
    echo "}"
} > "$OUT_DIR/metadata.json"

# ---- 1. 编译（与运行解耦）---------------------------------------------------
if [ "$SKIP_RSS" -eq 0 ] || [ "$SKIP_INVARIANTS" -eq 0 ]; then
    if ! run_step "build-test-binaries" "$OUT_DIR/build-tests.log" \
        cargo test -p repo-wiki --test hnsw_rebuild_rss_probe --test hnsw_rebuild_scale --no-run --jobs 2; then
        echo "编译失败：跳过 RSS/不变式步骤" >&2
        SKIP_RSS=1
        SKIP_INVARIANTS=1
    fi
fi

# ---- 2. criterion 基准 ------------------------------------------------------
if [ "$SKIP_BENCH" -eq 0 ]; then
    if [ "$FULL" -eq 1 ]; then export CHIMERA_HNSW_REBUILD_BENCH_FULL=1; else export CHIMERA_HNSW_REBUILD_BENCH_FULL=0; fi
    run_step "criterion-bench" "$OUT_DIR/benchmark.log" \
        cargo bench -p repo-wiki --bench hnsw_rebuild_scale --jobs 2
    if [ -d "target/criterion/hnsw_rebuild_scale" ]; then
        cp -R "target/criterion/hnsw_rebuild_scale" "$OUT_DIR/criterion"
    fi
fi

# ---- 3. RSS（每档独立进程 × RSS_RUNS）---------------------------------------
if [ "$SKIP_RSS" -eq 0 ]; then
    PROBE_EXE="$(find target/debug/deps -maxdepth 1 -type f -name 'hnsw_rebuild_rss_probe-*' -perm -111 2>/dev/null | head -n1)"
    if [ -z "$PROBE_EXE" ]; then
        echo "[FAIL] 找不到 hnsw_rebuild_rss_probe 可执行文件" >&2
        FAILED=1
    else
        RSS_TIERS=(10000)
        if [ "$FULL" -eq 1 ]; then RSS_TIERS+=(50000); fi
        if [ "$INCLUDE_100K" -eq 1 ]; then RSS_TIERS+=(100000); fi
        if /usr/bin/time -v true >/dev/null 2>&1; then
            for n in "${RSS_TIERS[@]}"; do
                for run in $(seq 1 "$RSS_RUNS"); do
                    name="hnsw_s${n}_r${run}"
                    logfile="$OUT_DIR/rss_$name.log"
                    started="$(date +%s)"
                    log_step "rss-$name"
                    CHIMERA_L5_RSS_N="$n" /usr/bin/time -v \
                        "$PROBE_EXE" --ignored --exact rebuild_rss_probe --nocapture --test-threads=1 \
                        > >(tee "$logfile") 2>&1
                    rc=$?
                    duration=$(( $(date +%s) - started ))
                    printf '%s\t%s\t%s\n' "rss-$name" "$rc" "$duration" >> "$STEPS_FILE"
                    peak_kib="$(grep 'Maximum resident set size' "$logfile" | awk '{print $NF}' | tail -n1)"
                    printf '{"name":"%s","tier":%s,"run":%s,"peak_rss_kib":%s,"duration_s":%s,"exit_code":%s}\n' \
                        "$name" "$n" "$run" "${peak_kib:-null}" "$duration" "$rc" \
                        > "$OUT_DIR/rss/rss_$name.json"
                    [ "$rc" -ne 0 ] && FAILED=1
                done
            done
        else
            echo "[SKIP] 当前平台无 GNU /usr/bin/time -v：RSS 未采集（不伪造数值）" | tee "$OUT_DIR/rss/SKIP.txt"
        fi
    fi
fi

# ---- 4. 不变式规模档 --------------------------------------------------------
if [ "$SKIP_INVARIANTS" -eq 0 ]; then
    TIERS=(10k)
    if [ "$FULL" -eq 1 ]; then TIERS+=(50k); fi
    if [ "$INCLUDE_100K" -eq 1 ]; then TIERS+=(100k); fi
    export CHIMERA_L5_SCALE_CASE="$SCALE_CASE"
    for tier in "${TIERS[@]}"; do
        run_step "invariants-$tier" "$OUT_DIR/invariants_$tier.log" \
            cargo test -p repo-wiki --test hnsw_rebuild_scale --jobs 2 -- \
            --ignored --nocapture --test-threads=1 --exact "rebuild_scale_${tier}_all_invariants"
    done
    if [ "$INCLUDE_100K" -eq 0 ]; then
        echo "[SKIP] 100K 不变式默认不跑：显式 --include-100k（建议 CHIMERA_TEST_AVAILABLE_MEM_MIB=4096）"
    fi
fi

# ---- 5. 汇总 ----------------------------------------------------------------
{
    echo "# L5 HNSW 重建规模证据 — $STAMP"
    echo
    echo "- commit: \`$COMMIT\`；dirty files: $DIRTY"
    echo
    echo "## 步骤状态"
    echo
    echo "| step | exit | duration s |"
    echo "|---|---:|---:|"
    while IFS=$'\t' read -r name rc duration; do
        echo "| $name | $rc | $duration |"
    done < "$STEPS_FILE"
    echo
    echo "## RSS（GNU time，KiB）"
    echo
    for f in "$OUT_DIR"/rss/rss_*.json; do
        [ -e "$f" ] || continue
        echo "- $(basename "$f"): $(cat "$f")"
    done
    echo
    echo "## 显式跳过（不得记为通过）"
    echo "- 1M：算术否决（峰值估算 9.12 GB，x2.0 = 18.25 GB > 15.19 GiB 总内存）"
    [ "$FULL" -eq 0 ] && echo "- 50K/100K benchmark+RSS 与 50K 不变式：需 --full"
    echo "- 100K 不变式：仅手动，需 >=8 GiB 独占机器"
    echo
    echo "原始数据：\`$OUT_DIR\`"
} > "$OUT_DIR/report.md"

# summary.json：优先用 python3 聚合（若可用），否则仅落 steps TSV 与 report.md。
if command -v python3 >/dev/null 2>&1; then
    python3 - "$OUT_DIR" <<'PY'
import json, pathlib, sys
out = pathlib.Path(sys.argv[1])
steps = []
for line in (out / "steps.tsv").read_text(encoding="utf-8").splitlines():
    name, rc, dur = line.split("\t")
    steps.append({"name": name, "ok": rc == "0", "exit": int(rc), "duration_s": int(dur)})
rss = []
for p in sorted((out / "rss").glob("rss_*.json")):
    rss.append(json.loads(p.read_text(encoding="utf-8")))
bench = []
for p in (out / "criterion").rglob("estimates.json"):
    tier = p.parent.parent.name
    if tier.isdigit():
        j = json.loads(p.read_text(encoding="utf-8"))
        m = j["median"]
        bench.append({"tier": int(tier), "median_ms": round(m["point_estimate"] / 1e6, 1),
                      "ci_low_ms": round(m["confidence_interval"]["lower_bound"] / 1e6, 1),
                      "ci_high_ms": round(m["confidence_interval"]["upper_bound"] / 1e6, 1)})
bench = sorted({b["tier"]: b for b in bench}.values(), key=lambda b: b["tier"])
meta_path = out / "metadata.json"
summary = {"schema_version": 1,
           "metadata": json.loads(meta_path.read_text(encoding="utf-8")),
           "steps": steps, "benchmark": bench, "rss": rss,
           "skipped": ["1M: arithmetic veto", "100K invariants: manual only"]}
(out / "summary.json").write_text(json.dumps(summary, ensure_ascii=False, indent=2), encoding="utf-8")
PY
fi

echo
echo "产物目录: $OUT_DIR"
if [ "$FAILED" -ne 0 ]; then
    echo "RESULT: FAIL（已保留数据；按上方 [FAIL] 步骤排查）"
    exit 1
fi
echo "RESULT: PASS（所有已执行步骤 rc=0；跳过项见 report.md）"
exit 0
