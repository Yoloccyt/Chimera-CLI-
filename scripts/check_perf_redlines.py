#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""性能红线与 bench 清单门禁 —— 单一逻辑实现 (ADR-159 / ADR-161 配套治理工具)。

用法: python scripts/check_perf_redlines.py <mode> [选项]

  lint        Part 1: 11 条红线的存在性静态检查 (文件 / fn / 阈值标记 = 32 子检查)
  inventory   Part 3: crates/*/benches/*.rs 三态清单门 (gated/registered/dev-only) + STALE
  invariants  数据表自证: 阈值键集对等、兜底债棘轮、CI 执行清单与 run_bench 表对等 (I7)
  thresholds  解析 target/criterion/**/new/estimates.json 并断言 [thresholds_ns] 在册阈值
  compare     双跑比对 CI 落盘阈值断言(--legacy-out)与同轮新鲜重算, 逐键必须一致
              (W4a 起左源从 heredoc 迁移为 thresholds 模式的 tee 落盘输出)
  slo         Part 2: 实跑 criterion bench 并对 80% 红线断言 (需 cargo bench)
  redline     Part 2b: 实跑 [[redline_exec]] 的 bench 条目并按 assert_ns 断言
  ignored     #[ignore] 测试归属登记门 (slo-blocking/slo-daily/unignore/manual-only)
  emit-ignored 打印尚未登记的 #[ignore] 测试行（供登记表增量维护）
  emit-slo-filter 从归属清单生成 slo-blocking 集(A1 阻塞门)的 nextest -E 过滤器表达式
  emit-slo-daily-filter 从归属清单生成 slo-daily 集(A2 每日观测门)的同一形式表达式
  all         lint + inventory + invariants + ignored (= --static-only, CI 阻塞门用)
  --selftest  夹具注入: 证明门"有牙齿"(未登记必红 / 幽灵登记必红 / 干净集必绿)

选项:
  --criterion-dir PATH  criterion 根 (默认 target/criterion)
  --legacy-out PATH     compare 模式读入的 CI 阈值断言 stdout 文件
  --emit-verdict-json PATH  compare 模式把逐键一致判定落盘为该 JSON 文件；
                        缺省读取环境变量 CHIMERA_PERF_VERDICT_JSON（W4a 观测位产物）
  --json                thresholds 模式输出机器可读结果 (供双跑比对使用)
  --strict              thresholds 模式把关键词匹配歧义与零匹配幽灵键也算作失败

WHY 存在这个文件:
  2026-08-31 第四轮冗余审计 F-R4-01 发现: 本门禁原有 .ps1(429 行) + .sh(246 行)
  两份手写实现, 且 **CI 中零真实调用**(唯一命中是 bench_check.yml 的一句注释)。
  同一规则维护两份的漂移已有前科 (check_dependency_rules.sh 停在 38 crate 导致
  依赖铁律 job 实测 EXIT=1)。故本文件是唯一逻辑实现, .ps1/.sh 退化为薄包装,
  表体全部外置到 perf_redlines.toml / perf_thresholds.toml / bench_inventory_freeze.txt。

棘轮与防腐语义:
  - [STALE]  登记表里有、盘上没有 -> FAIL (清单自身要防腐)
  - [UNKNOWN] 盘上有、登记格里没有 -> FAIL (新增/忘登记的 bench 必被捕获)
  - [RATCHET] 兜底债 (calibration_pending) 只减不增
  - [SKIP-GHOST] thresholds 键在 criterion 树中零匹配 -> 默认 advisory (可见不致命),
                --strict 下计入 FAIL (C-07/D6: 门禁噪声不作默认阻塞, 可见性不打折)

退出码: 0=通过 / 1=至少一条违反 / 2=用法或环境错误(判据未真正运行)
  ★ F18: rc 是**状态**, 不是计数器。违规条数只出现在 stdout 载荷里
    (`RESULT: FAIL (2/20 …)`、`VERDICT: … (failing_submodes=[…])`)。
    归一化前本脚本把条数直接当 rc 返回, 于是"2 条违规"会撞上方言里
    **2 = 不可判定** 这个不同含义的码 —— 收口清单会把一条确定的红记成"状态未知"。
  ★ F29: 未知旗标不再静默降级成"跑默认模式", 而是拒绝并退 2。
  ★ F30: 未捕获异常退 2 而非 1（守卫在 scripts/gate_rc.py, 全仓门共用一份）
      —— 崩溃=判据没跑完, 不是"跑过且红"。
    (实测: 一次 TypeError 让 python 以 1 退出, 在 0/1/2 方言里那就是确定的红。)
  ★ F31: 标签与码必须一致 —— 所有退 2 的路径都打 [UNDECIDABLE] 而非 [FAIL]。
    靠 grep [FAIL] 找红的人若被 [FAIL]+rc2 误导, "根本没跑"会被当成"跑了且红"。
判据输出行全部 ASCII, 规避 Windows 控制台 GBK 陷阱 (项目脚本约定)。
唯一例外: `--help` 打印本 docstring(含中文), 需要时设 PYTHONIOENCODING=utf-8。
"""

import json
import os
import re
import sys

try:
    import tomllib
except ImportError:  # pragma: no cover - 环境门槛, 非业务分支
    print("[UNDECIDABLE] check_perf_redlines.py requires python >= 3.11 (tomllib)")
    sys.exit(2)

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.normpath(os.path.join(HERE, ".."))
REDLINES_PATH = os.path.join(HERE, "perf_redlines.toml")
THRESHOLDS_PATH = os.path.join(HERE, "perf_thresholds.toml")
BENCH_FREEZE_PATH = os.path.join(HERE, "bench_inventory_freeze.txt")
IGNORED_FREEZE_PATH = os.path.join(HERE, "ignored_test_inventory_freeze.txt")
# I7 的比对对象: CI 侧真实执行 bench 的清单所在 workflow
BENCH_WORKFLOW_PATH = os.path.join(ROOT, ".github", "workflows", "bench_check.yml")
# I11 的比对对象: 红线/SLO 的**实跑**工作流（mode_slo + mode_redline 的 CI 调用者）
PERF_EXEC_WORKFLOW_PATH = os.path.join(ROOT, ".github", "workflows", "perf_redline.yml")
# RL-05/06 的 nextest 执行归属（slo.yml 的 -E 过滤器）
SLO_WORKFLOW_PATH = os.path.join(ROOT, ".github", "workflows", "slo.yml")
# selftest 的 inv_rc 会临时替换上面的全局来中和 I7；用它判别「这次跑的是不是真文件」，
# 从而让 I10/I12 的「两份 dict 必须存在」只在真文件上强制（合成夹具无 dict 属正常）。
_REAL_BENCH_WORKFLOW_PATH = BENCH_WORKFLOW_PATH

# criterion 单位 -> 秒的乘数。三态微符号 (U+00B5 / U+03BC / ASCII u) 必须兼容:
# criterion 以 UTF-8 输出 "µs", 若宿主按 GBK 解码会得到 "μs"(U+03BC), 而老脚本
# 只认 "us" -> 落入 else 分支按 ms 处理, 造成 1000 倍误判 (check_perf_redlines.sh
# :178-182 的实测缺陷, 本表是其在 py 侧的归零点)。
UNIT_TO_SEC = {
    "ps": 1e-12,  # 皮秒: criterion 对 <1 ns 的值独立渲染为 ps (2026-10-02 实测 immune_probe readonly 组)
    "ns": 1e-9,
    "us": 1e-6,
    "\u00b5s": 1e-6,  # µ MICRO SIGN
    "\u03bcs": 1e-6,  # μ GREEK SMALL LETTER MU
    "ms": 1e-3,
    "s": 1.0,
}


def load_toml(path):
    """读取 TOML 并容忍 UTF-8 BOM (同 check_crate_reachability.py 的口径)。"""
    if not os.path.exists(path):
        print(f"[UNDECIDABLE] missing data file: {os.path.relpath(path, ROOT)}")
        sys.exit(2)
    with open(path, "rb") as fh:
        return tomllib.loads(fh.read().decode("utf-8-sig"))


def _read_text(path):
    """读取 UTF-8(-BOM) 文本；缺文件返回空串（由调用方决定如何判定）。"""
    if not os.path.exists(path):
        return ""
    with open(path, encoding="utf-8-sig") as fh:
        return fh.read()


def read_pipe_table(path):
    """解析 `crate|key|state|reason` 登记表; 返回 {(crate, key): (state, reason)}。

    行格式固定 4 字段 (reason 内允许再出现 '|', 原样保留); 缺文件返回空表,
    由各 mode 自行决定"清单不存在"是 FAIL 还是容忍。
    """
    rows = {}
    if not os.path.exists(path):
        return rows
    with open(path, encoding="utf-8-sig") as fh:
        for raw in fh:
            line = raw.strip()
            if not line or line.startswith("#"):
                continue
            parts = [p.strip() for p in line.split("|")]
            if len(parts) < 4:
                print(f"[UNDECIDABLE] malformed row in {os.path.basename(path)}: {line}")
                print("       expected: crate|key|state|reason")
                sys.exit(2)
            state, reason = parts[2], "|".join(parts[3:])
            rows[(parts[0], parts[1])] = (state, reason)
    return rows


# --------------------------------------------------------------------------- 清单枚举
def bench_inventory():
    """枚举 crates/*/benches/*.rs -> [(crate, bench_stem, 相对路径)]。

    相对路径统一用 '/' 分隔, 与 perf_redlines.toml 的 file 字段可直接比对
    (PowerShell 侧原实现用 Substring + -replace '\\','/' 做同一件事)。
    """
    crates_dir = os.path.join(ROOT, "crates")
    out = []
    for crate in sorted(os.listdir(crates_dir)):
        benches = os.path.join(crates_dir, crate, "benches")
        if not os.path.isdir(benches):
            continue
        for dirpath, _dirs, files in os.walk(benches):
            for name in sorted(files):
                if not name.endswith(".rs"):
                    continue
                rel = os.path.relpath(os.path.join(dirpath, name), ROOT).replace(os.sep, "/")
                out.append((crate, name[:-3], rel))
    return out


def classify(inv, redlines, thresholds_doc, freeze):
    """把每个 bench 文件归入四态, 判定序与语义与退役中的 .ps1 Part 3 完全一致。

    gated      <- perf_redlines.toml 的 redline.file 或 slo.(crate,bench_file)
    registered <- perf_thresholds.toml 的 [[run_bench]] (即 CI 真实执行清单)
    dev-only   <- bench_inventory_freeze.txt 显式登记
    unknown    <- 以上皆非 -> FAIL
    """
    part1_files = {r["file"] for r in redlines.get("redline", [])}
    part2_pairs = {(s["crate"], s["bench_file"]) for s in redlines.get("slo", [])}
    reg_pairs = {(rb["crate"], rb["bench"]) for rb in thresholds_doc.get("run_bench", [])}

    states = []
    for crate, stem, rel in inv:
        if rel in part1_files or (crate, stem) in part2_pairs:
            state = "gated"
        elif (crate, stem) in reg_pairs:
            state = "registered"
        elif (crate, stem) in freeze:
            state = "dev-only"
        else:
            state = "unknown"
        states.append((crate, stem, rel, state))
    return states, part1_files, part2_pairs, reg_pairs


# --------------------------------------------------------------------------- Part 1
def mode_lint(redlines):
    """11 条红线 x (文件 / fn / 阈值标记)。阈值标记为空的 spec-only 红线记 WARN。"""
    print("=== Part 1: static red-line existence lint ===")
    fails = warns = executed = 0
    for rl in redlines.get("redline", []):
        path = os.path.join(ROOT, rl["file"])
        print(f"\n  [{rl['id']}] {rl['name']}")
        exists = os.path.isfile(path)
        executed += 1
        if not _check(f"{rl['id']}.1 file exists ({rl['file']})", exists):
            fails += 1
            print("         skip fn/threshold checks (file missing)")
            continue
        with open(path, encoding="utf-8-sig", errors="replace") as fh:
            content = fh.read()
        executed += 1
        if not _check(f"{rl['id']}.2 function 'fn {rl['func']}' exists",
                      f"fn {rl['func']}" in content):
            fails += 1
        if rl["threshold"]:
            executed += 1
            if not _check(f"{rl['id']}.3 threshold marker '{rl['threshold']}' exists",
                          rl["threshold"] in content):
                fails += 1
        else:
            warns += 1
            print(f"  [WARN] {rl['id']}.3 threshold marker: spec-only red line, "
                  "no in-code assertion")
    print(f"\n  summary: {executed - fails}/{executed} sub-checks passed, {warns} warn")
    return rc_from_findings(fails)


def _check(name, ok):
    print(f"  [{'PASS' if ok else 'FAIL'}] {name}")
    return ok


def _read_subtree_text(rel_parts, skip_names=()):
    """Concatenate every `.rs` under a src subtree, in stable path order.

    WHY a subtree and not a file: source files get split by refactor waves
    (L1-D-2b split `shard.rs` into `shard/{mod,queue,tests}.rs`). A gate that
    hardcodes one filename reports "instrument broken" when the real change was
    structural -- that is a false red, and false reds train people to ignore
    the gate. Reading the whole subtree makes the invariant split-proof while
    keeping the same regex contract.
    """
    root_dir = os.path.join(ROOT, *rel_parts)
    if not os.path.isdir(root_dir):
        raise OSError("missing subtree: %s" % os.path.join(*rel_parts))
    chunks = []
    for dirpath, _dirs, names in os.walk(root_dir):
        for name in sorted(names):
            if not name.endswith(".rs") or name in skip_names:
                continue
            with open(os.path.join(dirpath, name),
                      encoding="utf-8", errors="ignore") as fh:
                chunks.append(fh.read())
    if not chunks:
        raise OSError("no .rs under %s" % os.path.join(*rel_parts))
    return "\n".join(chunks)


# --------------------------------------------------------------------------- Part 3
def slo_ghosts(redlines):
    """列出 `[slo]` 里"阈值键还在、它测的 bench 文件已消失"的条目（`crate/stem`）。

    WHY 单列成函数：这条判据既要供 mode_inventory 打 advisory，又要被 selftest 的
      正向/特异度夹具直接复用；抄两份就又是 F66 的"同构靠人工维持"。
    """
    out = []
    for e in redlines.get("slo", []):
        crate, raw = e.get("crate") or "", (e.get("bench_file") or "")
        stem = raw[:-3] if raw.endswith(".rs") else raw
        stem = stem.replace("\\", "/").rstrip("/").split("/")[-1]
        if not crate or not stem:
            out.append(f"{crate or '<no-crate>'}/<malformed:{raw or 'no bench_file'}>")
            continue
        cands = (os.path.join(ROOT, "crates", crate, "benches", f"{stem}.rs"),
                 os.path.join(ROOT, "crates", crate, raw))
        if not any(os.path.isfile(c) for c in cands):
            out.append(f"{crate}/{stem}")
    return sorted(set(out))


def mode_inventory(redlines, thresholds_doc, freeze):
    """三态清单门 + 反向 STALE 检查 (登记表有、盘上没有 -> FAIL)。"""
    print("=== Part 3: bench inventory completeness gate ===")
    inv = bench_inventory()
    states, _p1, _p2, reg_pairs = classify(inv, redlines, thresholds_doc, freeze)
    counts = {"gated": 0, "registered": 0, "dev-only": 0, "unknown": 0}
    fails = 0
    on_disk = set()
    for crate, stem, _rel, state in states:
        counts[state] += 1
        on_disk.add((crate, stem))
        if state == "unknown":
            fails += 1
            print(f"  [FAIL] inventory unknown    {crate}/{stem} "
                  "- register it as run_bench or add to bench_inventory_freeze.txt")
        else:
            print(f"  [PASS] inventory {state:<10} {crate}/{stem}")

    # 反向防腐: registered / dev-only 条目指向已消失的文件时必红。
    # WHY: 只查"盘上有无登记"是单向的; 删 bench 不删登记会让清单虚胖
    #      (check_crate_reachability.py 的 [STALE] 同款语义)。
    for pair in sorted(reg_pairs - on_disk):
        fails += 1
        print(f"  [STALE] registered entry has no bench file: {pair[0]}/{pair[1]}")
    for pair in sorted(set(freeze) - on_disk):
        fails += 1
        print(f"  [STALE] dev-only entry has no bench file: {pair[0]}/{pair[1]}")

    # 反向防腐之二: 同一 (crate, bench) 不得既登记 dev-only 又已被守护。
    # WHY (2026-09-21, F63): classify() 的判定序 gated -> registered -> dev-only 是"先到先得",
    #   所以"dev-only 行 + 受守护"这种双重声明既不落 unknown 也不落 STALE —— 门全绿,
    #   而**读表**判定"该 bench 无 SLO"的人必然得到假阴性(实测 event-bus/bus_bench 一边写
    #   dev-only、一边有 run_bench 行 + thresholds_ns 键 + 3 个 path_keywords)。
    #   表头自订约定"删除一行 = 该 bench 升格为受门禁守护" => 这类行是升格时漏撤的旧账。
    shadowed = sorted((crate, stem) for crate, stem, _rel, state in states
                      if state in ("gated", "registered") and (crate, stem) in freeze)
    for crate, stem in shadowed:
        fails += 1
        print(f"  [SHADOW] dev-only row shadowed by a guarding mechanism: {crate}/{stem} "
              f"- delete the row (this bench is already guarded)")

    # 观测面（advisory，不改 rc）：`[slo]` 是三张 bench 表里唯一没有存在性反查的那张。
    # WHY (2026-09-22, F60)：删 crate 时 `[run_bench]` 与 dev-only 两侧都会被 [STALE] 抓到，
    #   但 `[slo]` 的一条阈值键若指向已消失的 bench，classify() 根本看不见它（slo 不参与盘上枚举）
    #   ⇒ 既不记 gated 也不报错，只**静默抬高 I5 的 slo 计数**。实测今天 7 条 slo 里 1 条
    #   正是这种幽灵（auto-dpo/rhi_judge），而 I5 判据是 `n_slo >= 7` ⇒ 门禁当前的"绿"
    #   由这条幽灵撑着。直接判红会让清理"改完更红"，所以先按 advisory 落地
    #   （rc 中立、CI 日志可见）。2026-09-25 已原子收口 4 引用面（bench_check.yml 的
    #   run_bench/thresholds/path_keywords 三处 + perf_redlines.toml [[slo]]），ghost 消失、
    #   advisory 自然不再触发；I5 floor 同步校准 7→6（诚实值，见下 I5 注释）。
    ghosts = slo_ghosts(redlines)
    for g in ghosts:
        print(f"  [SLO-GHOST] advisory (not counted): [slo] entry whose bench file is gone: {g}")

    print(f"\n  counts: total={len(states)} gated={counts['gated']} "
          f"registered={counts['registered']} dev-only={counts['dev-only']} "
          f"unknown={counts['unknown']}")
    if fails:
        print(f"  RESULT: FAIL ({fails} finding(s))")
    else:
        print("  RESULT: PASS (every bench explicitly guarded)")
    return rc_from_findings(fails)


# --------------------------------------------------------------------------- 自证
def mode_invariants(redlines, thresholds_doc, freeze):
    """数据表自身的不变式 —— 把原先靠注释维持的"两表同步"变成机械断言。"""
    print("=== Data-table self-assertions ===")
    fails = 0
    thr = thresholds_doc.get("thresholds_ns", {})
    kw = thresholds_doc.get("path_keywords", {})
    ratchet = thresholds_doc.get("ratchet", {})

    # I1 阈值键集 == 关键词键集 (原实测 36/36)
    missing_kw = set(thr) - set(kw)
    missing_thr = set(kw) - set(thr)
    if _check(f"I1 thresholds_ns keys == path_keywords keys ({len(thr)}/{len(kw)})",
              not missing_kw and not missing_thr):
        pass
    else:
        fails += 1
        for k in sorted(missing_kw):
            print(f"         no path_keywords entry for threshold key: {k}")
        for k in sorted(missing_thr):
            print(f"         no thresholds_ns entry for keyword key: {k}")

    # I2 关键词互为子串的重叠对数只减不增 (F-R4-04 的棘轮化)
    overlaps = keyword_overlaps(kw)
    baseline = ratchet.get("max_keyword_overlaps")
    if baseline is None:
        fails += 1
        print(f"  [FAIL] I2 ratchet baseline missing; pin "
              f"max_keyword_overlaps = {len(overlaps)} in [ratchet]")
    elif not _check(f"I2 keyword substring overlaps {len(overlaps)} <= {baseline}",
                    len(overlaps) <= int(baseline)):
        fails += 1
        for a, b in overlaps:
            print(f"         overlap: {a} in {b}")

    # I3 registered 双向等价 (由 inventory 的 STALE 检查覆盖, 此处断言集合非空)
    # 身份 = (crate, bench, alias): 同一 bench 允许多个 filter 分组（各用独立 alias），
    # 旧的 (crate, bench) 集合会把它们折叠成一条，令分组增删不可见。
    reg_pairs = {(rb["crate"], rb["bench"], rb.get("alias", ""))
                 for rb in thresholds_doc.get("run_bench", [])}
    if not _check(f"I3 run_bench list non-empty and triple-unique ({len(reg_pairs)})",
                  reg_pairs):
        fails += 1

    # I7 CI 执行清单 == [[run_bench]] 表 (把 bench_check.yml 的"人工同步注释"变成机器断言)
    ci_problems = ci_runbench_sync(BENCH_WORKFLOW_PATH, thresholds_doc.get("run_bench", []))
    if not _check(f"I7 bench_check.yml run_bench lines == [[run_bench]] table "
                  f"({len(reg_pairs)} pairs)", not ci_problems):
        fails += 1
        for p in ci_problems:
            print(f"         {p}")

    # I9 heredoc THRESHOLDS_NS 键集 == [[thresholds_ns]] 键集 (R2 M44 的根修)
    # WHY 与 I7 同一个形式: 两者都是「CI 自己那份表 vs 登记处」的双源对拍。
    # 先证提取本身有东西可提取, 否则「没找到 dict」会被当成「无分歧」而静默放行。
    thr_keys = set(thr)
    th_problems = ci_threshold_key_sync(BENCH_WORKFLOW_PATH, thr_keys)
    if not _check(f"I9 bench_check.yml heredoc keys == [[thresholds_ns]] keys "
                  f"({len(thr_keys)} keys; dict found={ci_threshold_dict_present(BENCH_WORKFLOW_PATH)})",
                  not th_problems):
        fails += 1
        for p in th_problems:
            print(f"         {p}")

    # I10/I12 双源对拍（ADR-235 S1）：I9 只覆盖 THRESHOLDS_NS 键集，而「阈值到底有没有
    # 被断言」取决于关键词能否命中 —— hnsw_tiered 缺关键词时阈值空转，I9 却全程绿。
    # I12 补的另一半：只比键集时，把 CI 一侧数值改宽（或只改 TOML）无人看得见。
    # 前置「两份 dict 都在」只在真文件上强制：selftest 的 inv_rc 会用「只有 run_bench
    # 行」的合成 workflow 临时替换全局来中和 I7，那种文件没有 dict 属正常。
    # 合流裁决（2026-11-14，两侧检查一道不删）：HEAD 侧 I10 = heredoc PATH_KEYWORDS 键集
    # vs [[path_keywords]]（单对），I11 = 性能契约可执行性（ADR-278；perf_redlines.toml /
    # perf_thresholds.toml / perf_redline.yml 三处已按 I11 登记）；feat 侧 I10 = 三表键集
    # 对拍（严格包含 HEAD 那一对），I11 = heredoc 阈值「值」对拍。取并集：I10 用 feat 的
    # 三表对拍，值对拍顺延为 I12（I11 号位让给已登记三处的 ADR-278 判据），HEAD 的 I11 原号保留。
    # W4a（heredoc 表体删除后收敛，P9 病灶两起实害）：CI 阈值断言已切流 py 核单一
    # 实现，I9/I10/I12 的 heredoc 对拍面随之退役。前置断言从「两份 dict 必须都在」
    # 改为成对语义：双缺 = 删除后的稳态（放行，ci_table_sync 自然中性）；双在 =
    # heredoc 仍在的旧稳态（全量对拍继续）；单缺 = 删除不完整的半态 —— 与
    # hnsw_tiered「有阈值没关键词」同形状的假绿口子，必红。
    _th_dict_present = ci_threshold_dict_present(BENCH_WORKFLOW_PATH)
    _pk_dict_present = ci_pathkeywords_dict_present(BENCH_WORKFLOW_PATH)
    if (BENCH_WORKFLOW_PATH == _REAL_BENCH_WORKFLOW_PATH
            and _th_dict_present != _pk_dict_present):
        fails += 1
        _check("I10/I12 preconditions: heredoc dicts present as a pair "
               "or absent as a pair", False)
    pk_problems, value_problems = ci_table_sync(BENCH_WORKFLOW_PATH, thr, kw)
    if not _check("I10 heredoc PATH_KEYWORDS keys == heredoc THRESHOLDS_NS keys == TOML keys",
                  not pk_problems):
        fails += 1
        for p in pk_problems:
            print(f"         {p}")

    # I12 heredoc 阈值「值」逐键 == [[thresholds_ns]]（原 feat 侧 I11，见上合流裁决）
    if not _check(f"I12 heredoc threshold values == [[thresholds_ns]] values ({len(thr)} keys)",
                  not value_problems):
        fails += 1
        for p in value_problems:
            print(f"         {p}")

    # I11 性能契约可执行性（ADR-278）: 每条 redline/slo 必须有运行期执行面或显式豁免。
    # WHY: [[redline]] 的静态 lint 只证明「文件/fn/阈值标记存在」——实测 9/11 条
    # 既无 thresholds_ns 键、其 bench 也不在 run_bench，11 条静态全绿而数值从未断言。
    # 本断言把「声明了就要跑」从注释变成判据；豁免必须带 owner + expiry + reason。
    ce_problems = contract_exec_problems(
        redlines,
        {(c, b) for c, b, _rel in bench_inventory()},
        _read_text(SLO_WORKFLOW_PATH),
        _read_text(PERF_EXEC_WORKFLOW_PATH),
    )
    n_exec = len(redlines.get("redline_exec", []))
    n_excl = len(redlines.get("excluded", []))
    if not _check(
            f"I11 every redline/slo has an execution path or exclusion "
            f"(exec={n_exec} excluded={n_excl})", not ce_problems):
        fails += 1
        for p in ce_problems:
            print(f"         {p}")

    # I4 兜底债棘轮: 列表只减不增, 且列表内每项当前值必须仍是 100ms 兜底
    pending = set(ratchet.get("calibration_pending", []))
    cap = int(ratchet.get("max_calibration_pending", len(pending)))
    if not _check(f"I4a calibration_pending {len(pending)} <= {cap}", len(pending) <= cap):
        fails += 1
    stale_pending = {k for k in pending if thr.get(k) != 100_000_000}
    if not _check("I4b every calibration_pending entry still has the 100ms fallback value",
                  not stale_pending):
        fails += 1
        for k in sorted(stale_pending):
            print(f"         {k} was tightened but is still listed as pending debt "
                  "- remove it from calibration_pending")

    # I5 10 条红线 + 6 条 SLO 的规模下限 (防止误删表体把门禁掏空)
    # 2026-09-25: 原第 7 条 slo = auto-dpo/rhi_judge 幽灵（见上方 F60 注释），已随
    # 原子清幽灵批次删除 ⇒ floor 校准到诚实值 6（变绿非放宽：旧"绿"由幽灵支撑）。
    # 2026-11-16 T0 批: RL-07 随 B5/2abc977b membrane 退役从表体删除(10 = 诚实值),
    # floor 11→10 同步校准(同 slo 先例,非放宽——旧 floor 在 RL-07 删除后即失实)。
    n_rl = len(redlines.get("redline", []))
    n_slo = len(redlines.get("slo", []))
    if not _check(f"I5 redline/slo tables populated ({n_rl} rl / {n_slo} slo)",
                  n_rl >= 10 and n_slo >= 6):
        fails += 1
    # I6 floor 70→65→60（深审 2026-09-25/26，P-6 两批共 11 项合法减行：
    # 升格 registered 即棘轮式减债，floor 语义仅防空表不阻减债，I5 同先例）
    if not _check(f"I6 dev-only registry populated ({len(freeze)})", len(freeze) >= 60):
        fails += 1
    # I8 注释-常量一致性 (ADR-190 §5 后续 / 深审 E-7c): shard 文档注释里的
    # "N 个 Critical 事件" 必须等于 bus/mod.rs 的 CRITICAL_TOTAL 常量，防变体新增后注释滞后回潮
    # (本会话已手工修过一次 17->18；此不变式令其不可再现)。
    # 2026-11-18: 路径由单文件改为 SUBTREE 扫描 —— `shard.rs` 已按职责拆成
    # `shard/{mod,queue,tests}.rs`(L1-D-2b)。硬编码单文件会让"文件被拆分"看起来
    # 像"判据变红"，那是仪器失真，不是缺陷。目录扫描对后续拆分免疫。
    try:
        shard_txt = _read_subtree_text(("crates", "event-bus", "src", "shard"),
                                       skip_names=("tests.rs",))
        bus_txt = _read_subtree_text(("crates", "event-bus", "src", "bus"),
                                     skip_names=("tests.rs",))
        m_cmt = re.search(r"(\d+)\s*个\s*Critical\s*事件", shard_txt)
        m_const = re.search(r"CRITICAL_TOTAL\s*:\s*usize\s*=\s*(\d+)", bus_txt)
        cmt_val = m_cmt.group(1) if m_cmt else "?"
        const_val = m_const.group(1) if m_const else "?"
        ok_i8 = bool(m_cmt) and bool(m_const) and cmt_val == const_val
        if not _check(f"I8 shard Critical-count comment == CRITICAL_TOTAL (comment={cmt_val} total={const_val})",
                      ok_i8):
            fails += 1
    except OSError as exc:
        if not _check(f"I8 event-bus sources readable ({exc})", False):
            fails += 1

    # I8b (R3-6 扩展, 2026-09-29): 覆盖原 I8 单一 "N 个 Critical 事件" phrasing
    # 盲区 —— 历史滞后注释会以 "17 个,"/"个 Critical 变体名"/"个 Critical 永不进分片"
    # 等形态出现而不被 I8 捕获。规则: 任何同线同时出现 LANE_FORBIDDEN_SHARD 令牌与
    # "(\d+) 个 Critical" 计数, 该计数必须等于 CRITICAL_TOTAL。令牌约束天然豁免
    # 语义无关的 "4096 个 Critical 事件"(通道容量)与历史 "6 个 Critical 事件"(spec.md:186)。
    try:
        import glob as _glob
        with open(os.path.join(ROOT, "crates", "event-bus", "src", "bus", "mod.rs"),
                  encoding="utf-8", errors="ignore") as fh:
            _bus_src = fh.read()
        _tot_m = re.search(r"CRITICAL_TOTAL\s*:\s*usize\s*=\s*(\d+)", _bus_src)
        _tot_val = _tot_m.group(1) if _tot_m else None
        _cnt_re = re.compile(r"(\d+)\s*个\s*Critical")
        _offenders, _scanned = [], 0
        if _tot_val:
            for _path in _glob.glob(
                    os.path.join(ROOT, "crates", "event-bus", "**", "*.rs"),
                    recursive=True):
                try:
                    with open(_path, encoding="utf-8", errors="ignore") as fh:
                        for _lineno, _line in enumerate(fh, 1):
                            if "LANE_FORBIDDEN_SHARD" in _line:
                                _cm = _cnt_re.search(_line)
                                if _cm:
                                    _scanned += 1
                                    if _cm.group(1) != _tot_val:
                                        _offenders.append(
                                            "%s:%d=%s" % (
                                                os.path.relpath(_path, ROOT),
                                                _lineno, _cm.group(1)))
                except OSError:
                    continue
            if not _check(
                    "I8b LANE_FORBIDDEN_SHARD Critical-count comments == CRITICAL_TOTAL "
                    "(scanned=%d, total=%s, offenders=%s)" % (
                        _scanned, _tot_val, _offenders or "none"),
                    _scanned >= 1 and not _offenders):
                fails += 1
    except OSError as exc:
        if not _check(f"I8b event-bus sources readable ({exc})", False):
            fails += 1

    # I8c (v3.5 W6-3, 2026-10-09): 关闭 I8/I8b 自陈的「mpsc 旁路 N 类」自由文本盲区。
    # 两段断言（均仅读源文本，不依赖编译产物）：
    #   (a) 常量 vs 臂数：CRITICAL_MPSC_VARIANTS 必须等于 `is_critical_mpsc_event` 体内
    #       `NexusEvent::X { .. }` 模式数。此前该等式只由 Rust 侧
    #       test_critical_double_list_d8_counts 锁，治理门本身看不见；
    #   (b) 措辞：行内同时出现「旁路/mpsc/is_critical_mpsc_event」与**清单规模指标词**
    #       （清单 / CRITICAL_MPSC_VARIANTS / 变体数 / 判定的）且写了「N 类」时，
    #       N 必须等于该常量——这是 bus/mod.rs:51-70 注释自己登记的已知盲区
    #       （旧值 13/14/17/18 全在监测面外）。
    #       为何需两个条件：单看「mpsc + N 类」会误伤“本测试覆盖 4 类事件”这类
    #       **测试范围声明**（实测 4 处假阳性）——它们说的不是旁路清单规模。
    # 取向沿用 I8b：`scanned >= 1` 才算有效（空扫描=判据失能，不许当干净）；
    # 而 (a) 两侧任缺其一即红，不允许“没找到函数体”路径静默绿。
    try:
        import glob as _glob
        with open(os.path.join(ROOT, "crates", "event-bus", "src", "bus", "mod.rs"),
                  encoding="utf-8", errors="ignore") as fh:
            _bus = fh.read()
        _mpsc_m = re.search(r"CRITICAL_MPSC_VARIANTS\s*:\s*usize\s*=\s*(\d+)", _bus)
        _fn_at = _bus.find("fn is_critical_mpsc_event")
        # 函数体：从签名到下一个顶格 `}`（不剥缩进，否则会被嵌套臂收尾带偏）
        _body = ""
        if _fn_at >= 0:
            _end = _bus.find("\n}\n", _fn_at)
            _body = _bus[_fn_at:_end if _end > 0 else len(_bus)]
        _arms = re.findall(r"NexusEvent::([A-Z]\w*)\s*\{\s*\.\.\s*\}", _body)
        _n_mpsc = int(_mpsc_m.group(1)) if _mpsc_m else None
        ok_a = bool(_arms) and _n_mpsc is not None and len(_arms) == _n_mpsc
        if not _check(
                "I8c CRITICAL_MPSC_VARIANTS == is_critical_mpsc_event arm-count "
                "(const=%s arms=%d)" % (_n_mpsc, len(_arms)), ok_a):
            fails += 1
        _off, _seen = [], 0
        # 规模指标词：只有把“N 类”归给「清单/常量/函数判定」的措辞才是规模声明。
        _size_tokens = ("清单", "CRITICAL_MPSC_VARIANTS", "变体数", "判定的")
        for _path in _glob.glob(os.path.join(ROOT, "crates", "event-bus", "**", "*.rs"),
                                recursive=True):
            try:
                with open(_path, encoding="utf-8", errors="ignore") as fh:
                    for _lineno, _line in enumerate(fh, 1):
                        if not ("旁路" in _line or "mpsc" in _line
                                or "is_critical_mpsc_event" in _line):
                            continue
                        if not any(_t in _line for _t in _size_tokens):
                            continue
                        _cm = re.search(r"(\d+)\s*类", _line)
                        if not _cm:
                            continue
                        _seen += 1
                        if _n_mpsc is None or _cm.group(1) != str(_n_mpsc):
                            _off.append("%s:%d=%s类" % (
                                os.path.relpath(_path, ROOT), _lineno, _cm.group(1)))
            except OSError:
                continue
        if not _check(
                "I8c mpsc-bypass list-size 'N 类' prose == CRITICAL_MPSC_VARIANTS "
                "(scanned=%d, const=%s, offenders=%s)" % (
                    _seen, _n_mpsc, _off or "none"),
                _seen >= 1 and not _off):
            fails += 1
    except OSError as exc:
        if not _check(f"I8c event-bus sources readable ({exc})", False):
            fails += 1

    # I8 盲区收敛记录（第三轮 T1.3 登记 → v3.5 W6-3 闭合）：
    #   I8/I8b 锁 “N 个 Critical 事件/变体” 措辞 == CRITICAL_TOTAL(=20 全量)；
    #   mpsc 旁路子数那一组自由文本（=16）与「常量 == is_critical_mpsc_event 臂数」
    #   曾长期在本门监测面之外（历史上 v2.3 补入 CertifyIssued/FailureRegistered 后
    #   正文多处残留旧值 13/14/17/18）。自 2026-10-09 起由 **I8c** 接住：
    #   两个子断言均为静态源文扫描，不依赖编译产物，也不改动任何判定阈值。

    verdict = f"FAIL ({fails} violation(s))" if fails else "PASS (all invariants hold)"
    print(f"\n  RESULT: {verdict}")
    return rc_from_findings(fails)


# CI 侧执行清单行的形状: run_bench <alias> cargo bench -p <crate> --bench <bench> [filter...]
# 行尾允许额外 nextest/benchfilter 参数(实测 scheduler 行带 `scheduler_dequeue`)。
# re.M 不可省: 缺它则 `^` 只在字符串开头成立, 31 行只匹到第 1 行 —— 负对照 10b
# (CI 多出必红) 当场判红 got=0, 没让这条不变式静默变成假绿。
CI_RUNBENCH_RE = re.compile(r"^\s*run_bench\s+(\S+)\s+cargo bench -p (\S+) --bench (\S+)", re.M)

# I9 的比对对象：workflow 里 heredoc 自带的 THRESHOLDS_NS dict。
# dict 体以「单独一行的 }」收尾（值均为带 # 注的整数字面量，无嵌套花括号），
# 故 .*? 配 \n\s*} 不会越界到 heredoc 之外的下一个花括号。
CI_THRESHOLDS_DICT_RE = re.compile(r"THRESHOLDS_NS\s*=\s*\{(.*?)\n\s*\}", re.S)
# I10 的比对对象：同 heredoc 的 PATH_KEYWORDS dict（值均为字符串数组，同样无嵌套
# 花括号、同形收尾）。键形状与阈值键相同（"key":），复用 CI_THRESHOLD_KEY_RE。
CI_PATHKEYWORDS_DICT_RE = re.compile(r"PATH_KEYWORDS\s*=\s*\{(.*?)\n\s*\}", re.S)
# 只认「行首可选空白 + 引号键 + :」；注行因前导 # 不会落入此形。
CI_THRESHOLD_KEY_RE = re.compile(r'^\s*"([a-z0-9_]+)":', re.M)


def ci_runbench_sync(workflow_path, run_bench_entries):
    """返回 I7 的分歧列表(空 = 对等)。

    WHY 需要它: 该同步此前只靠 workflow 里一行注释维持, 而那行注释指向的
    `check_perf_redlines.ps1 Part3 $registeredBench` 已随 T4 薄包装化消失(实测
    .ps1/.sh/.py 三处 0 次提及), 即"同步提示"本身已经失效却仍写着 —— 与 RK-P30
    "写了不跑"同族。机器断言后, 新增/改名 bench 只登记表而漏接 CI(或反之)立刻红。
    """
    if not os.path.exists(workflow_path):
        return [f"workflow not found: {os.path.relpath(workflow_path, ROOT)}"]
    with open(workflow_path, encoding="utf-8-sig") as fh:
        text = fh.read()
    # 以三元组为身份: 同一 (crate, bench) 允许有多个 filter 分组（各用不同 alias）。
    # 旧的 (crate, bench) 字典会把它们静默折叠成"最后一个 alias"（与 I3 同病灶）。
    ci = {(m.group(2), m.group(3), m.group(1)) for m in CI_RUNBENCH_RE.finditer(text)}
    table = {(e.get("crate"), e.get("bench"), e.get("alias")) for e in run_bench_entries}
    problems = []
    ci_pairs = {(c, b) for c, b, _a in ci}
    table_pairs = {(c, b) for c, b, _a in table}
    problems += [f"registered in [[run_bench]] but never run by CI: {p}"
                 for p in sorted(table_pairs - ci_pairs)]
    problems += [f"run by CI but absent from [[run_bench]]: {p}"
                 for p in sorted(ci_pairs - table_pairs)]
    for pair in sorted(ci_pairs & table_pairs):
        ci_aliases = sorted(a for c, b, a in ci if (c, b) == pair)
        table_aliases = sorted(a for c, b, a in table if (c, b) == pair)
        if ci_aliases != table_aliases:
            problems.append(f"alias drift: {pair} ci={ci_aliases} table={table_aliases}")
    return problems


def ci_threshold_key_sync(workflow_path, thresholds_ns_keys):
    """返回 I9 的分歧列表（空 = 对等或本文件无 dict 可查）。

    WHY 需要它: bench_check.yml 的 "Assert thresholds" 步实际用的是它自己那份
    heredoc THRESHOLDS_NS dict, 而 workflow 里一行注释声称「与
    perf_thresholds.toml 的 [thresholds_ns] 逐键一致（I1）」—— 那行是假的:
    I1 只断言本文件内 thresholds_ns 与 path_keywords 两表相等, 从不拿 heredoc
    相比。实测后果（R2 M44）: perf_thresholds.toml 有 hnsw_tiered = 2_000_000
    而 heredoc 无此键, 且该 bench 每轮都跑 —— 阈值在册却永不被断言, 而
    I1/I7/compare 三步全照绿。本断言把「两表键集对拍」从注释变成机器判据。

    返回 [] 的两种情况必须区分清楚, 否则又是一个假绿: 文件里根本没有
    THRESHOLDS_NS dict 时(合成夹具、或将来真删了 heredoc)不去猜, 直接当作
    「无可查」; 真实 workflow 有 dict 时才比。由调用方另用一条断言保证
    真文件确实有 dict 可查（否则本判据会因提取失败而静默失效）。
    """
    if not os.path.exists(workflow_path):
        return [f"workflow not found: {os.path.relpath(workflow_path, ROOT)}"]
    with open(workflow_path, encoding="utf-8-sig") as fh:
        text = fh.read()
    m = CI_THRESHOLDS_DICT_RE.search(text)
    if not m:
        return []
    ci = set(CI_THRESHOLD_KEY_RE.findall(m.group(1)))
    table = set(thresholds_ns_keys)
    problems = [f"threshold key in [[thresholds_ns]] but never asserted by CI: {k}"
                for k in sorted(table - ci)]
    problems += [f"threshold asserted by CI heredoc but absent from [[thresholds_ns]]: {k}"
                 for k in sorted(ci - table)]
    return problems


def ci_threshold_dict_present(workflow_path):
    """I9 的防伪绿前提：真实 workflow 里确实有 THRESHOLDS_NS dict 可查。"""
    if not os.path.exists(workflow_path):
        return False
    with open(workflow_path, encoding="utf-8-sig") as fh:
        return bool(CI_THRESHOLDS_DICT_RE.search(fh.read()))


def _pathkeywords_sync_from_text(text, path_keyword_keys):
    """I10 判定内核（纯文本）—— ci_pathkeywords_key_sync 的单判定拆分。

    WHY 拆分：判定只有一份（F66「同构靠人工维持」病灶的对立面）；
    selftest 夹具以纯文本即可构造 heredoc dict 形状，零文件 I/O。
    """
    m = CI_PATHKEYWORDS_DICT_RE.search(text)
    if not m:
        return []
    ci = set(CI_THRESHOLD_KEY_RE.findall(m.group(1)))
    table = set(path_keyword_keys)
    problems = [f"path_keywords key in [[path_keywords]] but never present in CI heredoc: {k}"
                for k in sorted(table - ci)]
    problems += [f"path_keywords key in CI heredoc but absent from [[path_keywords]]: {k}"
                 for k in sorted(ci - table)]
    return problems


def ci_pathkeywords_key_sync(workflow_path, path_keyword_keys):
    """返回 I10 的分歧列表（空 = 对等或本文件无 dict 可查）。

    WHY 需要它（W5.0，与 I9 同构）：I9 只对拍 THRESHOLDS_NS，PATH_KEYWORDS 的
    heredoc 同步此前只靠注释维持——实测后果（N-3 幽灵门残留）：TOML 侧
    hnsw_tiered 词条在册（ADR-192），heredoc 漏接 ⇒ 该 2ms 验值在 CI legacy
    断言路径恒空转（bench_results 空列表 → ::warning:: + continue，skip 非阻塞），
    而 I1/I7/I9/compare 四步全照绿。本断言把「PATH_KEYWORDS 键集两源对拍」
    从注释变成机器判据。

    返回 [] 的两种情况与 I9 相同：文件里根本没有 PATH_KEYWORDS dict 时不猜，
    直接当作「无可查」；真实 workflow 有 dict 时才比。由调用方另用一条断言
    保证真文件确实有 dict 可查（ci_pathkeywords_dict_present）。
    """
    if not os.path.exists(workflow_path):
        return [f"workflow not found: {os.path.relpath(workflow_path, ROOT)}"]
    with open(workflow_path, encoding="utf-8-sig") as fh:
        return _pathkeywords_sync_from_text(fh.read(), path_keyword_keys)


def ci_pathkeywords_dict_present(workflow_path):
    """I10 的防伪绿前提：真实 workflow 里确实有 PATH_KEYWORDS dict 可查。"""
    if not os.path.exists(workflow_path):
        return False
    with open(workflow_path, encoding="utf-8-sig") as fh:
        return bool(CI_PATHKEYWORDS_DICT_RE.search(fh.read()))


def contract_exec_problems(redlines, bench_pairs, slo_wf_text, exec_wf_text,
                           today=None):
    """I11 判定内核（纯函数）—— 「每条性能契约都有运行期执行面或显式豁免」。

    WHY 单列成纯函数：负向夹具必须能只改被测那一条（F67 的教训），
    而真实判定只有一份（F66「同构靠人工维持」的反面）。selftest 以纯文本构造
    workflow，零文件 I/O。

    参数:
      redlines     perf_redlines.toml 的解析结果（redline/slo/redline_exec/excluded）
      bench_pairs  盘上真实存在的 (crate, bench_stem) 集合
      slo_wf_text  slo.yml 原文（RL-05/06 的 nextest 目标必须出现在其 -E 过滤器里）
      exec_wf_text perf_redline.yml 原文（必须真的调用 `check_perf_redlines.py slo`）
      today        日期（注入以便夹具构造"已过期"）

    返回问题串列表；空 = 通过。
    """
    import datetime

    if today is None:
        today = datetime.date.today()
    problems = []
    redline_ids = [r["id"] for r in redlines.get("redline", [])]
    slo_names = [s["name"] for s in redlines.get("slo", [])]
    known = set(redline_ids) | set(slo_names)
    execs = redlines.get("redline_exec", [])
    excluded = redlines.get("excluded", [])
    exec_ids = [e.get("id", "?") for e in execs]
    excl_ids = [e.get("id", "?") for e in excluded]

    for dup in sorted({i for i in exec_ids if exec_ids.count(i) > 1}):
        problems.append(f"duplicate [[redline_exec]] id: {dup}")
    for dup in sorted({i for i in excl_ids if excl_ids.count(i) > 1}):
        problems.append(f"duplicate [[excluded]] id: {dup}")
    for i in sorted(set(exec_ids) & set(excl_ids)):
        problems.append(f"id is both executed and excluded: {i}")
    for i in sorted((set(exec_ids) | set(excl_ids)) - known):
        problems.append(f"exec/excluded maps unknown id: {i}")

    # 每条 redline 必须有运行期执行面或显式豁免
    for rid in redline_ids:
        if rid not in exec_ids and rid not in excl_ids:
            problems.append(f"redline has no execution path and no exclusion: {rid}")

    # 每条 SLO 由 mode_slo 执行 —— 工作流必须真的调用它（否则 mode_slo 又是"写了不跑"）
    slo_wired = bool(re.search(r"check_perf_redlines\.py\s+slo\b", exec_wf_text))
    for name in slo_names:
        if name in excl_ids:
            continue
        if not slo_wired:
            problems.append(
                "SLO has no execution caller "
                "(perf_redline.yml must run `check_perf_redlines.py slo`): "
                f"{name}")

    for e in execs:
        rid = e.get("id", "?")
        surface = e.get("surface", "")
        if surface == "bench":
            for k in ("crate", "bench", "filter"):
                if not e.get(k):
                    problems.append(f"{rid}: surface=bench missing {k}")
            if e.get("crate") and e.get("bench") and \
                    (e["crate"], e["bench"]) not in bench_pairs:
                problems.append(
                    f"{rid}: bench file not found: {e['crate']}/{e['bench']}")
            try:
                if int(e.get("assert_ns", 0)) <= 0:
                    problems.append(f"{rid}: assert_ns must be > 0")
            except (TypeError, ValueError):
                problems.append(f"{rid}: assert_ns is not an integer")
        elif surface == "slo":
            if e.get("slo") not in slo_names:
                problems.append(f"{rid}: references unknown SLO: {e.get('slo')}")
        elif surface == "nextest":
            test = e.get("test", "")
            if not test:
                problems.append(f"{rid}: surface=nextest missing test")
            elif test not in slo_wf_text:
                problems.append(
                    f"{rid}: nextest target not present in slo.yml filter: {test}")
        else:
            problems.append(f"{rid}: unknown surface: {surface}")

    for e in excluded:
        rid = e.get("id", "?")
        for k in ("owner", "expiry", "reason"):
            if not e.get(k):
                problems.append(f"{rid}: exclusion missing {k}")
        exp = e.get("expiry", "")
        try:
            exp_date = datetime.date.fromisoformat(exp)
        except (TypeError, ValueError):
            problems.append(f"{rid}: exclusion expiry is not ISO date: {exp!r}")
            continue
        if exp_date < today:
            problems.append(
                f"{rid}: exclusion expired on {exp} (owner={e.get('owner', '?')})")
    return problems


# 合流裁决（2026-11-14）：本块两侧各写了一族判定内核，全部保留（并集的判据不减）——
#   HEAD: _pathkeywords_sync_from_text / ci_pathkeywords_key_sync /
#         ci_pathkeywords_dict_present / contract_exec_problems（I11，ADR-278）；
#   feat: ci_table_dicts_present / ci_table_sync（I10 三表键集 + I12 值对拍）。
# 唯一的去重：CI_PATHKEYWORDS_DICT_RE 与 CI_THRESHOLD_KEY_RE 已在本文件上方（I9 段）
# 定义，feat 侧的重复定义删除（正则文本逐字相同，保留两份只会让改一处漏一处）。
def ci_table_dicts_present(workflow_path):
    """I10/I12 的防伪绿前提：两份 dict（THRESHOLDS_NS 与 PATH_KEYWORDS）都在。

    只查一份不够：只补了一半 dict 的 workflow 会让另一条不变式静默失效，
    与 hnsw_tiered「有阈值没关键词」是同一个形状。
    """
    if not os.path.exists(workflow_path):
        return False
    with open(workflow_path, encoding="utf-8-sig") as fh:
        text = fh.read()
    return bool(CI_THRESHOLDS_DICT_RE.search(text)) and bool(
        CI_PATHKEYWORDS_DICT_RE.search(text))


# heredoc 数值的书写形状：`"key": 2_000_000,`。注行以 # 开头，不会落入此形。
# 非整数字面量（表达式/裸标识符）必须判红而不是跳过 —— 跳过等于把「解析失败」
# 记成「没有分歧」，与 I9 防的那种假绿同族。
CI_THRESHOLD_VALUE_RE = re.compile(r'^\s*"([a-z0-9_]+)":\s*([0-9][0-9_]*)\s*,', re.M)


def ci_table_sync(workflow_path, thresholds_ns, path_keywords):
    """返回 (键集分歧, 数值分歧)；两者皆空 = 对等或本文件无 dict 可查。

    I10 判三集合相等：heredoc PATH_KEYWORDS 键 == heredoc THRESHOLDS_NS 键 ==
    TOML `[path_keywords]` 键（后者与 `[thresholds_ns]` 的相等已由 I1 保证）。
    I12 判数值逐键相等：heredoc 是 CI **真正**断言的数字，TOML 是登记处；
    只比键集时「只改 CI 一侧放宽、或只改 TOML 一侧登记」不会被任何门看见。

    缺 dict 时返回中性（[]）：selftest 的 inv_rc 会把 BENCH_WORKFLOW_PATH 换成
    「只有 run_bench 行、没有 dict」的合成文件来中和 I7 —— 那里判红会把
    selftest-17（未破坏夹具必须绿）顶红，那正是 F67 修掉的空断言形态。
    「真文件到底有没有 dict」由 ci_table_dicts_present 单独判（调用方只在
    路径等于真文件时强制），与 I9 的 present 探针同一思路。
    """
    if not os.path.exists(workflow_path):
        return ([f"workflow not found: {os.path.relpath(workflow_path, ROOT)}"], [])
    with open(workflow_path, encoding="utf-8-sig") as fh:
        text = fh.read()
    m_th = CI_THRESHOLDS_DICT_RE.search(text)
    m_pk = CI_PATHKEYWORDS_DICT_RE.search(text)
    if not m_th or not m_pk:
        return ([], [])

    pk_body, th_body = m_pk.group(1), m_th.group(1)
    pk_keys = set(CI_THRESHOLD_KEY_RE.findall(pk_body))
    th_keys = set(CI_THRESHOLD_KEY_RE.findall(th_body))
    table_keys = set(path_keywords)

    key_problems = [f"PATH_KEYWORDS heredoc missing key: {k}"
                    for k in sorted(th_keys - pk_keys)]
    key_problems += [f"PATH_KEYWORDS heredoc has key absent from THRESHOLDS_NS: {k}"
                     for k in sorted(pk_keys - th_keys)]
    key_problems += [f"TOML has threshold with no heredoc PATH_KEYWORDS entry: {k}"
                     for k in sorted(table_keys - pk_keys)]
    key_problems += [f"heredoc PATH_KEYWORDS has key absent from TOML: {k}"
                     for k in sorted(pk_keys - table_keys)]

    pairs = dict(CI_THRESHOLD_VALUE_RE.findall(th_body))
    value_problems = []
    for k in sorted(th_keys):
        raw = pairs.get(k)
        if raw is None:
            # 键在、值不是整数字面量 —— 不可判定，按红处理（见上面 WHY）。
            value_problems.append(f"heredoc value for {k} is not an integer literal")
            continue
        if k in thresholds_ns:
            try:
                ci_value = int(raw.replace("_", ""))
                table_value = int(thresholds_ns[k])
            except (TypeError, ValueError):
                value_problems.append(f"non-integer threshold for {k} "
                                      f"(ci={raw!r} table={thresholds_ns[k]!r})")
                continue
            if ci_value != table_value:
                value_problems.append(
                    f"threshold value drift for {k}: ci={ci_value} table={table_value}")
    return (key_problems, value_problems)


def keyword_overlaps(kw):
    """返回重叠键对列表: 两键的关键词集存在**任意方向**的真子串关系。

    WHY 双向: 子串关系的危险在于"路径同时匹配两键"(匹配循环 hit 即 break),
    与哪个键更长无关。单向判定会漏掉 (长键, 短键) 这一半序对 ——
    实测例: diff_engine_bench 的 "diff_incremental_5pct" 包含 writer_ansi
    的 "incremental_5pct", 只查短包长则整对漏检, 门禁自证变成假绿。
    """
    out = []
    items = sorted(kw.items())
    for i, (ka, vas) in enumerate(items):
        for kb, vbs in items[i + 1:]:
            hit = any(
                a != b and (a in b or b in a)
                for a in vas
                for b in vbs
            )
            if hit:
                out.append((ka, kb))
    return out


# --------------------------------------------------------------------------- thresholds
LEGACY_ASSERT_RE = re.compile(r"^\s+(\S+): ([\u2713\u2717]) max median = (.+) \(threshold")
# W4a：左源从 heredoc 迁移为 thresholds 模式的 tee 落盘输出（py 核单一实现），
# 其断言行形态为 `  [PASS] key: max median = ... (threshold < ...)`。两种形态同集
# 解析；历史 heredoc 语义（✓/✗ 形态）不受影响。
PY_ASSERT_RE = re.compile(r"^\s+\[(PASS|FAIL)\]\s+(\S+):\s+max median\s*=\s*.+\s*\(threshold")
LEGACY_WORST_RE = re.compile(r"^\s+worst group: (.+)$")


def collect_threshold_results(thresholds_doc, criterion_dir):
    """跑一遍关键词匹配, 返回 {key: {max_median_ns, worst, threshold_ns, passed}}。

    first-match-wins 与 heredoc 逐字等价(PATH_KEYWORDS 文档序 = TOML 写入序),
    这是 R1-T6 双跑比对能成立的前提。
    """
    thr = thresholds_doc.get("thresholds_ns", {})
    kw = thresholds_doc.get("path_keywords", {})
    results = {name: [] for name in thr}
    unmatched, ambiguous = [], []
    for estimates in sorted(_walk_estimates(criterion_dir)):
        rel = os.path.relpath(estimates, criterion_dir).replace(os.sep, "/")
        try:
            with open(estimates, encoding="utf-8") as fh:
                median_ns = json.load(fh)["median"]["point_estimate"]
        except (json.JSONDecodeError, KeyError) as exc:
            print(f"[WARN] failed to parse {estimates}: {exc}")
            continue
        hits = [name for name, kws in kw.items() if any(k in rel for k in kws)]
        if len(hits) > 1:
            ambiguous.append((rel, hits))
        if hits:
            results[hits[0]].append((rel, median_ns))  # first-match-wins (legacy 等价)
        else:
            unmatched.append((rel, median_ns))

    payload = {}
    for name, limit in thr.items():
        rows = results[name]
        if not rows:
            payload[name] = {"max_median_ns": None, "worst": None,
                             "threshold_ns": limit, "passed": None}
            continue
        worst_path, worst_ns = max(rows, key=lambda x: x[1])
        payload[name] = {"max_median_ns": round(worst_ns, 6), "worst": worst_path,
                         "threshold_ns": limit, "passed": worst_ns < limit}
    return payload, unmatched, ambiguous


def parse_legacy_threshold_log(path):
    """解析 CI 落盘的阈值断言 stdout: {key: (passed, worst_path)}。

    支持两种断言行形态：历史 heredoc 的 `key: ✓/✗ ...` 与 W4a 起 thresholds
    模式的 `[PASS]/[FAIL] key: ...`。对"无 estimates"的键（heredoc 的 ::warning::
    行 / thresholds 模式的 [SKIP-GHOST] 行）不进结果集。
    """
    res = {}
    with open(path, encoding="utf-8-sig", errors="replace") as fh:
        lines = fh.read().splitlines()
    for i, line in enumerate(lines):
        key = None
        passed = None
        m = LEGACY_ASSERT_RE.match(line)
        if m:
            key, passed = m.group(1), m.group(2) == "\u2713"
        else:
            mpy = PY_ASSERT_RE.match(line)
            if mpy:
                key, passed = mpy.group(2), mpy.group(1) == "PASS"
        if key is None:
            continue
        worst = ""
        if i + 1 < len(lines):
            m2 = LEGACY_WORST_RE.match(lines[i + 1])
            if m2:
                worst = m2.group(1).strip()
        res[key] = (passed, worst)
    return res


def _write_verdict_json(path, report):
    """把 compare 的逐键一致判定落盘（W4a 观测位产物）。

    写入失败只告警、绝不影响 compare 的 rc —— 这是观测面，不是判据面；
    判据面失守会违反「门禁噪声不得反噬主判据」的既有纪律。
    """
    if not path:
        return
    try:
        parent = os.path.dirname(path)
        if parent:
            os.makedirs(parent, exist_ok=True)
        with open(path, "w", encoding="utf-8", newline="\n") as fh:
            json.dump(report, fh, ensure_ascii=False, indent=2, sort_keys=True)
            fh.write("\n")
    except OSError as exc:
        print(f"[WARN] failed to write verdict json {path}: {exc}")


def mode_compare(thresholds_doc, criterion_dir, legacy_path, emit_verdict_json=None):
    """双跑比对: CI 落盘阈值断言 vs 同轮新鲜重算, 逐键必须一致。

    W4a 语义迁移（heredoc 根除后）：左源不再是「另一份实现」，而是上一步
    thresholds 模式 tee 落盘的 CI 断言输出 —— 本步验证「CI 落盘结果」与
    「同轮新鲜重算」逐键一致（passed + worst group），捕获 criterion 树在
    两步之间变动 / tee 截断 / 解析漂移等运行期异常。emit_verdict_json 把
    逐键判定落盘为 JSON 观测产物（main() 以环境变量 CHIMERA_PERF_VERDICT_JSON
    为缺省值注入）。
    """
    report = {"legacy_path": legacy_path, "compared": 0, "divergences": 0,
              "breached_keys_exercised": 0, "keys": {}}
    print("=== double-run comparison: logged CI output vs fresh recompute ===")
    if not os.path.isfile(legacy_path):
        # F31: 缺输入 = 比对根本没跑, 不是"跑完发现不等"。旧码退 1(确定红),
        # 收口清单会把它记成"双跑发现漂移"; 契约行里 2 才是"环境错误/判据未运行"。
        print(f"[UNDECIDABLE] legacy log not found: {legacy_path} "
              "-- comparison never ran")
        report["error"] = "legacy log not found"
        _write_verdict_json(emit_verdict_json, report)
        return 2
    legacy = parse_legacy_threshold_log(legacy_path)
    payload, _unmatched, _ambiguous = collect_threshold_results(thresholds_doc, criterion_dir)
    fails = 0
    checked = 0
    fail_verdicts = 0
    for key, (l_passed, l_worst) in sorted(legacy.items()):
        pv = payload.get(key)
        if pv is None or pv["passed"] is None:
            fails += 1
            report["divergences"] += 1
            report["keys"][key] = {
                "verdict": "py_missing_estimates",
                "legacy_passed": l_passed, "py_passed": None,
                "legacy_worst": l_worst, "py_worst": None,
            }
            print(f"  [DIFF] {key}: legacy asserted but py has no estimates")
            continue
        checked += 1
        if not l_passed:
            fail_verdicts += 1
        same_verdict = l_passed == pv["passed"]
        same_worst = l_worst.replace("\\", "/") == (pv["worst"] or "").replace("\\", "/")
        agree = same_verdict and same_worst
        report["compared"] = checked
        report["breached_keys_exercised"] = fail_verdicts
        report["keys"][key] = {
            "verdict": "agree" if agree else "disagree",
            "legacy_passed": l_passed, "py_passed": pv["passed"],
            "legacy_worst": l_worst, "py_worst": pv["worst"],
        }
        if not agree:
            fails += 1
            report["divergences"] += 1
            print(f"  [DIFF] {key}: legacy=(passed={l_passed}, {l_worst}) "
                  f"py=(passed={pv['passed']}, {pv['worst']})")
    print(f"\n  compared: {checked} key(s) with estimates on both sides; "
          f"breached keys exercised: {fail_verdicts}")
    if checked == 0:
        print("  [FAIL] nothing to compare - the proof would be vacuous "
              "(bench step produced no estimates?)")
        fails += 1
    _write_verdict_json(emit_verdict_json, report)
    if fails:
        print(f"  RESULT: FAIL ({fails} divergence(s)) - logged CI assertions "
              f"and fresh recompute must not diverge")
        return 1
    # 措辞与验证范围对齐（F71）: 上面只遍历了落盘侧的键 ⇒ 证明的是"CI 断言过的
    # 键上无分歧", 而非两侧逐键等价（新鲜重算侧多出的键从未进入比对）。补对称段属判据收紧,
    # 未授权前只把话说准（task #60 / Q50）。
    print("  RESULT: PASS (no divergence on keys asserted in the CI log)")
    return 0


def mode_thresholds(thresholds_doc, criterion_dir, as_json, strict):
    """解析 criterion estimates.json 并断言阈值 (bench_check.yml heredoc 的等价移植)。

    迁移期纪律: 默认保持与 heredoc **逐键等价**的 first-match-wins 语义, 以便
    R1-T6 的"双跑比对"能证明零行为变更; 匹配歧义与零匹配幽灵键([SKIP-GHOST],
    C-07/D6)只在 strict 模式下才致命。
    """
    thr = thresholds_doc.get("thresholds_ns", {})
    if not os.path.isdir(criterion_dir):
        # F31: 同上 —— 没有 criterion 产物就没有任何一条阈值被真正评估过,
        # 这属"判据未运行"(2), 不属"评估后越线"(1)。措辞里的 "benchmarks may have
        # failed" 已经自陈了它是前置条件问题。
        print(f"[UNDECIDABLE] criterion dir not found: {criterion_dir} "
              "(benchmarks may have failed -- no threshold was evaluated)")
        return 2

    payload, unmatched, ambiguous = collect_threshold_results(thresholds_doc, criterion_dir)
    fails = 0
    ghost_keys = []
    print("=== Benchmark threshold assertions ===")
    for name, limit in thr.items():
        row = payload[name]
        if row["passed"] is None:
            # C-07/D6: 零匹配键 = 幽灵键(登记在 perf_thresholds.toml, 但 criterion 树
            # 无任何产物命中其关键词 —— bench 未跑或已改名)。默认 advisory 不致命:
            # 实测 47 键中 30 键 SKIP(部分 bench 组合不在当次 criterion 树), 无条件判红
            # 会重蹈"门禁噪声 -> 被迫放宽整体门禁"覆辙(AGENTS §7.2 前车)。
            ghost_keys.append(name)
            print(f"  [SKIP-GHOST] {name}: no estimates found")
            continue
        worst_ns, worst_path = row["max_median_ns"], row["worst"]
        passed = row["passed"]
        print(f"  [{'PASS' if passed else 'FAIL'}] {name}: max median = "
              f"{_fmt_ns(worst_ns)} (threshold < {_fmt_ns(limit)})")
        print(f"         worst group: {worst_path}")
        if not passed:
            fails += 1

    if ghost_keys:
        print(f"\n  [SKIP-GHOST] {len(ghost_keys)} threshold key(s) matched zero "
              f"criterion groups")
        if strict:
            fails += len(ghost_keys)
            print("  strict mode: ghost keys are fatal")
        else:
            print("  advisory (bench not run or renamed); "
                  "pass --strict to make it fatal")

    if unmatched:
        print(f"\n  {len(unmatched)} estimates path(s) matched no keyword (diagnostics):")
        for rel, median in unmatched[:20]:
            print(f"    {rel}: {_fmt_ns(median)}")
    if ambiguous:
        print(f"\n  [AMBIG] {len(ambiguous)} estimates path(s) matched >1 threshold key:")
        for rel, hits in ambiguous[:20]:
            print(f"    {rel} -> {hits}")
        if strict:
            fails += len(ambiguous)
            print("  strict mode: ambiguity is fatal")
        else:
            print("  non-fatal by design (migration must be behaviour-preserving); "
                  "fix the keyword sets instead of flipping this switch")

    if as_json:
        print("\n__JSON__")
        print(json.dumps(payload, sort_keys=True))
    return rc_from_findings(fails)


def _walk_estimates(root_dir):
    """枚举 <root>/**/new/estimates.json，**按路径字典序**返回。

    WHY 显式排序：os.walk 的返回顺序跟文件系统目录项有关，跨机/跨文件系统不稳定。
    当同一阈值的两个 group 中位数**完全相等**时，`max()` 取先遇到的那个，
    worst path 就会随遍历顺序飘 —— 本会话实测到过（注入两个相同值后，
    heredoc 的 glob 与 py 核的 os.walk 选出不同 worst path，双跑报 divergence）。
    排序不修正与 heredoc 的平局差异（那需要改 heredoc，而它正待退役），
    但保证 **py 核自身可复现**，并把双跑分歧的可能收敛到“真实浮点完全相等”这一几乎不发生的场景。
    """
    found = []
    for dirpath, _dirs, files in os.walk(root_dir):
        if os.path.basename(dirpath) == "new" and "estimates.json" in files:
            found.append(os.path.join(dirpath, "estimates.json"))
    return sorted(found)


def _fmt_ns(ns):
    if ns < 1_000:
        return f"{ns:.0f} ns"
    if ns < 1_000_000:
        return f"{ns / 1_000:.2f} us"
    if ns < 1_000_000_000:
        return f"{ns / 1_000_000:.2f} ms"
    return f"{ns / 1_000_000_000:.2f} s"


# --------------------------------------------------------------------------- Part 2 (SLO)
def parse_criterion_time(txt):
    """Extract (estimate, unit) from a criterion 'time: [...]' body.

    Two output dialects coexist across toolchain versions (7th landmine,
    measured 2026-09-25: the gate CRASHED on the newer one -- ValueError
    float('ns')):
      * criterion 2.x: 'lo est hi unit'                     -> 4 tokens
      * criterion 3.x: 'lo u est u hi u' (unit per value)   -> 6 tokens
    criterion 0.5.1 对 CI 下界/点估计/上界各自独立选单位 (report.rs 逐值调
    format_value: <1e3->ns / <1e6->us), 故三单位可不相等。旧分支要求
    vals[1]==vals[3]==vals[5] 在亚微秒项 CI 跨档时 (下界落 ns、点估计落 us,
    2026-10-02 实测 immune_probe) 会返回 None -> mode_slo SKIP -> rc=2, 把
    仪器抖动误报成门失败。改为"每个单位槽都是已知单位"既接受混合单位行,
    又仍拒绝垃圾行 (selftest-20e), 门不失牙。取点估计 vals[2] 配其自身单位 vals[3]。
    Returns (float, str), or None when the line matches neither shape.
    """
    vals = txt.split()
    if len(vals) == 4:
        est, unit = vals[1], vals[3]
    elif len(vals) == 6 and all(v in UNIT_TO_SEC for v in (vals[1], vals[3], vals[5])):
        est, unit = vals[2], vals[3]
    else:
        return None
    try:
        return float(est), unit
    except ValueError:
        return None


def slo_verdict(est_sec, redline_sec, slo_sec):
    """SLO 三态判决：'pass' | 'fail_redline' | 'fail_slo'。

    WHY 单列成纯函数：80% 红线是门还是标签，必须能被 selftest 零 I/O 断言；
    旧实现把「redline < measured <= SLO」也打印 PASS，等于把门降级成注释。
    """
    if est_sec <= redline_sec:
        return "pass"
    if est_sec <= slo_sec:
        return "fail_redline"
    return "fail_slo"


def single_criterion_time(out):
    """从 cargo/criterion 输出取**唯一**一条可解析为时长的 time 行；否则 None。

    WHY 不能只数 `time:` 行：存在 baseline 时 criterion 会额外打印 `change:` 块，
    其内也含 `time: [-21.964% -20.163% -18.289%]`（单位是 %，不是时长）。旧实现
    「恰好 1 条 time 行」会把带 baseline 的正常运行误判成不可判定（RL-07 实测：
    cargo exit=0 却 SKIP）。因此先逐个 parse，单位不在 UNIT_TO_SEC 的自然被排除。
    0 或多于 1 条**可解析测量** ⇒ None（不可判定），不把 filter 失配冒充成绿。
    """
    parsed = []
    for body in re.findall(r"time:\s+\[([^\]]+)\]", out):
        pu = parse_criterion_time(body)
        if pu is not None and pu[1] in UNIT_TO_SEC:
            parsed.append(pu)
    if len(parsed) != 1:
        return None
    return parsed[0]


def mode_slo(redlines):
    """实跑 criterion bench, 解析 'time: [lo est up unit]' 并对 80% 红线断言。

    与退役中的 .ps1 Part 2 语义一致, 但单位解析改走 UNIT_TO_SEC 表
    (消除 .sh 侧只认 'us' 的 1000 倍误判)。Criterion 的 time 点估计是 median；SLO 条目可用 statistic 字段显式登记口径，输出必须原样展示，禁止把 median 称为 p95。
    """
    import subprocess

    print("=== Part 2: SLO bench assertions (80% of SLO as CI redline) ===")
    fails = skipped = 0
    for slo in redlines.get("slo", []):
        statistic = slo.get("statistic", "criterion point estimate")
        print(f"\n  [SLO] {slo['name']} (statistic={statistic}, target < {slo['slo_display']}, "
              f"redline {slo['redline_display']})")
        cmd = ["cargo", "bench", "--package", slo["crate"], "--bench",
               slo["bench_file"], "--", "--noplot", "--quick", slo["filter"]]
        proc = subprocess.run(cmd, capture_output=True, text=True,
                              encoding="utf-8", errors="replace", cwd=ROOT)
        out = (proc.stdout or "") + (proc.stderr or "")
        # 恰好 1 条 time 行（single_criterion_time）；0/多 ⇒ rc=2，不冒充绿。
        pu = single_criterion_time(out)
        if pu is None:
            skipped += 1
            print(f"    [SKIP] expected exactly 1 parsable criterion time line "
                  f"(cargo exit={proc.returncode}; filter={slo['filter']!r})")
            continue
        estimate, unit = pu
        if unit not in UNIT_TO_SEC:
            skipped += 1
            print(f"    [SKIP] unknown unit {unit!r} - extend UNIT_TO_SEC deliberately")
            continue
        est_sec = estimate * UNIT_TO_SEC[unit]
        print(f"    measured ({statistic}): {estimate:g} {unit} = {est_sec:.9f} s")
        # 80% 红线是**门**，不是标签：文件头部与 mode_slo docstring 都如此声明。
        # 旧实现把「redline < measured <= SLO」也打印 PASS，等于把 80% 线降级成注释；
        # 若某条在 80% 处不稳定，正确做法是登记 [[excluded]]（owner+expiry），
        # 而不是把阈值改成 100%（那会让门与文档再次分叉）。
        verdict = slo_verdict(est_sec, slo["redline_sec"], slo["slo_sec"])
        if verdict == "pass":
            print("    [PASS] below redline")
        else:
            fails += 1
            if verdict == "fail_redline":
                print(f"    [FAIL] exceeds redline ({slo['redline_display']}), "
                      f"within SLO ({slo['slo_display']})")
            else:
                print(f"    [FAIL] exceeds SLO ({slo['slo_display']})")
    print(f"\n  summary: failed={fails} skipped={skipped}")
    # 三态方言（深审 2026-09-25）：SKIP 意味着该条目未被测量，
    # 存在 SKIP 时零判定不得冒充全绿（"证不了自身读数的门不如无门"）。
    if fails:
        return rc_from_findings(fails)
    if skipped:
        return 2
    return 0


def mode_redline(redlines):
    """实跑 [[redline_exec]] 中 surface=bench 的条目，并按 assert_ns 断言（ADR-278）。

    为什么需要：[[redline]] 的静态 lint 只证明「文件/fn/阈值标记存在」，
    本模式是「红线数值真的被测量」的唯一执行面。criterion 输出必须恰好 1 条
    time 行；0 或多于 1 条 ⇒ rc=2（不可判定），不把 filter 失配冒充成绿。
    """
    import subprocess

    execs = [e for e in redlines.get("redline_exec", [])
             if e.get("surface") == "bench"]
    if not execs:
        print("[UNDECIDABLE] no [[redline_exec]] surface=bench entries")
        return 2
    print("=== Red-line runtime assertions (criterion time vs assert_ns) ===")
    fails = skipped = 0
    for e in execs:
        rid = e["id"]
        limit_ns = int(e["assert_ns"])
        print(f"\n  [{rid}] {e['crate']}/{e['bench']} filter={e['filter']} "
              f"(assert <= {_fmt_ns(limit_ns)})")
        cmd = ["cargo", "bench", "--package", e["crate"], "--bench", e["bench"],
               "--", "--noplot", "--quick", e["filter"]]
        proc = subprocess.run(cmd, capture_output=True, text=True,
                              encoding="utf-8", errors="replace", cwd=ROOT)
        out = (proc.stdout or "") + (proc.stderr or "")
        pu = single_criterion_time(out)
        if pu is None:
            skipped += 1
            print(f"    [SKIP] expected exactly 1 parsable criterion time line "
                  f"(cargo exit={proc.returncode}; filter={e['filter']!r})")
            continue
        estimate, unit = pu
        if unit not in UNIT_TO_SEC:
            skipped += 1
            print(f"    [SKIP] unknown unit {unit!r} - extend UNIT_TO_SEC deliberately")
            continue
        est_ns = estimate * UNIT_TO_SEC[unit] * 1e9
        print(f"    measured: {estimate:g} {unit} = {est_ns:.0f} ns")
        if est_ns <= limit_ns:
            print("    [PASS] below assert_ns")
        else:
            fails += 1
            print(f"    [FAIL] exceeds assert_ns ({_fmt_ns(limit_ns)})")
    print(f"\n  summary: failed={fails} skipped={skipped}")
    if fails:
        return rc_from_findings(fails)
    if skipped:
        return 2
    return 0


# --------------------------------------------------------------------------- ignored 归属门
IGN_ATTR_RE = re.compile(r"^\s*#\[ignore", re.M)
FN_RE = re.compile(r"\bfn\s+([A-Za-z_]\w*)")
# 登记表合法态集合: 写错 state 不能默默当作已登记 —— 否则一个 typo 就能把守护掉。
IGNORED_STATES = {"slo-blocking", "slo-daily", "unignore-target", "manual-only"}


def ignored_inventory():
    """枚举 (crate, 相对路径, 测试函数名) 三元组, 覆盖 src / tests / benches 三处。

    WHY 连 benches 也扫: criterion harness=false 下 `#[ignore]` 是惰性属性
    (不会被 cargo bench 尊重), 但"写了 ignore 却无人跑"的事实必须被登记而不是
    被遗忘 —— 本门要求这类条目显式写 manual-only。
    """
    out = []
    crates_dir = os.path.join(ROOT, "crates")
    for crate in sorted(os.listdir(crates_dir)):
        cdir = os.path.join(crates_dir, crate)
        if not os.path.isdir(cdir):
            continue
        for sub in ("src", "tests", "benches"):
            base = os.path.join(cdir, sub)
            if not os.path.isdir(base):
                continue
            for dirpath, _dirs, files in os.walk(base):
                for name in sorted(files):
                    if not name.endswith(".rs"):
                        continue
                    path = os.path.join(dirpath, name)
                    with open(path, encoding="utf-8-sig", errors="replace") as fh:
                        text = fh.read()
                    for attr in IGN_ATTR_RE.finditer(text):
                        tail = text[attr.end():]
                        fn = FN_RE.search(tail[:2000])
                        if not fn:
                            continue
                        rel = os.path.relpath(path, ROOT).replace(os.sep, "/")
                        out.append((crate, rel, fn.group(1)))
    return out


def mode_ignored(freeze_path=IGNORED_FREEZE_PATH):
    """每个 #[ignore] 测试都必须落在登记态里; 未登记 -> FAIL。

    登记粒度: 精确到 `crate|相对路径#函数名`, 或整文件 `crate|相对路径`
    (函数级条目优先, 覆盖文件级默认)。这是"不跑必须是被登记的决策"的兑现。
    """
    print("=== #[ignore] ownership gate ===")
    registry = read_pipe_table(freeze_path)
    items = ignored_inventory()
    if not registry:
        print(f"[FAIL] registry empty or missing: {os.path.basename(freeze_path)}")
        return 1
    fails = 0
    counts = {}
    for crate, rel, fn in items:
        exact, broad = (crate, f"{rel}#{fn}"), (crate, rel)
        state = None
        if exact in registry:
            state = registry[exact][0]
        elif broad in registry:
            state = registry[broad][0]
        counts[state or "unregistered"] = counts.get(state or "unregistered", 0) + 1
        if state is None:
            fails += 1
            print(f"  [FAIL] unregistered ignored test: {crate} {rel}::{fn}")
        elif state not in IGNORED_STATES:
            fails += 1
            print(f"  [FAIL] unknown state {state!r}: {crate} {rel}::{fn}")
    # 反向防腐: 登记条目指向已不存在的测试 (改名 / 删除测试须同步清单)
    present = {(c, f"{r}#{fn}") for c, r, fn in items} | {(c, r) for c, r, _ in items}
    for key in sorted(set(registry) - present):
        fails += 1
        print(f"  [STALE] registry entry has no matching test: {key[0]} {key[1]}")

    # 棘轮: unignore-target 是已判定但尚未执行的欠债, 只减不增。
    # WHY 需要这个: 登记"应解除"很容易, 真去解除很费事; 没有上限就变成新的
    # “写在清单里就算做过”。上限值记在清单头的 `# ratchet max_unignore_pending = N`。
    cap = read_ratchet_directive(freeze_path, "max_unignore_pending")
    pending = counts.get("unignore-target", 0)
    if cap is None:
        fails += 1
        print("  [FAIL] ratchet directive max_unignore_pending missing from registry head")
    elif not _check(f"ratchet unignore-target {pending} <= {cap}", pending <= int(cap)):
        fails += 1
    print("\n  state counts: " + ", ".join(f"{k}={v}" for k, v in sorted(counts.items())))
    print(f"  total ignored tests: {len(items)}")
    print(f"  RESULT: {'FAIL' if fails else 'PASS'}")
    return rc_from_findings(fails)


def read_ratchet_directive(path, key):
    """从清单头部读 `# ratchet <key> = <value>` 指令; 无则返回 None。"""
    pat = re.compile(rf"^#\s*ratchet\s+{re.escape(key)}\s*=\s*(\d+)\s*$")
    if not os.path.exists(path):
        return None
    with open(path, encoding="utf-8-sig") as fh:
        for raw in fh:
            m = pat.match(raw.strip())
            if m:
                return int(m.group(1))
    return None


# --------------------------------------------------------------------------- selftest
def mode_selftest():
    """夹具注入 —— 证明门禁有牙齿, 而不是第二个"写了不跑"。

    三条断言: 未登记 bench 必红 / 幽灵登记必红 / 干净集必绿。
    全部在临时目录里做, 不触碰真实仓库文件。
    """
    import copy
    import tempfile
    import shutil

    print("=== selftest: the gate must have teeth ===")
    fails = 0
    n_assert = 0
    tmp = tempfile.mkdtemp(prefix="perf_gate_selftest_")
    try:
        fake = os.path.join(tmp, "crates", "fakecrate", "benches")
        os.makedirs(fake)
        with open(os.path.join(fake, "clean_bench.rs"), "w", encoding="utf-8") as fh:
            fh.write("fn main() {}\n")
        inv = [("fakecrate", "clean_bench", "crates/fakecrate/benches/clean_bench.rs")]

        # 真实数据三件套 + I7 临时 workflow 生成器：提到夹具区开头，供"真实路径"断言复用
        # （F66/F67, 2026-09-21）。原先它们各自定义在第 9/10 断言块里，位置在需要它们的
        # 断言之后 —— 于是 6/7/8 只能各抄一份判定，那正是 F66 的病灶。
        real_rl = load_toml(REDLINES_PATH)
        real_td = load_toml(THRESHOLDS_PATH)
        real_fz = read_pipe_table(BENCH_FREEZE_PATH)

        def wf_text(rows, tag):
            p = os.path.join(tmp, f"wf_{tag}.yml")
            with open(p, "w", encoding="utf-8") as fh:
                fh.write("".join(f"          run_bench {a} cargo bench -p {c} --bench {b}\n"
                                 for c, b, a in rows))
            return p

        def inv_rc(td):
            """在**真实** mode_invariants 上跑一份阈值文档, 返回 (rc, 输出)。

            I7 用"由该文档自身 run_bench 生成的临时 workflow 文件"中和掉 —— 否则真仓
            bench_check.yml 的既有红(F1/Q10)会把每一条不变式断言都顶成红, 夹具就退化成
            "永远红"的空断言(F67 实测: 真实 mode_invariants 整个换成 return 0 时,
            24 条断言**零条**转红)。破坏点只注入在被测那一条上, 断言同时核对
            输出里的判据名, 防"因别的原因红"。
            """
            mod = sys.modules[__name__]
            real_wf = mod.BENCH_WORKFLOW_PATH
            mod.BENCH_WORKFLOW_PATH = wf_text([(e["crate"], e["bench"], e["alias"])
                                               for e in td["run_bench"]], "inv")
            try:
                return _capture_out(mode_invariants, real_rl, td, real_fz)
            finally:
                mod.BENCH_WORKFLOW_PATH = real_wf

        def td_with(key, thr, kw, pending=False, cap_delta=0):
            """真实阈值文档的一份副本, 只多出一个夹具键（F67: 破坏必须靶向单条判据）。"""
            d = copy.deepcopy(real_td)
            d["thresholds_ns"][key] = thr
            d["path_keywords"][key] = [kw]
            if pending:
                d["ratchet"]["calibration_pending"] = (
                    list(d["ratchet"]["calibration_pending"]) + [key])
            d["ratchet"]["max_calibration_pending"] = (
                int(d["ratchet"]["max_calibration_pending"]) + cap_delta)
            return d

        # 夹具构造器：一条 run_bench 清单 -> 一份自洽的阈值文档。
        # I5/I6 的规模下限用 skip_scale 绕过，否则每条断言都会被它们抵消。
        rl_gated = {"redline": [], "slo": [{"crate": "fakecrate",
                                            "bench_file": "clean_bench"}]}
        rl_none = {"redline": [], "slo": []}

        def mk_td(pairs):
            return {"thresholds_ns": {"k": 1000}, "path_keywords": {"k": ["k"]},
                    "ratchet": {"max_keyword_overlaps": 0, "calibration_pending": [],
                                "max_calibration_pending": 0},
                    "run_bench": [{"crate": c, "bench": b, "alias": b} for c, b in pairs]}

        def expect(name, got, want):
            nonlocal fails
            nonlocal n_assert
            n_assert += 1
            if _check(f"{name} (got={got} want={want})", got == want):
                return
            fails += 1

        # 断言 1：盘上有、登记无 -> unknown 必被识别
        st, _p1, _p2, _reg = classify(inv, rl_none, mk_td([]), {})
        expect("selftest-1 unregistered bench is classified unknown",
               st[0][3], "unknown")

        # 断言 2：登记了但盘上没有 -> STALE 必红
        rc = _capture(inventory_capturing, inv, rl_gated, mk_td([("fakecrate", "ghost")]),
                      {}, True)
        expect("selftest-2 ghost run_bench entry is fatal", rc, 1)

        # 断言 3：dev-only 登记指向已删文件 -> STALE 必红
        rc = _capture(inventory_capturing, inv, rl_gated, mk_td([]),
                      {("fakecrate", "gone"): ("dev-only", "stale row")}, True)
        expect("selftest-3 ghost dev-only row is fatal", rc, 1)

        # 断言 4：完全受守护的集 -> 必绿（防空转：红绿都得能出）
        rc = _capture(inventory_capturing, inv, rl_gated, mk_td([]), {}, True)
        expect("selftest-4 fully-guarded set is green", rc, 0)

        # 断言 14：dev-only 行与守护机制双重声明 -> 必红（F63 遮蔽假阴性的回归通道）
        #   夹具故意用 rl_gated（slo 已覆盖 clean_bench）+ 同键 dev-only 行，
        #   这正是 2026-09-21 实测到的 event-bus/bus_bench 形状。
        #   编号取 14 = 现有最大号 13 的下一个，**不按位置续号**：本文件已存在 selftest-11/12/13
        #   （真实数据同步、未知旗标、I7 三态），撞号会让 `grep selftest-12` 一次命中两条、
        #   失败归因错对象 —— 这条纪律本身就是本文件"标记须可机检且唯一"的要求。
        rc = _capture(inventory_capturing, inv, rl_gated, mk_td([]),
                      {("fakecrate", "clean_bench"): ("dev-only", "dup row")}, True)
        expect("selftest-14a shadowed dev-only row is fatal", rc, 1)
        # 断言 14b：同 crate 的**另一个** bench 登记 dev-only -> 必绿（特异度对照，
        #   防"freeze 非空就判遮蔽"的假阳性把整张表变成不能用的登记面）
        inv_two = inv + [("fakecrate", "other_bench", "crates/fakecrate/benches/other_bench.rs")]
        rc = _capture(inventory_capturing, inv_two, rl_gated, mk_td([]),
                      {("fakecrate", "other_bench"): ("dev-only", "genuinely unguarded")}, True)
        expect("selftest-14b non-overlapping dev-only row stays green", rc, 0)

        # 断言 5：关键词互为子串双向可检（路径串台的根源）
        expect("selftest-5a overlap short-in-long",
               len(keyword_overlaps({"a": ["mixed"], "b": ["128_mixed"]})), 1)
        expect("selftest-5b overlap long-in-short (reverse iteration order)",
               len(keyword_overlaps({"c": ["diff_incremental_5pct"],
                                     "d": ["incremental_5pct"]})), 1)
        expect("selftest-5c disjoint keywords are clean",
               len(keyword_overlaps({"a": ["wal_"], "b": ["dag/"]})), 0)

        # 断言 6/7/8：三条不变式破坏在**真实** mode_invariants 上必红, 且必须点名对应判据
        #   （F66+F67, 2026-09-21）。原实现走手抄副本 invariants_capturing, 实测把真实
        #   mode_invariants 整个换成 `return 0`（即这道子门被删空）时, 24 条断言**零条**转红,
        #   只有一条本该红的转绿 —— 手抄副本测的是另一段代码, 台账 note 宣称的
        #   "收紧未删债必红"这道牙在那一刻并不真实存在。
        def expect_fatal(name, td, want_rc, tag):
            """rc 与"输出里是否点名该判据"一起断言：只看 rc 会把"因 A 红"记成"因 B 红"。"""
            rc, out = inv_rc(td)
            expect(f"{name} [{tag} reported]", (rc, tag in out), (want_rc, True))

        # 断言 6：100ms 兜底已收紧却仍列债务 -> I4b 必红
        expect_fatal("selftest-6 calibrated-but-still-listed debt is fatal",
                     td_with("zzq_i4b", 5_000, "zzq_i4b_tok", pending=True, cap_delta=1),
                     1, "I4b")

        # 断言 7：债务列表增长未同步上限 -> I4a 必红（阈值仍是兜底值, 所以只有 I4a 能红）
        expect_fatal("selftest-7 ratchet growth is fatal",
                     td_with("zzq_i4a", 100_000_000, "zzq_i4a_tok", pending=True),
                     1, "I4a")

        # 断言 8：阈值键集与关键词键集不等 -> I1 必红（新 bench 只建一张表的典型病灶）
        d8 = copy.deepcopy(real_td)
        d8["path_keywords"].pop(sorted(d8["path_keywords"])[0])
        expect_fatal("selftest-8 key-set mismatch is fatal", d8, 1, "I1")

        # 断言 17：对照 —— 未破坏的真实文档（I7 中和后）必绿。
        #   没有它, 6/7/8 的"红"可能来自夹具自身；这条把"红绿都能出"的最低配补齐。
        expect("selftest-17 invariants control: undamaged table is green",
               inv_rc(copy.deepcopy(real_td))[0], 0)

        # 断言 18：`[slo]` 幽灵必须是 **advisory**（可见但不改 rc）——F60 的观测面补齐，
        #   同时锁住"不许悄悄把它升级成阻塞判据"：Q10 原子批收口前，判红会让正确清理更红。
        rl_ghost = {"redline": [], "slo": [{"crate": "zzq_no_such_crate",
                                            "bench_file": "zzq_no_such_bench"}]}
        rc18a, out18a = _capture_out(inventory_capturing, [], rl_ghost,
                                      mk_td([]), {}, True)
        expect("selftest-18a [slo] ghost announced, rc untouched",
               ("SLO-GHOST" in out18a, rc18a), (True, 0))
        #   特异度对照：只留"文件确实存在"的 slo 行 ⇒ 一声不吭（防空转式常报）
        rl_clean = {"redline": [],
                    "slo": [e for e in real_rl["slo"]
                            if not slo_ghosts({"slo": [e]})]}
        rc18b, out18b = _capture_out(inventory_capturing, [], rl_clean,
                                     mk_td([]), {}, True)
        expect("selftest-18b control: live [slo] rows announce nothing",
               ("SLO-GHOST" in out18b, rc18b), (False, 0))

        # 第 7 枚地雷：criterion 3.x 逐值单位行曾使 mode_slo 崩溃（ValueError
        # float('ns')，2026-09-25 实测）；解析纯函数两方言各一枚断言 + 垃圾行兑底
        # （编号取 20x 而非续用 19x：mode_compare 夹具已占 selftest-19a..19d，
        #   本文件"标记须可机检且唯一"纪律——grep selftest-19a 曾同时命中两处。）
        expect("selftest-20a criterion 2.x line parses (mid, unit)",
               parse_criterion_time("9.902 9.967 10.037 ns"), (9.967, "ns"))
        expect("selftest-20b criterion 3.x per-value-unit line parses",
               parse_criterion_time("68.439 ns 68.483 ns 68.661 ns"), (68.483, "ns"))
        expect("selftest-20c garbage line yields None (SKIP not crash)",
               parse_criterion_time("ns"), None)
        # 20d：混合单位 6-token (criterion 0.5.1 逐值选单位, CI 跨档实测行) 须解析为
        #   (点估计, 其单位); 旧"三单位全等"守卫会 None -> SKIP -> rc=2。
        expect("selftest-20d mixed-unit per-value line parses (est, its unit)",
               parse_criterion_time("960.53 ns 1.2215 \u00b5s 1.2868 \u00b5s"),
               (1.2215, "\u00b5s"))
        # 20e：6-token 但单位槽非已知单位 -> 仍 None (特异度对照, 保住门的牙)
        expect("selftest-20e 6-token with unknown unit-token yields None",
               parse_criterion_time("1.0 zz 2.0 zz 3.0 zz"), None)
        # 20f：ps 单位须可解 (亚纳秒值渲染为 ps), 否则 window_select 等逼近 1 ns 会假红
        expect("selftest-20f ps unit resolves",
               ("ps" in UNIT_TO_SEC,
                parse_criterion_time("500.0 ps 600.0 ps 700.0 ps")),
               (True, (600.0, "ps")))

        # 断言 25：A13 性能门契约（真实文件对拍，失败即 RED）
        formal_bench = _read_text(os.path.join(ROOT, "crates/gsoe-evolution/benches/formal_gate_eval.rs"))
        formal_kws = real_td["path_keywords"]["formal_gate"]
        expect("selftest-26a formal gate keyword tracks /7 bench",
               ("formal_gate/evaluate/7" in formal_kws and "/256" not in formal_kws
                and "formal_gate/evaluate/7" in formal_bench), True)

        rl04 = next(e for e in real_rl["redline"] if e["id"] == "RL-04")
        rl04_text = _read_text(os.path.join(ROOT, rl04["file"]))
        expect("selftest-26b RL-04 has a real 1K bench",
               ("const LARGE_SIZE: usize = 1_000;" in rl04_text
                and "fn single_thread_knn_latency" in rl04_text), True)

        wiki_slo = next(e for e in real_rl["slo"] if e["bench_file"] == "wiki_knn_slo")
        wiki_bench = _read_text(os.path.join(ROOT, "crates/repo-wiki/benches/wiki_knn_slo.rs"))
        expect("selftest-26c wiki KNN outer gate is explicitly median",
               (wiki_slo["name"], wiki_slo.get("statistic"), wiki_slo["filter"],
                "median_latency" in wiki_bench),
               ("wiki_knn_100k_median", "median", "wiki_knn_100k_slo/median_latency", True))

        bench_wf = _read_text(BENCH_WORKFLOW_PATH)
        expect("selftest-26d CI threshold gate uses strict",
               "thresholds --strict" in bench_wf, True)
        expect("selftest-26e bench PR paths cover repo-wiki and gsoe src",
               all(path in bench_wf for path in (
                   "crates/repo-wiki/src/**", "crates/gsoe-evolution/src/**")), True)

        build_script = os.path.join(ROOT, "scripts/measure_build_time.py")
        build_text = _read_text(build_script) if os.path.exists(build_script) else ""
        expect("selftest-26f build-time baseline script is executable and records provenance",
               all(token in build_text for token in (
                   "wall_seconds", "cargo", "check", "--output", "commit", "dirty")), True)

        # 断言 9：真实表必绿（防止自测只测红路径而把真表测挂）
        rc = _capture(lambda: mode_lint(real_rl),)
        expect("selftest-9a real lint is green", rc, 0)
        rc = _capture(lambda: mode_inventory(real_rl, real_td, real_fz))
        expect("selftest-9b real inventory is green", rc, 0)
        rc = _capture(lambda: mode_invariants(real_rl, real_td, real_fz))
        expect("selftest-9c real invariants are green", rc, 0)
        rc = _capture(lambda: mode_ignored())
        expect("selftest-9d real ignored-ownership gate is green", rc, 0)

        # 断言 15/16：另两道子门的**真实路径**负向夹具（F67, 2026-09-21）
        #   反事实复算实测：把 mode_lint / mode_ignored 整个换成 `return 0` 时,
        #   原有 24 条断言零条转红 —— 与 mode_invariants 同病。二者都恰好把输入做成了
        #   参数（mode_lint(redlines) / mode_ignored(freeze_path=...)）, 所以不需要
        #   再造一份手抄判定, 直接喂破坏后的副本即可。
        d15 = copy.deepcopy(real_rl)
        d15["redline"][0]["func"] = "zzq_no_such_fn_xyz"
        rc15, out15 = _capture_out(mode_lint, d15)
        expect("selftest-15a lint: declared fn absent from file is fatal",
               (rc15, ".2 function" in out15), (1, True))
        expect("selftest-15b lint control: undamaged deep copy is green",
               _capture(mode_lint, copy.deepcopy(real_rl)), 0)

        with open(IGNORED_FREEZE_PATH, encoding="utf-8-sig") as fh:
            ign_lines = fh.read().splitlines(True)
        ign_data = [i for i, ln in enumerate(ign_lines)
                    if ln.strip() and not ln.lstrip().startswith("#")]
        p16 = os.path.join(tmp, "ignored_minus_one.txt")
        with open(p16, "w", encoding="utf-8", newline="") as fh:
            fh.writelines(ln for i, ln in enumerate(ign_lines) if i != ign_data[-1])
        rc16, out16 = _capture_out(mode_ignored, p16)
        expect("selftest-16a ignored: dropped registry row is fatal",
               (rc16, "unregistered ignored test" in out16), (1, True))
        p16b = os.path.join(tmp, "ignored_verbatim.txt")
        with open(p16b, "w", encoding="utf-8", newline="") as fh:
            fh.writelines(ign_lines)
        expect("selftest-16b ignored control: verbatim copy is green",
               _capture(mode_ignored, p16b), 0)

        # 断言 19：mode_compare 的负控（F71, 2026-09-22）。该函数此前**零负覆盖**
        # （全库只有定义 + 分派三处引用, selftest 从不调用它）, 而它是 bench_check.yml:408
        # 的 CI 硬阻塞步、"能否删 heredoc 双实现"这一治理决策全压在它的判决上。
        # 夹具用合成键 zz_ns + 自建 criterion 树, 不读真仓 target/（本机无产物也能跑）。
        cmp_td = {"thresholds_ns": {"zz_ns": 1000}, "path_keywords": {"zz_ns": ["zz_fn/"]}}
        cmp_worst = "zz_fn/new/estimates.json"
        cmp_dir = os.path.join(tmp, "crit_zz")
        os.makedirs(os.path.join(cmp_dir, "zz_fn", "new"), exist_ok=True)
        with open(os.path.join(cmp_dir, "zz_fn", "new", "estimates.json"), "w",
                  encoding="utf-8", newline="\n") as fh:
            fh.write('{"median": {"point_estimate": 500.0}}')

        def legacy_log(mark):
            """造一份 heredoc stdout 残影: 一行断言 + 一行 worst group。"""
            pth = os.path.join(tmp, f"legacy_{mark}.log")
            with open(pth, "w", encoding="utf-8", newline="\n") as fh:
                fh.write(f"  zz_ns: {mark} max median = 500.00 ns (threshold < 1000.00 ns)\n")
                fh.write(f"    worst group: {cmp_worst}\n")
            return pth

        rc19a, out19a = _capture_out(mode_compare, cmp_td, cmp_dir, legacy_log("✓"))
        expect("selftest-19a compare control: agreeing heredoc is green",
               (rc19a, "RESULT: PASS" in out19a), (0, True))
        rc19b, out19b = _capture_out(mode_compare, cmp_td, cmp_dir, legacy_log("✗"))
        expect("selftest-19b compare fatal when heredoc and py disagree on a verdict",
               (rc19b, "[DIFF]" in out19b), (1, True))
        p_empty = os.path.join(tmp, "legacy_empty.log")
        with open(p_empty, "w", encoding="utf-8", newline="\n") as fh:
            fh.write("no benchmark asserted here\n")
        rc19c, out19c = _capture_out(mode_compare, cmp_td, cmp_dir, p_empty)
        expect("selftest-19c compare fatal when nothing could be compared (vacuous)",
               (rc19c, "vacuous" in out19c), (1, True))
        rc19d, out19d = _capture_out(mode_compare, cmp_td, cmp_dir,
                                     os.path.join(tmp, "legacy_absent.log"))
        expect("selftest-19d compare undecidable when legacy log is absent",
               (rc19d, "UNDECIDABLE" in out19d), (2, True))

        # 断言 25a-25b：compare 的 --emit-verdict-json（W4a 观测位产物）——
        # 逐键一致判定必须落盘为 JSON：一致例 verdict=agree 且 rc=0，不一致例
        # verdict=disagree 且 rc=1、divergences 计数正确。夹具复用 19x 的合成
        # criterion 树与 legacy_log 生成器，不读真仓 target/。
        vj_path = os.path.join(tmp, "verdict_25.json")
        rc25a, _out25a = _capture_out(mode_compare, cmp_td, cmp_dir,
                                      legacy_log("✓"), vj_path)
        with open(vj_path, encoding="utf-8") as fh:
            vj_agree = json.load(fh)
        expect("selftest-25a compare emits per-key verdict json on agreement",
               (rc25a, vj_agree["keys"]["zz_ns"]["verdict"],
                vj_agree["divergences"]), (0, "agree", 0))
        rc25b, _out25b = _capture_out(mode_compare, cmp_td, cmp_dir,
                                      legacy_log("✗"), vj_path)
        with open(vj_path, encoding="utf-8") as fh:
            vj_dis = json.load(fh)
        expect("selftest-25b compare emits per-key verdict json on divergence",
               (rc25b, vj_dis["keys"]["zz_ns"]["verdict"],
                vj_dis["divergences"]), (1, "disagree", 1))

        # 25c/25d：W4a 起 compare 的真实左源是 thresholds 模式的 tee 落盘
        # （`  [PASS] key: max median = ...` 形态）——PY_ASSERT_RE 解析路径必须有
        # 自己的正负夹具，否则「CI 实际走的形态」恰恰是 selftest 没测的那条。
        def pyfmt_log(passed):
            pth = os.path.join(tmp, f"pyfmt_{'pass' if passed else 'fail'}.log")
            with open(pth, "w", encoding="utf-8", newline="\n") as fh:
                fh.write(f"  [{'PASS' if passed else 'FAIL'}] zz_ns: "
                         f"max median = 500.00 ns (threshold < 1000.00 ns)\n")
                fh.write(f"         worst group: {cmp_worst}\n")
            return pth

        rc25c, out25c = _capture_out(mode_compare, cmp_td, cmp_dir, pyfmt_log(True))
        expect("selftest-25c compare parses thresholds-mode [PASS] log lines",
               (rc25c, "RESULT: PASS" in out25c), (0, True))
        rc25d, out25d = _capture_out(mode_compare, cmp_td, cmp_dir, pyfmt_log(False))
        expect("selftest-25d compare flags divergence from thresholds-mode [FAIL] log",
               (rc25d, "[DIFF]" in out25d), (1, True))

        # 断言 21：C-07/D6 —— thresholds 模式零匹配幽灵键: 默认 advisory 可见不致命,
        #   --strict 计入 fails; 无幽灵键时一声不吭(防空转式常报)。复用断言 19 的
        #   合成 criterion 树(zz_ns 有产物)+ 一个零匹配键, 不读真仓 target/。
        thr_td = {"thresholds_ns": {"zz_ns": 1000, "zz_ghost": 1000},
                  "path_keywords": {"zz_ns": ["zz_fn/"], "zz_ghost": ["zz_absent/"]}}
        rc21a, out21a = _capture_out(mode_thresholds, thr_td, cmp_dir, False, False)
        expect("selftest-21a ghost key: advisory visible, rc untouched",
               ("[SKIP-GHOST]" in out21a, rc21a), (True, 0))
        rc21b, out21b = _capture_out(mode_thresholds, thr_td, cmp_dir, False, True)
        expect("selftest-21b ghost key fatal under --strict",
               (rc21b, "ghost keys are fatal" in out21b), (1, True))
        rc21c, out21c = _capture_out(mode_thresholds, cmp_td, cmp_dir, False, False)
        expect("selftest-21c control: zero ghost keys announce nothing",
               ("[SKIP-GHOST]" in out21c, rc21c), (False, 0))

        # 断言 10：I7 的五种形态（干净/CI 多出/表多出/alias 漂/文件缺失）
        # 前四种用临时 workflow 文件, 不碰真仓的 bench_check.yml。
        # （wf_text 已上提到夹具区开头, 与 inv_rc 共用同一份行格式 —— 两处各写一份
        #   就是"同构靠人工维持", 漂了会让 I7 因错原因红。）
        rb1 = [{"crate": "c1", "bench": "b1", "alias": "a1"}]
        expect("selftest-10a I7 clean when CI list matches table",
               ci_runbench_sync(wf_text([("c1", "b1", "a1")], "clean"), rb1), [])
        expect("selftest-10b I7 fatal when a bench runs in CI unregistered",
               len(ci_runbench_sync(wf_text([("c1", "b1", "a1"), ("c2", "b2", "a2")],
                                            "extra_ci"), rb1)), 1)
        expect("selftest-10c I7 fatal when a registered bench is not run by CI",
               len(ci_runbench_sync(wf_text([], "empty"), rb1)), 1)
        expect("selftest-10d I7 fatal on alias drift",
               len(ci_runbench_sync(wf_text([("c1", "b1", "OTHER")], "alias"), rb1)), 1)
        expect("selftest-10e I7 fatal when the workflow file is missing",
               len(ci_runbench_sync(os.path.join(tmp, "nope.yml"), rb1)), 1)

        # 断言 11：真实 bench_check.yml 与真表对等（I7 在产环境必绿，与自测红路径互补）
        expect("selftest-11 real bench_check.yml is in sync with [[run_bench]]",
               ci_runbench_sync(BENCH_WORKFLOW_PATH, load_toml(THRESHOLDS_PATH)["run_bench"]), [])

        # 断言 11b-11g：I9（R2 M44 的根修）—— 同样必须「有牙」，否则 I9 本身
        # 就是又一条「写在注释里的同步」：真仓对账与红路径缺一不成立。
        def wf_dict_text(keys, tag):
            """生成一份含 THRESHOLDS_NS dict 的 workflow 夹具（与真文同形）。"""
            p = os.path.join(tmp, f"wf_dict_{tag}.yml")
            with open(p, "w", encoding="utf-8") as fh:
                fh.write("          THRESHOLDS_NS = {\n")
                for k in keys:
                    fh.write(f'              "{k}": 1_000,\n')
                fh.write("          }\n")
            return p

        rt9 = {"alpha": 1000, "beta": 2000}
        expect("selftest-11b I9 clean when heredoc key set equals the table",
               ci_threshold_key_sync(wf_dict_text(["alpha", "beta"], "clean"), rt9), [])
        p9_missing = ci_threshold_key_sync(wf_dict_text(["alpha"], "missing"), rt9)
        expect("selftest-11c I9 fatal when a table key is never asserted by CI",
               p9_missing, ["threshold key in [[thresholds_ns]] but never asserted by CI: beta"])
        # 11d：夹具必须**只多不少**——用 ["alpha","ghost"] 会同时构成
        # 「beta 未被断言」+「ghost 未登记」两条分歧，拿 want=1 去期就
        # 是把测例自bug 误读成判据失效（本条首版就这么错了）。
        expect("selftest-11d I9 fatal when heredoc asserts an unregistered key",
               ci_threshold_key_sync(wf_dict_text(["alpha", "beta", "ghost"], "extra"), rt9),
               ["threshold asserted by CI heredoc but absent from [[thresholds_ns]]: ghost"])
        expect("selftest-11e I9 fatal when the workflow file is missing",
               len(ci_threshold_key_sync(os.path.join(tmp, "nope9.yml"), rt9)), 1)
        # 11f：无 dict 时不猜（[]），但 present 探针必须报 False —— 两者合起来
        # 才封住「提取失败被当成无分歧」这个假绿口子。
        no_dict = wf_text([("c1", "b1", "a1")], "nodict")
        expect("selftest-11f I9 neutral without a dict, and the presence probe says so",
               (ci_threshold_key_sync(no_dict, rt9), ci_threshold_dict_present(no_dict)),
               ([], False))
        # 11g：产环境对账 —— 这一条就是本可当场抓住 M44 的断言。
        expect("selftest-11g real bench_check.yml heredoc is in sync with [[thresholds_ns]]",
               ci_threshold_key_sync(BENCH_WORKFLOW_PATH,
                                     load_toml(THRESHOLDS_PATH)["thresholds_ns"]), [])

        # 合流裁决（2026-11-14）：下面两段夹具都保留（两侧各写一族 I10/I11 断言，判据不减）——
        # 22x/23x/24x 来自 HEAD（I10 单对 + I11 可执行性，ADR-278），
        # 11h-11k 来自 feat（I10 三表键集 + I12 值对拍，ADR-235 S1）。
        # 断言 22a-22f：I10（W5.0，PATH_KEYWORDS 双源对拍）—— 与 I9（11b-11g）同构，
        # 必须同样「有牙」：真仓对账 + 红路径缺一不成立。编号取 22x：19x/20x/21x 已被
        # mode_compare/解析/ghost-key 夹具占用，不按位置续号（本文件标记唯一性纪律）。
        # 注：夹具走 _pathkeywords_sync_from_text 纯文本内核，零文件 I/O、零路径构造。
        def pk_heredoc(keys):
            """I10 夹具：heredoc dict 形状的纯文本（与真文同形，无文件写入）。"""
            return ("          PATH_KEYWORDS = {\n"
                    + "".join(f'              "{k}": ["{k}"],\n' for k in keys)
                    + "          }\n")

        rt10 = {"alpha", "beta"}
        expect("selftest-22a I10 clean when heredoc key set equals the table",
               _pathkeywords_sync_from_text(pk_heredoc(["alpha", "beta"]), rt10), [])
        expect("selftest-22b I10 fatal when a table key is missing from heredoc",
               _pathkeywords_sync_from_text(pk_heredoc(["alpha"]), rt10),
               ["path_keywords key in [[path_keywords]] but never present in CI heredoc: beta"])
        expect("selftest-22c I10 fatal when heredoc carries an unregistered key",
               _pathkeywords_sync_from_text(pk_heredoc(["alpha", "beta", "ghost"]), rt10),
               ["path_keywords key in CI heredoc but absent from [[path_keywords]]: ghost"])
        expect("selftest-22d I10 fatal when the workflow file is missing",
               len(ci_pathkeywords_key_sync("selftest_no_such_workflow/nope10.yml", rt10)), 1)
        # 21e：无 dict 时不猜（[]），但 present 探针必须报 False —— 与 11f 同理，
        # 封住「提取失败被当成无分歧」的假绿口子。
        no_pkdict = wf_text([("c1", "b1", "a1")], "nopkdict")
        expect("selftest-22e I10 neutral without a dict, and the presence probe says so",
               (ci_pathkeywords_key_sync(no_pkdict, rt10), ci_pathkeywords_dict_present(no_pkdict)),
               ([], False))
        # 21f：产环境对账 —— 本可当场抓住 hnsw_tiered 漏接的断言。
        expect("selftest-22f real bench_check.yml heredoc is in sync with [[path_keywords]]",
               ci_pathkeywords_key_sync(BENCH_WORKFLOW_PATH,
                                        set(load_toml(THRESHOLDS_PATH)["path_keywords"])), [])

        # 断言 23a-23i：I11 性能契约可执行性（ADR-278）。
        # 纯函数夹具：零 cargo、零文件 I/O，只破坏被测那一条（F67 纪律）。
        def _ce(rule, bench_pairs=None, slo_wf="", exec_wf=""):
            return contract_exec_problems(rule, bench_pairs or set(), slo_wf, exec_wf)

        ce_clean = {
            "redline": [{"id": "R1"}],
            "slo": [{"name": "S1"}],
            "redline_exec": [{"id": "R1", "surface": "bench", "crate": "c",
                              "bench": "b", "filter": "f", "assert_ns": 1000}],
            "excluded": [],
        }
        ce_wired = "python3 scripts/check_perf_redlines.py slo\n"
        expect("selftest-23a I11 clean when every contract has an execution path",
               _ce(ce_clean, {("c", "b")}, "", ce_wired), [])
        ce_noexec = copy.deepcopy(ce_clean)
        ce_noexec["redline_exec"] = []
        expect("selftest-23b I11 fatal when a redline has no execution path",
               any("no execution path" in p
                   for p in _ce(ce_noexec, {("c", "b")}, "", ce_wired)), True)
        ce_unknown = copy.deepcopy(ce_clean)
        ce_unknown["redline_exec"][0]["id"] = "R2"
        expect("selftest-23c I11 fatal when exec maps an unknown id",
               any("maps unknown id" in p
                   for p in _ce(ce_unknown, {("c", "b")}, "", ce_wired)), True)
        ce_noowner = copy.deepcopy(ce_clean)
        ce_noowner["redline_exec"] = []
        ce_noowner["excluded"] = [{"id": "R1", "owner": "", "expiry": "2099-01-01",
                                   "reason": "x"}]
        expect("selftest-23d I11 fatal when an exclusion has no owner",
               any("missing owner" in p
                   for p in _ce(ce_noowner, {("c", "b")}, "", ce_wired)), True)
        ce_expired = copy.deepcopy(ce_noowner)
        ce_expired["excluded"][0]["owner"] = "o"
        ce_expired["excluded"][0]["expiry"] = "2000-01-01"
        expect("selftest-23e I11 fatal when an exclusion is expired",
               any("expired" in p
                   for p in _ce(ce_expired, {("c", "b")}, "", ce_wired)), True)
        expect("selftest-23f I11 fatal when the bench target is missing",
               any("bench file not found" in p
                   for p in _ce(ce_clean, set(), "", ce_wired)), True)
        expect("selftest-23g I11 fatal when perf_redline.yml never calls `slo`",
               any("no execution caller" in p
                   for p in _ce(ce_clean, {("c", "b")}, "", "")), True)
        ce_dup = copy.deepcopy(ce_clean)
        ce_dup["redline_exec"].append(copy.deepcopy(ce_dup["redline_exec"][0]))
        expect("selftest-23h I11 fatal on duplicate exec id",
               any("duplicate [[redline_exec]]" in p
                   for p in _ce(ce_dup, {("c", "b")}, "", ce_wired)), True)
        # 产环境对账：真实表 + 真实 workflow + 真实 bench 清单必须全可执行。
        expect("selftest-23i real perf tables are fully executable",
               contract_exec_problems(
                   real_rl, {(c, b) for c, b, _r in bench_inventory()},
                   _read_text(SLO_WORKFLOW_PATH),
                   _read_text(PERF_EXEC_WORKFLOW_PATH)),
               [])

        # 断言 24a-24e：SLO 判决语义（ADR-278）—— 80% 红线是门不是标签；
        # 多 time 行必须不可判定而不是"读第一条"。
        expect("selftest-24a SLO below redline passes",
               slo_verdict(0.5, 0.8, 1.0), "pass")
        expect("selftest-24b SLO between redline and SLO is RED (80% is a gate)",
               slo_verdict(0.9, 0.8, 1.0), "fail_redline")
        expect("selftest-24c SLO above SLO is RED",
               slo_verdict(1.1, 0.8, 1.0), "fail_slo")
        one_time = "  time:   [1.0000 ms 1.1000 ms 1.2000 ms]\n"
        two_time = one_time + "  time:   [2.0000 ms 2.1000 ms 2.2000 ms]\n"
        expect("selftest-24d exactly one time line is parsed",
               single_criterion_time(one_time) is not None, True)
        expect("selftest-24e zero or multiple parsable measurements are undecidable",
               (single_criterion_time(""), single_criterion_time(two_time)),
               (None, None))
        # 24f：有 baseline 时 criterion 会多打一个 change: 块（单位 %），
        # 它不是时长测量；旧「数 time 行」实现会把正常运行误判成不可判定（RL-07 实测）。
        change_block = (
            "                 change:\n"
            "                        time:   [-21.964% -20.163% -18.289%] "
            "(p = 0.05 > 0.05)\n"
        )
        expect("selftest-24f criterion change block does not make the measurement ambiguous",
               single_criterion_time(one_time + change_block), (1.1, "ms"))
        # 11h/11i：I10/I12 的产环境对账（ADR-235 S1）。11h 若红，说明「阈值登记了但
        # 关键词缺项」——那正是 hnsw_tiered 从 2026-09-26 起空转六周的真实形态。
        # W4a 双形态：heredoc 双 dict 仍在 → 真仓全量对账（旧语义）；已整体删除
        # → 对拍面无左源，退化为「成对删除」断言（只允许双缺，单缺一份 = 删除不
        # 完整的半态）——与 mode_invariants 的成对前置同一语义，防 selftest 与
        # 判据面各说各话。
        _td_real = load_toml(THRESHOLDS_PATH)
        _pk_probs, _val_probs = ci_table_sync(
            BENCH_WORKFLOW_PATH, _td_real["thresholds_ns"], _td_real["path_keywords"])
        if ci_table_dicts_present(BENCH_WORKFLOW_PATH):
            expect("selftest-11h real PATH_KEYWORDS keys lock-step with THRESHOLDS_NS + TOML",
                   _pk_probs, [])
            expect("selftest-11i real heredoc threshold values == TOML values",
                   _val_probs, [])
        else:
            _retired_pair = (ci_threshold_dict_present(BENCH_WORKFLOW_PATH),
                             ci_pathkeywords_dict_present(BENCH_WORKFLOW_PATH))
            expect("selftest-11h heredoc retired as a pair (W4a)",
                   _retired_pair, (False, False))
            expect("selftest-11i no half-dict left behind by heredoc removal (W4a)",
                   _retired_pair, (False, False))

        # W4a：heredoc 已从真 workflow 删除，11j/11k 的基座改为从真实 TOML 两表
        # 合成的 heredoc 形状文本（键/值均真实）——红路径（数值漂移 / 缺关键词）
        # 的判定力不再依赖真 yml 里还留着一份 heredoc。
        def _synth_heredoc_wf(thr_table, kw_table):
            buf = ["          THRESHOLDS_NS = {\n"]
            for k, v in thr_table.items():
                buf.append(f'              "{k}": {int(v):_},\n')
            buf.append("          }\n")
            buf.append("          PATH_KEYWORDS = {\n")
            for k, kws in kw_table.items():
                joined = ", ".join(f'"{w}"' for w in kws)
                buf.append(f'              "{k}": [{joined}],\n')
            buf.append("          }\n")
            return "".join(buf)

        _real_wf = _synth_heredoc_wf(_td_real["thresholds_ns"],
                                     _td_real["path_keywords"])

        # 11j：数值漂移必红（副本里把 hnsw 的 heredoc 值改大）—— 键集仍相等，
        # 所以只有 I12 能抓，正好证明 I10 不是它的替代品。
        drift, n_drift = re.subn(r'("hnsw_tiered":\s*)[0-9_]+', r'\g<1>99_000_000',
                                 _real_wf, count=1)
        assert n_drift == 1, "fixture anchor missing: hnsw_tiered heredoc value line"
        drift_path = os.path.join(tmp, "wf_value_drift.yml")
        with open(drift_path, "w", encoding="utf-8", newline="\n") as fh:
            fh.write(drift)
        _, drift_probs = ci_table_sync(drift_path, _td_real["thresholds_ns"],
                                       _td_real["path_keywords"])
        expect("selftest-11j heredoc value drift is fatal",
               (len(drift_probs), all("hnsw_tiered" in p for p in drift_probs)), (1, True))

        # 11k：关键词缺项必红（副本里删掉那一行）—— 这就是修复前的真实形态。
        missing, n_missing = re.subn(r'\n\s*"hnsw_tiered":\s*\[[^\]]*\],', "", _real_wf,
                                     count=1)
        assert n_missing == 1, "fixture anchor missing: hnsw_tiered keyword line"
        missing_path = os.path.join(tmp, "wf_keyword_missing.yml")
        with open(missing_path, "w", encoding="utf-8", newline="\n") as fh:
            fh.write(missing)
        missing_probs, _ = ci_table_sync(missing_path, _td_real["thresholds_ns"],
                                         _td_real["path_keywords"])
        expect("selftest-11k missing PATH_KEYWORDS entry is fatal and names the key",
               (bool(missing_probs), all("hnsw_tiered" in p for p in missing_probs)),
               (True, True))

        # 断言 12/13：入口契约（F18 + F29）—— 过了 main() 的码才算数，
        # 只在注释里写"0=通过/1=违反/2=不可判定"不算（那是另一道"写了不跑"）。
        # 12：拼错的旗标必退 2（不可判定），而不是静默降级去跑默认模式拿一份没请求的判定。
        expect("selftest-12 unknown flag is undecidable, not a silent default run",
               _capture(main, ["--lit"]), 2)
        # 13：--help 是一次被满足的请求 -> 0；旧码退 2，会让收口清单把"看过用法"记成不可判定。
        expect("selftest-13 --help is a successful request, not an error",
               _capture(main, ["--help"]), 0)
    finally:
        shutil.rmtree(tmp, ignore_errors=True)
    # 断言条数自报：文档不得写死这个数字（写死 = 下一道“写了不跑”与跨文档漂移）
    verdict = (f"PASS (all {n_assert} assertions held)" if not fails
               else f"FAIL ({fails}/{n_assert} assertion(s) violated)")
    print(f"\n  RESULT: {verdict}")
    # F18: 条数留在上面的 RESULT 载荷里；rc 只答"有没有违规"。归一前 rc=fails，
    # "2 条断言被违反"会退 2，撞方言里 2=不可判定 —— 确定的红被记成状态未知。
    return rc_from_findings(fails)


def inventory_capturing(inv, rl, td, fz, skip_scale=False):
    """mode_inventory 的夹具入口：注入清单后调用**真实函数**（判定只有一份）。

    WHY 改写（2026-09-21 F66）：原实现是手抄一份"同构判定"（unknown + 两个 STALE 差集），
      于是 ① 我给 mode_inventory 加的新规则（dev-only 遮蔽 [SHADOW]）夹具永远测不到 ——
      实测 selftest-11a 在改写前 got=0 而真实 mode_inventory 同输入 rc=1；
      ② "夹具全绿"与"生产判定有牙"脱钩，正是本文件反复在治的"同构靠人工维持"病灶
      （同族前例：check_dependency_rules 的 .sh/.ps1 各写一份判据、两份 perf 门双双不跑）。
      skip_scale 保留仅为兼容既有调用点；mode_inventory 本身无规模下限依赖。
    """
    mod = sys.modules[__name__]
    real = mod.bench_inventory
    mod.bench_inventory = lambda: inv
    try:
        return mode_inventory(rl, td, fz)
    finally:
        mod.bench_inventory = real


def _capture(fn, *args):
    """静默执行 fn (selftest 不打扰真实输出)。"""
    import contextlib
    import io

    buf = io.StringIO()
    with contextlib.redirect_stdout(buf):
        return fn(*args)


def _capture_out(fn, *args):
    """同 _capture, 但把输出一起返回 —— 断言"哪一条判据红的"要靠它。

    WHY: 只看 rc 的负向夹具会把"因 A 红"和"因 B 红"记成同一件事;
      本文件 2026-09-21 的 F63/F66/F67 三连全栽在这种"计数对得上、原因对不上"上。
    """
    import contextlib
    import io

    buf = io.StringIO()
    with contextlib.redirect_stdout(buf):
        rc = fn(*args)
    return rc, buf.getvalue()


# --------------------------------------------------------------------------- main
VALUE_FLAGS = ("--criterion-dir", "--legacy-out", "--emit-verdict-json")
# F29: 显式白名单 —— 新增旗标必须写进这里，否则 main 会拒绝而不是静默忽略它。
KNOWN_FLAGS = ("--selftest", "--json", "--strict", "--help", "-h", "--static-only")


def rc_from_findings(n):
    """F18: 把"违规条数"归一成退出码 —— rc 只回答有没有, 条数留在载荷里。

    WHY 必须归一：POSIX 退出码是 mod-256 的。归一前 mode_* 把**条数**直接当 rc 返回，
    于是"2 条违规"撞上方言里 2=不可判定（确定的红被记成状态未知），
    而 256 条违规会退 **0**（实测 `sys.exit(256)` 的 rc 就是 0）—— 确定的一大堆红变成绿。
    """
    return 1 if n else 0


def main(argv):
    flags = {a for a in argv if a.startswith("-")}
    # --help 必须显式返回，不能掉进默认模式：未支持时它会被当作“无模式”而跑完整套件
    # 并以非零退出（本会话实测踩到：调用者会误读为“检查失败”）。
    # F18: 归一后走 0 —— 打印用法是**成功完成一次请求**，不是错误；旧代码退 2 会让
    # 收口清单把它记成"不可判定"（与"未知参数"同码）。未知参数仍退 2（见下方）。
    if {"--help", "-h"} & flags:
        print(__doc__)
        return 0
    # F29: 未知**旗标**过去被整个忽略 —— `--lit` 会当作"没给模式"而跑默认 static 全套，
    # 于是拼错一个字母就可能拿到一次"我没请求的判定"（若那套恰好全绿就是假绿）。
    # 与 run_gate_manifest.py 的 F24 同族，这里同治：拒绝并退 2，不降级成默认模式。
    unknown = sorted(flags - set(KNOWN_FLAGS) - set(VALUE_FLAGS))
    if unknown:
        print("用法: py -3 scripts/check_perf_redlines.py "
              "[--selftest|--static-only|MODE] [--json] [--strict] "
              "[--criterion-dir D] [--legacy-out F] [--emit-verdict-json F]")
        print("  MODE = all|static|lint|inventory|invariants|thresholds|compare|"
              "slo|redline|ignored|emit-ignored|emit-slo-filter|"
              "emit-slo-daily-filter|emit-overlaps")
        print(f"[UNDECIDABLE] 未知旗标: {' '.join(unknown)} —— 未执行任何判据；"
              "不把拼错的旗标降级成「跑默认模式」")
        return 2
    if "--selftest" in flags:
        return mode_selftest()

    as_json = "--json" in flags
    strict = "--strict" in flags
    criterion_dir = os.path.join(ROOT, "target", "criterion")
    legacy_out = None
    verdict_json = None
    # 位置参数 = 排除选项名与它们的值。之前只剔了选项名, 值会混进 modes,
    # 靠"取第一个"侥幸不出错; 现在是显式剔除, 不再依赖顺序。
    consumed = set()
    for opt in VALUE_FLAGS:
        if opt in argv:
            i = argv.index(opt)
            if i + 1 >= len(argv):
                print(f"[UNDECIDABLE] {opt} needs a value")
                return 2
            if opt == "--criterion-dir":
                criterion_dir = argv[i + 1]
            elif opt == "--legacy-out":
                legacy_out = argv[i + 1]
            else:
                verdict_json = argv[i + 1]
            consumed.update({i, i + 1})
    # W4a：compare 的逐键判定落盘路径缺省取环境变量 CHIMERA_PERF_VERDICT_JSON
    # （bench_check.yml compare 步以 env 形式声明产物位置，命令行旗标优先）。
    # 环境缺省不算「旗标缺失」——compare 的判据面仍是 --legacy-out，verdict json
    # 只是观测产物，缺省不请求就根本不写。
    verdict_json = verdict_json or os.environ.get("CHIMERA_PERF_VERDICT_JSON") or None
    modes = [a for idx, a in enumerate(argv)
             if not a.startswith("-") and idx not in consumed]

    mode = modes[0] if modes else "all"
    redlines = load_toml(REDLINES_PATH)
    thresholds_doc = load_toml(THRESHOLDS_PATH)
    freeze = read_pipe_table(BENCH_FREEZE_PATH)

    if mode in ("all", "--static-only", "static"):
        # CI 阻塞门: 全部子检查均为静态(零 cargo 调用、秒级)。ignored 门一并计入:
        # 它防的是同一病灶 —— “写了不跑”从 bench 延伸到测试, 不该只登记不把关。
        sub = {
            "lint": mode_lint(redlines),
            "inventory": mode_inventory(redlines, thresholds_doc, freeze),
            "invariants": mode_invariants(redlines, thresholds_doc, freeze),
            "ignored": mode_ignored(),
        }
        # F17: 各子模式各自打一条 RESULT:, 最后一条常是 PASS ⇒ 任何"读末行"的人/
        # 日志抓取器会把 rc!=0 的运行读成绿。退出码才是权威, 故末行必须由它派生。
        # F18: rc 归一为 0/1，"哪些子模式红了"写进载荷。原先 rc=sum(条数)，
        # 于是"2 条违规"被读成方言里的 2=不可判定，而 256 条会退 0（POSIX 是 mod-256）。
        failing = [k for k, v in sub.items() if v]
        rc = rc_from_findings(len(failing))
        print(f"\nVERDICT: {'PASS' if rc == 0 else 'FAIL'}"
              f" (rc={rc}, failing_submodes="
              f"{failing if failing else 'none'})")
        return rc
    if mode == "lint":
        return mode_lint(redlines)
    if mode == "inventory":
        return mode_inventory(redlines, thresholds_doc, freeze)
    if mode == "invariants":
        return mode_invariants(redlines, thresholds_doc, freeze)
    if mode == "thresholds":
        return mode_thresholds(thresholds_doc, criterion_dir, as_json, strict)
    if mode == "compare":
        if not legacy_out:
            print("[UNDECIDABLE] compare mode needs --legacy-out <CI threshold assertion stdout file>")
            return 2
        return mode_compare(thresholds_doc, criterion_dir, legacy_out, verdict_json)
    if mode == "slo":
        return mode_slo(redlines)
    if mode == "redline":
        return mode_redline(redlines)
    if mode == "ignored":
        return mode_ignored()
    if mode == "emit-ignored":
        # 只打印现有登记表缺的那些行（新/改名测试），存量的 state 不越推
        registry = read_pipe_table(IGNORED_FREEZE_PATH)
        missing = []
        for crate, rel, fn in ignored_inventory():
            if (crate, f"{rel}#{fn}") not in registry and (crate, rel) not in registry:
                missing.append(f"{crate}|{rel}#{fn}|UNSET|TODO register reason")
        print("\n".join(missing) if missing else "# registry already covers every ignored test")
        print(f"# unregistered: {len(missing)}")
        return 1 if missing else 0
    if mode in ("emit-slo-filter", "emit-slo-daily-filter"):
        # 从归属清单生成 nextest -E 表达式，让 CI 工文件不再手写第二份真值源
        # （写死列表 = 清单与 workflow 必漂）。
        #
        # 两个实测约束（nextest 0.9.143，2026-08-31）:
        #   ① `binary(^name$)` 与 `binary(^pkg::name$)` 都零匹配（锚定式跟显示名不同形），
        #      而 `binary(name)` 可匹配；同理只有 `test(<name>)` 不锚定时生效。
        #   ② 因此改用**测试粒度 + 不锚定**，并靠下面的子串碰撞自证保证精确性：
        #      若某目标测试名是其他 ignored 测试名的子串，一个算子会多选→必须拒绝生成。
        #
        # 两个 mode 的唯一差别是**取哪一态**（同一份代码 ⇒ 两门不会各自漂）:
        #   emit-slo-filter       → slo-blocking（A1 集：release 阻塞门）
        #   emit-slo-daily-filter → slo-daily  （A2 集：每日观测门）
        # WHY A2 必须是**显式包含** slo-daily 集而不是 `not(A1)`:
        #   `not(A1)` 会把 manual-only 一并选中（manual-only 的语义是「刻意不接入
        #   自动通道」），与登记表 wired 字段自相矛盾；显式包含后 manual-only 不再
        #   被每日 job 拉起（其中含需 >=8 GiB 内存的 100K 档，本就会超时）。
        state = "slo-blocking" if mode == "emit-slo-filter" else "slo-daily"
        registry = read_pipe_table(IGNORED_FREEZE_PATH)
        # WHY 去重（2026-12-04）:同一函数名可能出现在多个 crate 的登记表行里
        # （nextest 的 `test()` 算子按**测试名**匹配，跨 binary 同名即同一个算子），
        # 保留重复会让表达式里出现同一个算子两次 —— 语义无害但读起来像 bug。
        targets = sorted({
            fn for (_crate, key), (st, _r) in registry.items()
            if st == state and "#" in key
            for fn in [key.split("#")[1]]
        })
        if not targets:
            print(f"[FAIL] no {state} entries in registry", file=sys.stderr)
            return 1
        all_names = sorted(
            fn for (_c, key), _v in registry.items() if "#" in key for fn in [key.split("#")[1]]
        )
        # WHY 只与「非目标」名比对（2026-12-04 订正）:
        #   `test()` 算子是不锚定子串匹配 —— 目标名 a 若为另一 ignored 名 b 的子串，
        #   算子会连 b 一起选中。只有当 **b 不在本 target 集内**时这才是过选；
        #   若 a、b 同属本集（例：test_is_active_hashset_o1_performance 与
        #   test_is_active_hashset_o1_performance_hit 同为 slo-daily），选中两者
        #   恰是本意 —— 旧口径会把这种合法同集前缀误判为碰撞并拒绝生成。
        target_set = set(targets)
        collisions = [
            (a, b)
            for a in targets
            for b in all_names
            if a != b and a in b and b not in target_set
        ]
        if collisions:
            for a, b in collisions:
                print(f"[FAIL] {state} name {a!r} is a substring of non-target {b!r} "
                      "- `test()` filter is unanchored, so it would over-select", file=sys.stderr)
            return 1
        print(" | ".join(f"test({t})" for t in targets))
        print(f"# targets: {len(targets)}, collisions: 0", file=sys.stderr)
        return 0
    if mode == "emit-overlaps":
        print(f"max_keyword_overlaps = {len(keyword_overlaps(thresholds_doc['path_keywords']))}")
        return 0
    print(f"[UNDECIDABLE] unknown mode: {mode}")
    print(__doc__)
    return 2


if __name__ == "__main__":
    # F30 → F32：守卫本身收进 scripts/gate_rc.py（单一真值源，16 个门脚本共用一份）。
    # 本会话实测过一次 `set - tuple` 的 TypeError 让 python 以 **1** 退出 —— 崩溃伪装成红
    # 比伪装成绿更隐蔽：台账会把它当成"已知的待修红"消化掉，从此无人回查它跑没跑过判据。
    import gate_rc
    sys.exit(gate_rc.run(lambda: main(sys.argv[1:])))
