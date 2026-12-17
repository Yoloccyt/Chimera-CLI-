#!/usr/bin/env python3
# =============================================================================
# check_l8_governance_invariants.py - L8 治理不变量门（G-175，ADR-394~397）
# =============================================================================
# WHY this gate exists
#   L8 Parliament Round 2 修复的五类缺陷都能通过编译与既有单测，单靠 reviewer
#   肉眼无法防止回潮：
#     C1  DECB 冷却期一刀切 early-return，把紧急降级/关键升级一并吞掉；
#     C2  成本记账双路径手搓/残留已删 DecbCostCallback（微元未换算、ttft_ms 冒充上下文加载）；
#         现单路径：from_session_micro（÷MICRO_PER_CENT）仅 cost_subscriber 调用，
#         cost_callback.rs 已删（Q-R2-4），重现或标识符残留即违规；
#     C3  投票期 Consensus::Vetoed 只改返回值、不发 SkepticVeto（前置否决有发、投票否决静默）；
#     C4  parliament 残留 async-trait 宏依赖（原生 async fn in trait 已可替代）；
#     C5  ImmuneSystem 自持 membrane_thickness: AtomicU8，与 MembraneController 双真值源。
#   本门用语义词法（复用 check_l0_purity.blank_rust / test_tail_mask）剔除注释、
#   字符串字面量与 #[cfg(test)] 模块后做结构化判定：提到禁用词的注释/测试夹具不误报，
#   锚点消失/文件缺失一律退 2（不可判定），绝不把「没看见」当「已合规」。
#
# Exit dialect (shared with gate_rc): 0 全过 / 1 有违规 / 2 文件缺失或锚点不可解析
#
# Usage:
#   py -3 scripts/check_l8_governance_invariants.py
#   py -3 scripts/check_l8_governance_invariants.py --root <path>
#   py -3 scripts/check_l8_governance_invariants.py --selftest
#   py -3 scripts/check_l8_governance_invariants.py --json
# =============================================================================
import argparse
import json
import os
import re
import sys
import tempfile
import tomllib
from pathlib import Path

HERE = os.path.dirname(os.path.abspath(__file__))
if HERE not in sys.path:
    sys.path.insert(0, HERE)

import check_l0_purity as purity  # noqa: E402  (共享 Rust 词法器 + #[cfg(test)] mod 掩码)

ROOT = Path(__file__).resolve().parents[1]

GOVERNOR_RS = "crates/decb-governor/src/governor.rs"
TYPES_RS = "crates/decb-governor/src/types.rs"
# Q-R2-4（ADR-399）：DecbCostCallback 已删除；该文件缺失是预期态，存在即违规（非必需文件）
COST_CALLBACK_RS = "crates/decb-governor/src/cost_callback.rs"
COST_SUBSCRIBER_RS = "crates/decb-governor/src/cost_subscriber.rs"
DECB_SRC = "crates/decb-governor/src"

PIPELINE_RS = "crates/parliament/src/debate/pipeline.rs"
DEBATE_MOD_RS = "crates/parliament/src/debate/mod.rs"
PARLIAMENT_SRC = "crates/parliament/src"
PARLIAMENT_TOML = "crates/parliament/Cargo.toml"
IMMUNE_RS = "crates/parliament/src/immune_system.rs"
MEMBRANE_RS = "crates/parliament/src/immune_system/membrane.rs"


# --------------------------------------------------------------------------
# 词法与结构辅助
# --------------------------------------------------------------------------
def production_code(text):
    """剥离注释、字符串字面量与内联 #[cfg(test)] mod 块，逐行保留换行与偏移。"""
    code = purity.blank_rust(text)
    lines = code.split("\n")
    mask = purity.test_tail_mask(lines)
    return "\n".join(" " * len(line) if masked else line for line, masked in zip(lines, mask))


def _line_of(code, pos):
    return code.count("\n", 0, pos) + 1


def _matching_brace(code, open_pos):
    depth = 0
    for i in range(open_pos, len(code)):
        if code[i] == "{":
            depth += 1
        elif code[i] == "}":
            depth -= 1
            if depth == 0:
                return i
    return -1


def _extract_fn(code, fn_name):
    """返回首个带函数体的 `fn <fn_name>` 的 (fn_start, body_open, body_close)；无则 None。"""
    pat = re.compile(r"\bfn\s+" + re.escape(fn_name) + r"\s*(?:<[^>]*>)?\s*\(")
    for m in pat.finditer(code):
        brace = code.find("{", m.end())
        semi = code.find(";", m.end())
        if brace == -1 or (semi != -1 and semi < brace):
            continue
        close = _matching_brace(code, brace)
        if close != -1:
            return m.start(), brace, close
    return None


def _enclosing_if_conditions(body, target_pos):
    """找出所有条件块包住 target_pos 的 `if <cond> { ... }`，返回 (cond_start, cond_end, cond_text)。"""
    found = []
    for m in re.finditer(r"\bif\b", body[:target_pos]):
        i = m.end()
        paren = bracket = 0
        while i < len(body):
            ch = body[i]
            if ch == "(":
                paren += 1
            elif ch == ")":
                paren -= 1
            elif ch == "[":
                bracket += 1
            elif ch == "]":
                bracket -= 1
            elif ch == "{" and paren == 0 and bracket == 0:
                break
            i += 1
        if i >= len(body):
            continue
        close = _matching_brace(body, i)
        if close != -1 and i < target_pos < close:
            found.append((m.end(), i, body[m.end():i]))
    return found


def _read_prod(root, rel):
    """读取并词法净化生产代码；缺文件/读取失败返回 (None, err)。"""
    path = Path(root) / rel
    if not path.is_file():
        return None, "UNDECIDABLE: %s 不存在" % rel
    try:
        text = path.read_text(encoding="utf-8")
    except (OSError, UnicodeDecodeError) as exc:
        return None, "UNDECIDABLE: 无法以 UTF-8 读取 %s (%s)" % (rel, exc)
    return production_code(text), None


def _rs_files(root, rel_dir):
    d = Path(root) / rel_dir
    if not d.is_dir():
        return None
    return sorted(p for p in d.rglob("*.rs") if p.is_file())


# --------------------------------------------------------------------------
# C1：DECB switch_tier 冷却分支前必须经 is_critical_escalation 守卫
# --------------------------------------------------------------------------
def check_c1(root):
    code, err = _read_prod(root, GOVERNOR_RS)
    if err:
        return 2, ["[C1] " + err]
    span = _extract_fn(code, "switch_tier")
    if span is None:
        return 2, ["[C1] UNDECIDABLE: %s 未找到带函数体的 switch_tier（锚点消失）" % GOVERNOR_RS]
    body = code[span[1]:span[2] + 1]
    body_line = _line_of(code, span[1])

    lag_m = re.search(r"\btier_switch_lag_ms\b", body)
    mut_m = re.search(r"\bstate\s*\.\s*current_tier\s*=(?!=)", body)
    if not lag_m or not mut_m or lag_m.start() > mut_m.start():
        return 2, [
            "[C1] UNDECIDABLE: switch_tier 内未按序找到 tier_switch_lag_ms 冷却段与 "
            "state.current_tier 赋值锚点"
        ]
    ret_m = re.search(r"\breturn\b", body[lag_m.start():mut_m.start()])
    if not ret_m:
        return 2, [
            "[C1] UNDECIDABLE: switch_tier 冷却段与档位赋值之间未找到 early-return 锚点"
        ]
    ret_pos = lag_m.start() + ret_m.start()

    calls = list(re.finditer(r"\bis_critical_escalation\s*\(", body))
    if not calls:
        return 1, [
            "[C1] %s:%d switch_tier 未调用 is_critical_escalation，"
            "tier_switch_lag_ms 冷却期会一并阻断关键升级/紧急降级"
            % (GOVERNOR_RS, body_line + _line_of(body, ret_pos) - 1)
        ]

    conds = _enclosing_if_conditions(body, ret_pos)
    guarded_vars = set()
    for m in re.finditer(
        r"\blet\s+(?:mut\s+)?([A-Za-z_]\w*)\s*(?::[^=;]+)?=\s*[^;]*\bis_critical_escalation\s*\([^;]*;",
        body[:ret_pos],
    ):
        guarded_vars.add(m.group(1))

    for call in calls:
        if call.start() > ret_pos:
            continue
        for c_start, _c_end, cond_text in conds:
            if c_start <= call.start() < _c_end:
                return 0, []
            if any(re.search(r"\b" + re.escape(v) + r"\b", cond_text) for v in guarded_vars):
                return 0, []

    after_only = all(c.start() > ret_pos for c in calls)
    detail = (
        "is_critical_escalation 调用位于冷却 early-return 之后，无法豁免冷却"
        if after_only else
        "is_critical_escalation 的返回值未参与冷却 early-return 的守卫条件（调用形同虚设）"
    )
    return 1, ["[C1] %s:%d %s" % (GOVERNOR_RS, body_line + _line_of(body, calls[0].start()) - 1, detail)]


# --------------------------------------------------------------------------
# C2：成本回算统一走 BudgetConsumption::from_session_micro + MICRO_PER_CENT
# --------------------------------------------------------------------------
def check_c2(root):
    findings = []
    undecidable = False
    for rel in (TYPES_RS, COST_SUBSCRIBER_RS):
        if not (Path(root) / rel).is_file():
            findings.append("[C2] UNDECIDABLE: %s 不存在" % rel)
            undecidable = True
    src_files = _rs_files(root, DECB_SRC)
    if src_files is None or not src_files:
        findings.append("[C2] UNDECIDABLE: %s 目录缺失或无 .rs 文件" % DECB_SRC)
        undecidable = True
    if undecidable:
        return 2, findings

    # Q-R2-4（ADR-399）：cost_callback.rs 缺失是预期态，不判 2；重现即违规
    if (Path(root) / COST_CALLBACK_RS).exists():
        findings.append(
            "[C2] %s 重新出现：DecbCostCallback 已删除（Q-R2-4），成本记账唯一入口为 cost_subscriber"
            % COST_CALLBACK_RS
        )

    types_code, err = _read_prod(root, TYPES_RS)
    if err:
        return 2, ["[C2] " + err]
    impl_m = re.search(r"\bimpl\s+BudgetConsumption\b[^{]*\{", types_code)
    if not impl_m:
        return 2, ["[C2] UNDECIDABLE: %s 未找到 impl BudgetConsumption 块" % TYPES_RS]
    impl_open = types_code.find("{", impl_m.start())
    impl_close = _matching_brace(types_code, impl_open)
    if impl_close == -1:
        return 2, ["[C2] UNDECIDABLE: %s impl BudgetConsumption 花括号不闭合" % TYPES_RS]
    impl_body = types_code[impl_open:impl_close + 1]
    fn_span = _extract_fn(impl_body, "from_session_micro")
    if fn_span is None:
        findings.append(
            "[C2] %s 的 impl BudgetConsumption 未定义 from_session_micro（成本换算缺少唯一构造入口）"
            % TYPES_RS
        )
    else:
        fn_body = impl_body[fn_span[1]:fn_span[2] + 1]
        if not re.search(r"/\s*(?:[A-Za-z_]\w*::)*MICRO_PER_CENT\b", fn_body):
            findings.append(
                "[C2] %s:%d from_session_micro 未除以 MICRO_PER_CENT（微元→美分换算缺失或写死魔数）"
                % (TYPES_RS, _line_of(types_code, impl_open + fn_span[1]))
            )

    sub_code, err = _read_prod(root, COST_SUBSCRIBER_RS)
    if err:
        findings.append("[C2] " + err)
        undecidable = True
    elif not re.search(r"\bBudgetConsumption::from_session_micro\s*\(", sub_code):
        findings.append(
            "[C2] %s 未调用 BudgetConsumption::from_session_micro（成本记账单路径缺少统一换算入口）"
            % COST_SUBSCRIBER_RS
        )

    assign_re = re.compile(r"\bcontext_load_count\s*:\s*ttft_ms\b")
    forbidden_re = re.compile(r"\b(?:DecbCostCallback|cost_callback)\b")
    for path in src_files:
        rel = path.relative_to(Path(root)).as_posix()
        fcode, err = _read_prod(root, rel)
        if err:
            findings.append("[C2] " + err)
            undecidable = True
            continue
        for m in assign_re.finditer(fcode):
            findings.append(
                "[C2] %s:%d 将 ttft_ms 赋给 context_load_count（首 Token 延迟不是上下文加载次数）"
                % (rel, _line_of(fcode, m.start()))
            )
        for m in forbidden_re.finditer(fcode):
            findings.append(
                "[C2] %s:%d 残留已删除的 DecbCostCallback/cost_callback 标识符（Q-R2-4 禁止重引入）"
                % (rel, _line_of(fcode, m.start()))
            )
    if undecidable:
        return 2, findings
    return (1 if findings else 0), findings


# --------------------------------------------------------------------------
# C3：投票期 Consensus::Vetoed 分支必须发布 SkepticVeto
# --------------------------------------------------------------------------
_VETO_PUBLISH_RE = re.compile(r"\b(?:try_)?publish_skeptic_veto_event\s*\(")
_VETO_PATH_RE = r"(?:[A-Za-z_]\w*::)*Vetoed\b"


def _veto_branch_bodies(body):
    """提取 run_deliberation 内所有匹配 Consensus::Vetoed 的分支代码块（if let / matches! / match arm / let-else）。"""
    blocks = []
    # 1) if let Consensus::Vetoed { .. } = expr { body }
    for m in re.finditer(r"\bif\s+let\s+" + _VETO_PATH_RE, body):
        eq = body.find("=", m.end())
        if eq == -1:
            continue
        brace = body.find("{", eq)
        if brace != -1:
            close = _matching_brace(body, brace)
            if close != -1:
                blocks.append((m.start(), body[brace:close + 1]))
    # 2) if matches!(consensus, Consensus::Vetoed { .. }) { body }
    for m in re.finditer(r"\bif\s+matches!\s*\([^,]+,\s*" + _VETO_PATH_RE, body):
        paren = 0
        i = m.end()
        while i < len(body):
            if body[i] == "(":
                paren += 1
            elif body[i] == ")":
                if paren == 0:
                    break
                paren -= 1
            i += 1
        brace = body.find("{", i)
        if brace != -1:
            close = _matching_brace(body, brace)
            if close != -1:
                blocks.append((m.start(), body[brace:close + 1]))
    # 3) match 臂：Consensus::Vetoed { .. } => { body } 或单表达式臂
    for m in re.finditer(_VETO_PATH_RE + r"\s*(?:\{[^{}]*\})?\s*(?:if\b[^=]+)?=>", body):
        i = m.end()
        while i < len(body) and body[i].isspace():
            i += 1
        if i < len(body) and body[i] == "{":
            close = _matching_brace(body, i)
            if close != -1:
                blocks.append((m.start(), body[i:close + 1]))
        else:
            depth = 0
            j = i
            while j < len(body):
                ch = body[j]
                if ch in "([{":
                    depth += 1
                elif ch in ")]}":
                    if depth == 0:
                        break
                    depth -= 1
                elif ch == "," and depth == 0:
                    break
                j += 1
            blocks.append((m.start(), body[i:j]))
    # 4) let Consensus::Vetoed { .. } = expr else { return ... }; 后续语句
    for m in re.finditer(r"\blet\s+" + _VETO_PATH_RE + r"[^;]*?\belse\s*\{[^{}]*\}\s*;", body):
        blocks.append((m.start(), body[m.end():]))
    return blocks


def check_c3(root):
    pipeline_code, err = _read_prod(root, PIPELINE_RS)
    if err:
        return 2, ["[C3] " + err]
    mod_code, err = _read_prod(root, DEBATE_MOD_RS)
    if err:
        return 2, ["[C3] " + err]
    span = _extract_fn(pipeline_code, "run_deliberation")
    if span is None:
        return 2, ["[C3] UNDECIDABLE: %s 未找到带函数体的 run_deliberation（锚点消失）" % PIPELINE_RS]
    body = pipeline_code[span[1]:span[2] + 1]
    branches = _veto_branch_bodies(body)
    if not branches:
        return 1, [
            "[C3] %s:%d run_deliberation 缺少投票期 Consensus::Vetoed 分支，"
            "计票否决静默返回、未发布 SkepticVeto"
            % (PIPELINE_RS, _line_of(pipeline_code, span[0]))
        ]
    if not any(_VETO_PUBLISH_RE.search(btext) for _pos, btext in branches):
        return 1, [
            "[C3] %s:%d 投票期 Consensus::Vetoed 分支未调用 publish_skeptic_veto_event"
            % (PIPELINE_RS, _line_of(pipeline_code, span[1] + branches[0][0]))
        ]
    mod_calls = mod_code
    helper_span = _extract_fn(mod_code, "publish_skeptic_veto_event")
    if helper_span is not None:
        h_start, _h_open, h_close = helper_span
        mod_calls = (
            mod_code[:h_start]
            + " " * (h_close + 1 - h_start)
            + mod_code[h_close + 1:]
        )
    if not _VETO_PUBLISH_RE.search(mod_calls):
        return 1, [
            "[C3] %s 未调用 publish_skeptic_veto_event（辩论前 Skeptic 否决事件发布被移除，仅余函数定义不算调用）"
            % DEBATE_MOD_RS
        ]
    return 0, []


# --------------------------------------------------------------------------
# C4：parliament 零 async-trait 依赖与宏残留
# --------------------------------------------------------------------------
def _find_toml_key(node, target, prefix=""):
    """递归查找依赖表中的 target 键，以及 `foo = { package = "target" }` 改名引用。"""
    hits = []
    if isinstance(node, dict):
        for key, val in node.items():
            path = "%s.%s" % (prefix, key) if prefix else key
            if key == target:
                hits.append(path)
            if isinstance(val, dict) and val.get("package") == target:
                hits.append("%s (package = %r)" % (path, target))
            hits.extend(_find_toml_key(val, target, path))
    return hits


def check_c4(root):
    files = _rs_files(root, PARLIAMENT_SRC)
    if not files:
        return 2, ["[C4] UNDECIDABLE: %s 目录缺失或无 .rs 文件" % PARLIAMENT_SRC]
    findings = []
    undecidable = False
    for path in files:
        rel = path.relative_to(Path(root)).as_posix()
        code, err = _read_prod(root, rel)
        if err:
            findings.append("[C4] " + err)
            undecidable = True
            continue
        for m in re.finditer(r"\basync_trait\b", code):
            findings.append(
                "[C4] %s:%d 残留 async_trait 宏/导入（应使用原生 async fn in trait）"
                % (rel, _line_of(code, m.start()))
            )
    toml_path = Path(root) / PARLIAMENT_TOML
    if not toml_path.is_file():
        findings.append("[C4] UNDECIDABLE: %s 不存在" % PARLIAMENT_TOML)
        return 2, findings
    try:
        doc = tomllib.loads(toml_path.read_text(encoding="utf-8"))
    except (OSError, UnicodeDecodeError, tomllib.TOMLDecodeError) as exc:
        findings.append("[C4] UNDECIDABLE: 无法解析 %s (%s)" % (PARLIAMENT_TOML, exc))
        return 2, findings
    for key_path in _find_toml_key(doc, "async-trait"):
        findings.append(
            "[C4] %s 仍声明依赖键 `%s`（含 dev/build/target 依赖段均禁止）"
            % (PARLIAMENT_TOML, key_path)
        )
    if undecidable:
        return 2, findings
    return (1 if findings else 0), findings


# --------------------------------------------------------------------------
# C5：膜厚唯一真值源为 MembraneController，ImmuneSystem 不自持 AtomicU8
# --------------------------------------------------------------------------
def check_c5(root):
    code, err = _read_prod(root, IMMUNE_RS)
    if err:
        return 2, ["[C5] " + err]
    mem_code, err = _read_prod(root, MEMBRANE_RS)
    if err:
        return 2, ["[C5] " + err]

    struct_m = re.search(r"\bstruct\s+ImmuneSystem\b[^{]*\{", code)
    if not struct_m:
        return 2, ["[C5] UNDECIDABLE: %s 未找到 struct ImmuneSystem（锚点消失）" % IMMUNE_RS]
    open_pos = code.find("{", struct_m.start())
    close_pos = _matching_brace(code, open_pos)
    if close_pos == -1:
        return 2, ["[C5] UNDECIDABLE: struct ImmuneSystem 花括号不闭合"]
    struct_body = code[open_pos:close_pos + 1]

    findings = []
    dup_re = re.compile(r"\bmembrane_thickness\s*:\s*([^,\n}]+)")
    for m in dup_re.finditer(struct_body):
        findings.append(
            "[C5] %s:%d struct ImmuneSystem 禁止自持膜厚字段 membrane_thickness: %s"
            "（膜厚必须由 MembraneController 唯一持有）"
            % (IMMUNE_RS, _line_of(code, open_pos + m.start()), m.group(1).strip())
        )
    if not re.search(
        r"\bmembrane\s*:\s*MembraneController\b", struct_body
    ):
        findings.append(
            "[C5] %s:%d struct ImmuneSystem 缺少 membrane: MembraneController 字段"
            % (IMMUNE_RS, _line_of(code, open_pos))
        )

    for m in re.finditer(r"\bself\s*\.\s*membrane_thickness\b", code):
        findings.append(
            "[C5] %s:%d 仍直接访问 self.membrane_thickness，应改经 self.membrane"
            % (IMMUNE_RS, _line_of(code, m.start()))
        )

    getter = _extract_fn(code, "membrane_thickness")
    if getter is None:
        findings.append("[C5] %s 缺少 ImmuneSystem::membrane_thickness() 访问器" % IMMUNE_RS)
    else:
        gbody = code[getter[1]:getter[2] + 1]
        if not re.search(r"\bself\s*\.\s*membrane\s*\.\s*(?:thickness|get_thickness)\s*\(", gbody):
            findings.append(
                "[C5] %s:%d membrane_thickness() 未委托 self.membrane.thickness() 读取"
                % (IMMUNE_RS, _line_of(code, getter[0]))
            )

    adj = _extract_fn(code, "adjust_membrane")
    if adj is not None:
        abody = code[adj[1]:adj[2] + 1]
        if not re.search(r"\bself\s*\.\s*membrane\s*\.", abody):
            findings.append(
                "[C5] %s:%d adjust_membrane 未通过 self.membrane 调节膜厚"
                % (IMMUNE_RS, _line_of(code, adj[0]))
            )

    ctrl_m = re.search(r"\bstruct\s+MembraneController\b[^{]*\{", mem_code)
    if not ctrl_m:
        findings.append("[C5] %s 未定义 struct MembraneController" % MEMBRANE_RS)
    else:
        c_open = mem_code.find("{", ctrl_m.start())
        c_close = _matching_brace(mem_code, c_open)
        c_body = mem_code[c_open:c_close + 1] if c_close != -1 else ""
        if not re.search(r"\bthickness\s*:\s*AtomicU8\b", c_body):
            findings.append("[C5] %s MembraneController 未持有 thickness: AtomicU8" % MEMBRANE_RS)

    return (1 if findings else 0), findings


def run_all(root):
    checks = (
        ("C1", "DECB 关键升级豁免冷却 (ADR-394)", check_c1),
        ("C2", "DECB 成本单路径与禁重引入 (ADR-394/ADR-399)", check_c2),
        ("C3", "投票否决发布 SkepticVeto (ADR-395)", check_c3),
        ("C4", "parliament 零 async-trait 残留 (ADR-397)", check_c4),
        ("C5", "膜厚单一真值源 MembraneController (ADR-396)", check_c5),
    )
    results = []
    findings = []
    for cid, label, fn in checks:
        status, msgs = fn(root)
        results.append({"id": cid, "label": label, "status": status, "findings": msgs})
        findings.extend(msgs)
    if any(r["status"] == 2 for r in results):
        rc = 2
    elif any(r["status"] == 1 for r in results):
        rc = 1
    else:
        rc = 0
    return rc, findings, results


# --------------------------------------------------------------------------
# selftest：真实语义的 Rust 夹具（正例全绿 + 每条判据独立负例必红 + 退 2 边界）
# --------------------------------------------------------------------------
_GOVERNOR_FIXED = """\
fn tier_priority(t: u8) -> u8 { t }
fn is_critical_escalation(old_tier: u8, new_tier: u8) -> bool {
    tier_priority(new_tier) < tier_priority(old_tier)
}
impl Gov {
    pub fn switch_tier(&self, new_tier: u8) -> Result<(), ()> {
        let mut state = self.state.lock().unwrap();
        if state.current_tier == new_tier { return Ok(()); }
        let now = 100u64;
        let critical_escalation = is_critical_escalation(state.current_tier, new_tier);
        if !critical_escalation {
            if let Some(last_switch) = state.last_switch_time {
                let elapsed = now - last_switch;
                let lag = self.config.tier_switch_lag_ms;
                if elapsed < lag {
                    return Ok(());
                }
            }
        }
        state.current_tier = new_tier;
        state.last_switch_time = Some(now);
        Ok(())
    }
}
#[cfg(test)]
mod tests {
    // 注释里的 is_critical_escalation 与 tier_switch_lag_ms 不应干扰判定
    fn fake() { let tier_switch_lag_ms = 0; let _ = is_critical_escalation(1, 0); }
}
"""

_GOVERNOR_OLD = """\
fn tier_priority(t: u8) -> u8 { t }
impl Gov {
    pub fn switch_tier(&self, new_tier: u8) -> Result<(), ()> {
        let mut state = self.state.lock().unwrap();
        if state.current_tier == new_tier { return Ok(()); }
        let now = 100u64;
        if let Some(last_switch) = state.last_switch_time {
            let elapsed = now - last_switch;
            let lag = self.config.tier_switch_lag_ms;
            if elapsed < lag {
                // is_critical_escalation 只出现在注释里不能算修复
                return Ok(());
            }
        }
        state.current_tier = new_tier;
        state.last_switch_time = Some(now);
        Ok(())
    }
}
"""

_TYPES_FIXED = """\
pub const MICRO_PER_CENT: f64 = 10_000.0;
pub struct BudgetConsumption {
    pub token_count: u64,
    pub tool_call_count: u64,
    pub context_load_count: u64,
    pub total_cost: f64,
}
impl BudgetConsumption {
    pub fn from_session_micro(cost_actual_micro: u64) -> Self {
        Self {
            token_count: 0,
            tool_call_count: 0,
            context_load_count: 0,
            total_cost: cost_actual_micro as f64 / MICRO_PER_CENT,
        }
    }
}
"""

_CALLBACK_FORBIDDEN = """\
pub struct DecbCostCallback;
impl DecbCostCallback {
    pub fn record_cost(&self, _route_key: &str, _cost_micro: u64, _ttft_ms: u32) {}
}
"""

_SUBSCRIBER_FIXED = """\
use crate::types::BudgetConsumption;
pub fn spawn_cost_subscriber(bus: EventBus, governor: Arc<DecbGovernor>) {
    tokio::spawn(async move {
        if let Ok((cost_actual_micro, _ttft_ms)) = bus.recv().await {
            let consumption = BudgetConsumption::from_session_micro(cost_actual_micro);
            let _ = governor.record_consumption(&consumption);
        }
    });
}
"""

_PIPELINE_FIXED = """\
impl Parliament {
    async fn run_deliberation(&self, plan: Plan<'_>) -> Result<Product, Error> {
        let result = self.vote_counter.count_votes(&opinions, total_roles, proposal);
        let mut consensus = result.consensus;
        if let Consensus::Vetoed { veto_reason, frozen_capabilities } = &consensus {
            self.publish_skeptic_veto_event(&self.event_bus, &quest.quest_id, veto_reason, frozen_capabilities).await;
            for cap in frozen_capabilities {
                self.publish_capability_frozen_event(&self.event_bus, cap, veto_reason).await;
            }
        }
        if let Consensus::Reached { decision_hash, dpo_pair_id } = &consensus {
            self.publish_consensus_event(&self.event_bus, &proposal.quest_id, decision_hash, dpo_pair_id.as_deref()).await;
        }
        Ok(DeliberationProduct { consensus, metrics: Some(metrics) })
    }
}
"""

_MOD_FIXED = """\
impl Parliament {
    pub async fn deliberate_with_policy(&self, quest: &Quest, proposal: &Proposal) -> Result<Consensus, Error> {
        if let Some((reason, caps)) = self.skeptic.exercise_veto(&quest.quest_id, proposal) {
            self.publish_skeptic_veto_event(&self.event_bus, &quest.quest_id, &reason, &caps).await;
            return Ok(Consensus::Vetoed { veto_reason: reason, frozen_capabilities: caps });
        }
        Ok(self.run_deliberation(plan).await?.consensus)
    }
}
"""

_ARBITRATION_FIXED = """\
// async_trait 宏已在 ADR-397 移除（注释提及不得误报）
pub trait ModelJudge: Send + Sync {
    async fn judge(&self, card: &Card) -> Decision;
}
"""

_PARLIAMENT_TOML_FIXED = """\
[package]
name = "parliament"
version = "0.1.0"
# async-trait 已退役（注释提及不得误报）
[dependencies]
tokio = { version = "1" }
"""

_IMMUNE_FIXED = """\
use std::sync::atomic::{AtomicU32, Ordering};
pub struct ImmuneSystem {
    probes: [u8; 3],
    membrane: MembraneController,
    cascade_risk: AtomicU32,
}
impl ImmuneSystem {
    pub fn membrane_thickness(&self) -> u8 {
        self.membrane.thickness()
    }
    fn adjust_membrane(&self, cascade: f32) {
        if cascade > 0.7 {
            self.membrane.thicken();
        } else if cascade < 0.3 {
            self.membrane.thin();
        }
    }
}
#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicU8;
    struct Fake { membrane_thickness: AtomicU8 }
}
"""

_MEMBRANE_RS = """\
use std::sync::atomic::{AtomicU8, Ordering};
pub struct MembraneController { thickness: AtomicU8 }
impl MembraneController {
    pub fn thickness(&self) -> u8 { self.thickness.load(Ordering::Acquire) }
    pub fn thicken(&self) {}
    pub fn thin(&self) {}
}
"""


def _write_fixture(root, overrides=None):
    """写出一棵满足 C1~C5 的最小 L8 生产树；overrides 以相对路径覆盖或置 None 删除。"""
    files = {
        GOVERNOR_RS: _GOVERNOR_FIXED,
        TYPES_RS: _TYPES_FIXED,
        COST_SUBSCRIBER_RS: _SUBSCRIBER_FIXED,
        DECB_SRC + "/overflow.rs": "pub struct OverflowDetector;\n",
        PIPELINE_RS: _PIPELINE_FIXED,
        DEBATE_MOD_RS: _MOD_FIXED,
        PARLIAMENT_SRC + "/conflict_arbitration.rs": _ARBITRATION_FIXED,
        PARLIAMENT_SRC + "/debate/tests.rs": "// external cfg(test) module\n",
        PARLIAMENT_TOML: _PARLIAMENT_TOML_FIXED,
        IMMUNE_RS: _IMMUNE_FIXED,
        MEMBRANE_RS: _MEMBRANE_RS,
    }
    for rel, content in (overrides or {}).items():
        if content is None:
            files.pop(rel, None)
        else:
            files[rel] = content
    root = Path(root)
    for rel, content in files.items():
        p = root / rel
        p.parent.mkdir(parents=True, exist_ok=True)
        if isinstance(content, bytes):
            p.write_bytes(content)
        else:
            p.write_text(content, encoding="utf-8")


def selftest():
    checks = []

    def want(name, cond, detail=""):
        checks.append((name, bool(cond), str(detail)))

    def run_case(name, expect_rc, overrides=None, expect_tag=None):
        with tempfile.TemporaryDirectory(prefix="l8-gov-case-") as tmp:
            _write_fixture(tmp, overrides)
            rc, findings, _ = run_all(tmp)
            ok = rc == expect_rc and (expect_tag is None or any(expect_tag in f for f in findings))
            want(name, ok, "rc=%d findings=%s" % (rc, findings))

    # 0) 阳性对照：完整修复态必须全绿
    run_case("positive: 修复后完整树 C1~C5 全绿", 0)

    # 1) C1 负例与变体
    run_case("C1 负例: 冷却期无 is_critical_escalation（仅注释提及）→ rc=1",
             1, {GOVERNOR_RS: _GOVERNOR_OLD}, "[C1]")
    run_case("C1 负例: is_critical_escalation 调用在冷却 return 之后 → rc=1",
             1, {GOVERNOR_RS: _GOVERNOR_OLD.replace(
                 "        state.current_tier = new_tier;",
                 "        let _late = is_critical_escalation(1, new_tier);\n        state.current_tier = new_tier;"
             ).replace("fn tier_priority", "fn is_critical_escalation(a: u8, b: u8) -> bool { b < a }\nfn tier_priority")},
             "[C1]")
    run_case("C1 负例: 调用结果未参与冷却守卫（let _ = ...）→ rc=1",
             1, {GOVERNOR_RS: _GOVERNOR_FIXED.replace(
                 "let critical_escalation = is_critical_escalation(state.current_tier, new_tier);\n        if !critical_escalation {",
                 "let _ = is_critical_escalation(state.current_tier, new_tier);\n        if true {"
             )}, "[C1]")
    run_case("C1 正例变体: if elapsed < lag && !is_critical_escalation(...) 内联守卫 → rc=0",
             0, {GOVERNOR_RS: _GOVERNOR_FIXED.replace(
                 "if !critical_escalation {", "if !is_critical_escalation(state.current_tier, new_tier) {"
             ).replace("let critical_escalation = ", "let _unused = ")})
    run_case("C1 不可判定: switch_tier 锚点消失 → rc=2",
             2, {GOVERNOR_RS: "impl Gov { pub fn other(&self) {} }\n"}, "UNDECIDABLE")

    # 2) C2 负例
    run_case("C2 负例: types.rs 缺 from_session_micro → rc=1",
             1, {TYPES_RS: _TYPES_FIXED.replace("from_session_micro", "from_legacy")}, "[C2]")
    run_case("C2 负例: from_session_micro 未除以 MICRO_PER_CENT → rc=1",
             1, {TYPES_RS: _TYPES_FIXED.replace("/ MICRO_PER_CENT", "/ 1_000_000.0")}, "[C2]")
    run_case("C2 负例: 重现 cost_callback.rs（Q-R2-4 禁止重引入）→ rc=1",
             1, {COST_CALLBACK_RS: _CALLBACK_FORBIDDEN}, "[C2]")
    run_case("C2 负例: cost_subscriber.rs 未走 from_session_micro → rc=1",
             1, {COST_SUBSCRIBER_RS: _SUBSCRIBER_FIXED.replace(
                 "BudgetConsumption::from_session_micro(cost_actual_micro)",
                 "BudgetConsumption { token_count: 0, tool_call_count: 0, context_load_count: 0, total_cost: cost_actual_micro as f64 / 10_000.0 }"
             )}, "[C2]")
    run_case("C2 负例: 把 ttft_ms 塞进 from_session_micro 内部同样必红 → rc=1",
             1, {TYPES_RS: _TYPES_FIXED.replace(
                 "pub fn from_session_micro(cost_actual_micro: u64) -> Self {",
                 "pub fn from_session_micro(cost_actual_micro: u64, ttft_ms: u64) -> Self {"
             ).replace("context_load_count: 0,", "context_load_count: ttft_ms,")}, "[C2]")
    run_case("C2 不可判定: cost_subscriber.rs 缺失 → rc=2",
             2, {COST_SUBSCRIBER_RS: None}, "UNDECIDABLE")
    run_case("C2 不可判定: types.rs 非 UTF-8 字节 → rc=2 显式返回而非 TypeError",
             2, {TYPES_RS: b"\xff\xfe\x80"}, "UNDECIDABLE")
    run_case("C2 负例: 生产码残留 DecbCostCallback 标识符（#[cfg(test)] 提及不豁免）→ rc=1",
             1, {DECB_SRC + "/lib.rs": "pub use crate::DecbCostCallback;\n#[cfg(test)]\nmod tests { fn t() { let _ = DecbCostCallback; } }\n"}, "[C2]")

    # 3) C3 负例与 match 臂变体
    run_case("C3 负例: pipeline.rs 无投票否决分支 → rc=1",
             1, {PIPELINE_RS: _PIPELINE_FIXED.replace(
                 "if let Consensus::Vetoed { veto_reason, frozen_capabilities } = &consensus {",
                 "if false {"
             )}, "[C3]")
    run_case("C3 负例: 投票否决分支只记日志不发 SkepticVeto → rc=1",
             1, {PIPELINE_RS: _PIPELINE_FIXED.replace(
                 "self.publish_skeptic_veto_event(&self.event_bus, &quest.quest_id, veto_reason, frozen_capabilities).await;",
                 "tracing::warn!(\"vetoed\");"
             )}, "[C3]")
    run_case("C3 负例: SkepticVeto 仅出现在 #[cfg(test)] 中不算生产发布 → rc=1",
             1, {PIPELINE_RS: _PIPELINE_FIXED.replace(
                 "self.publish_skeptic_veto_event(&self.event_bus, &quest.quest_id, veto_reason, frozen_capabilities).await;",
                 ""
             ) + "\n#[cfg(test)]\nmod tests { async fn t() { self.publish_skeptic_veto_event().await; } }\n"}, "[C3]")
    run_case("C3 负例: debate/mod.rs 前置否决发布被删 → rc=1",
             1, {DEBATE_MOD_RS: _MOD_FIXED.replace(
                 "self.publish_skeptic_veto_event(&self.event_bus, &quest.quest_id, &reason, &caps).await;", ""
             )}, "[C3]")
    run_case("C3 负例: debate/mod.rs 仅剩 publish_skeptic_veto_event 定义而无调用点 → rc=1",
             1, {DEBATE_MOD_RS: _MOD_FIXED.replace(
                 "self.publish_skeptic_veto_event(&self.event_bus, &quest.quest_id, &reason, &caps).await;", ""
             ) + "\nasync fn publish_skeptic_veto_event(bus: &EventBus, quest_id: &str) {\n    bus.publish(()).await;\n}\n"}, "[C3]")
    run_case("C3 正例变体: match Consensus::Vetoed 臂发布 SkepticVeto → rc=0",
             0, {PIPELINE_RS: _PIPELINE_FIXED.replace(
                 "if let Consensus::Vetoed { veto_reason, frozen_capabilities } = &consensus {",
                 "match &consensus { Consensus::Vetoed { veto_reason, frozen_capabilities } => {"
             ).replace(
                 "        if let Consensus::Reached",
                 "        _ => {} }\n        if let Consensus::Reached"
             )})
    run_case("C3 不可判定: pipeline.rs 缺失 → rc=2",
             2, {PIPELINE_RS: None}, "UNDECIDABLE")

    # 4) C4 负例
    run_case("C4 负例: src 内残留 #[async_trait] → rc=1",
             1, {PARLIAMENT_SRC + "/conflict_arbitration.rs":
                 "use async_trait::async_trait;\n#[async_trait]\n" + _ARBITRATION_FIXED}, "[C4]")
    run_case("C4 负例: 外部 #[cfg(test)] mod tests; 文件内残留 async_trait 同样必红 → rc=1",
             1, {PARLIAMENT_SRC + "/debate/tests.rs": "#[async_trait]\nimpl ModelJudge for T {}\n"}, "[C4]")
    run_case("C4 负例: Cargo.toml [dependencies] 残留 async-trait → rc=1",
             1, {PARLIAMENT_TOML: _PARLIAMENT_TOML_FIXED + "async-trait = { workspace = true }\n"}, "[C4]")
    run_case("C4 负例: Cargo.toml [dev-dependencies] 残留 async-trait 同样必红 → rc=1",
             1, {PARLIAMENT_TOML: _PARLIAMENT_TOML_FIXED + "[dev-dependencies]\nasync-trait = \"0.1\"\n"}, "[C4]")
    run_case("C4 负例: Cargo.toml 用 package = \"async-trait\" 改名引用同样必红 → rc=1",
             1, {PARLIAMENT_TOML: _PARLIAMENT_TOML_FIXED +
                 "async_trait = { package = \"async-trait\", version = \"0.1\" }\n"}, "[C4]")
    run_case("C4 不可判定: Cargo.toml 缺失 → rc=2",
             2, {PARLIAMENT_TOML: None}, "UNDECIDABLE")
    run_case("C4 不可判定: Cargo.toml TOML 语法损坏 → rc=2",
             2, {PARLIAMENT_TOML: "[dependencies\nasync-trait = "}, "UNDECIDABLE")

    # 5) C5 负例
    run_case("C5 负例: ImmuneSystem 自持 membrane_thickness: AtomicU8（仅测试模块豁免）→ rc=1",
             1, {IMMUNE_RS: _IMMUNE_FIXED.replace(
                 "    membrane: MembraneController,",
                 "    membrane: MembraneController,\n    membrane_thickness: AtomicU8,"
             ).replace("use std::sync::atomic::{AtomicU32, Ordering};",
                       "use std::sync::atomic::{AtomicU32, AtomicU8, Ordering};")}, "[C5]")
    run_case("C5 负例: 字段改为 AtomicU32 仍属双真值源 → rc=1",
             1, {IMMUNE_RS: _IMMUNE_FIXED.replace(
                 "    membrane: MembraneController,",
                 "    membrane: MembraneController,\n    pub membrane_thickness: AtomicU32,"
             )}, "[C5]")
    run_case("C5 负例: 访问器未委托 self.membrane.thickness() → rc=1",
             1, {IMMUNE_RS: _IMMUNE_FIXED.replace("self.membrane.thickness()", "0")}, "[C5]")
    run_case("C5 不可判定: struct ImmuneSystem 锚点消失 → rc=2",
             2, {IMMUNE_RS: "pub struct Other;\n"}, "UNDECIDABLE")
    run_case("C5 不可判定: membrane.rs 缺失 → rc=2",
             2, {MEMBRANE_RS: None}, "UNDECIDABLE")

    # 6) 整树缺失与 --root 跨 cwd 独立性
    with tempfile.TemporaryDirectory(prefix="l8-gov-empty-") as empty:
        rc, _f, _r = run_all(empty)
        want("空目录（全部输入缺失）→ rc=2 不判绿", rc == 2, "rc=%d" % rc)

    with tempfile.TemporaryDirectory(prefix="l8-gov-root-") as fixture, \
            tempfile.TemporaryDirectory(prefix="l8-gov-cwd-") as other_cwd:
        _write_fixture(fixture)
        prev_cwd = os.getcwd()
        try:
            os.chdir(other_cwd)
            rc_root = main(["--root", fixture])
        finally:
            os.chdir(prev_cwd)
        want("--root 在任意 cwd 下均按指定根目录判绿", rc_root == 0, "rc=%d" % rc_root)

    failed = 0
    for name, ok, detail in checks:
        print("%-66s %s%s" % (name, "OK" if ok else "FAIL", "" if ok else "  (%s)" % detail))
        if not ok:
            failed += 1
    print("[selftest] %d/%d assertions passed" % (len(checks) - failed, len(checks)))
    return 0 if failed == 0 else 1


def main(argv=None):
    parser = argparse.ArgumentParser(description="G-175 L8 governance invariants gate (C1~C5)")
    parser.add_argument("--selftest", action="store_true")
    parser.add_argument("--json", action="store_true")
    parser.add_argument("--root", default=str(ROOT))
    args = parser.parse_args(argv)

    if args.selftest:
        return selftest()

    rc, findings, results = run_all(args.root)
    if args.json:
        payload = {
            "rc": rc,
            "findings": findings,
            "checks": [{"id": r["id"], "status": r["status"]} for r in results],
        }
        print(json.dumps(payload, ensure_ascii=False))
        return rc
    for r in results:
        print("%-4s %-42s %s" % (
            r["id"], r["label"],
            {0: "PASS", 1: "FAIL", 2: "UNDECIDABLE"}[r["status"]]))
    for line in findings:
        print(line)
    print("[VERDICT] rc=%d (%s)" % (
        rc, {0: "L8 治理不变量 C1~C5 全绿", 1: "有违规（待 T1~T5 收口）", 2: "不可判定"}[rc]))
    return rc


if __name__ == "__main__":
    import gate_rc
    sys.exit(gate_rc.run(lambda: main(sys.argv[1:])))
