#!/usr/bin/env python3
"""G-138: gate_manifest.toml schema gate (ADR-228 3.6).

The manifest is the single source of truth for 130+ gates, but until now its
only structural check was run_gate_manifest.load(): six required keys, kind
and duplicate id. The v2 fields added for govd had no guard, and a typo in
any of them would either be silently ignored or crash the scheduler mid-run.

Exit codes: 0 valid / 1 schema finding / 2 cannot read or parse.
"""
from __future__ import annotations

import argparse
import json
import re
import sys
import tomllib
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
MANIFEST = ROOT / "scripts" / "gate_manifest.toml"
TASKS = ROOT / "scripts" / "govd" / "tasks.toml"
REGISTRY = ROOT / "scripts" / "tool_registry.toml"

REQUIRED = ("id", "spec_ref", "cmd", "expect", "kind", "note")
KNOWN_KEYS = {
    "id", "spec_ref", "cmd", "expect", "kind", "note", "test_kind",
    "timeout_s", "retry", "mutating", "profiles", "owner",
    "disk_gb", "ci_exempt", "ci_advisory", "source",
    # ADR-315 W-T0：域化字段（group/concurrency/resource/exclusive）。
    "group", "concurrency", "resource", "exclusive",
    # Task 11（x-23 C-06 裁决）：needs/priority 恢复为**真** DAG 字段并回到
    # 白名单。supersede 关系：ADR-328 W-G T-1（2026-11-21）删除的旧 needs 只买
    # 得到入列顺序（jobs>1 整批 submit 后不再读依赖，实测 ADR-315 W-T1）；本次
    # 恢复由调度器真消费——needs 管依赖先后（门级：前置完成下游才点火），与
    # exclusive（资源互斥）正交。校验：目标存在（NEEDS_UNKNOWN）、Kahn 无环
    # （NEEDS_CYCLE）、priority 词表（PRIORITY）。
    "needs", "priority",
}
PROFILES = ("pr", "nightly", "release", "local")
PRIORITIES = ("Critical", "High", "Medium", "Low")
EXES = ("{python}", "bash", "pwsh", "cargo", "git")
SOURCES = ("gate", "rust", "external", "diagnostic")
# ADR-315 W-T0：域化字段的取值词表。
# WHY 域键是闭集：域是「并发上限的作用域」，调度器需要按域聚簇；
# 开放词表会让拼写错误静默变成新域（域计数漂移且无门报警）。
GATE_GROUPS = (
    "rust-build", "dep-layer", "l0-contract", "doc", "lint-static",
    "tool-plane", "perf", "security", "governance", "misc",
)
GATE_RESOURCES = ("cpu", "io", "net")
# 清单头注声明的 test_kind 词表。此前只校验「是字符串」，于是 2026-11 前已有 4 行
# 写成 `single_crate`（头注里根本没有这个词）而全库无门发现 —— ADR-235 S1 补齐。
TEST_KINDS = ("crate_unit", "cross_crate")
ID_RE = re.compile(r"^G-\d+$")
TASK_ID_RE = re.compile(r"^(R|E|X|D)-\d+$")
PROFILE_KEYS = {"include_heavy", "jobs", "allow_mutating"}
EXEC_KEYS = {"whitelist", "default_timeout_s", "heavy_timeout_s", "env_retry",
             "mutating_prefixes",
             # ADR-319 工具链批 TL-W3c：cargo 门应用层互斥开关（executor 直读）。
             "cargo_semaphore"}
ROLE_KEYS = {"profiles"}
# Only the release lane may ever allow mutating tasks: pr/nightly/local are the
# lanes a contributor or an automated PR run uses, and `--allow-mutating` is their
# only opt-in. Keeping the rule here means the invariant cannot be flipped by a
# one-line edit to policy.toml that nobody reads.
MUTATING_ALLOWED_PROFILES = ("release",)


def _is_int(value) -> bool:
    return isinstance(value, int) and not isinstance(value, bool)


def load_gates(path: Path) -> list[dict]:
    with path.open("rb") as fh:
        doc = tomllib.load(fh)
    gates = doc.get("gate", [])
    if not isinstance(gates, list) or not gates:
        raise ValueError("no [[gate]] entries in %s" % path)
    return gates


def load_tasks(path: Path) -> list[dict]:
    with path.open("rb") as fh:
        doc = tomllib.load(fh)
    tasks = doc.get("task", [])
    if not isinstance(tasks, list):
        raise ValueError("task must be an array of tables in %s" % path)
    return tasks

def load_policy(path: Path) -> dict:
    with path.open("rb") as fh:
        return tomllib.load(fh)


def validate_policy(doc):
    """Validate govd's policy.toml against the ADR-228 §3.3-§3.5 invariants.

    WHY a gate for the policy file: profiles, the executable whitelist and the
    mutating switch are exactly the permissions model, and until now nothing
    checked them. A typo (`alow_mutating`) would silently weaken the scheduler
    while every gate stayed green.

    `reuse_ok` used to live here too; ADR-235 S1 deleted it because nothing ever
    read it (the per-run CLI flag drives reuse, the profile field did not). It is
    now rejected as POLICY_UNKNOWN_KEY — declaring it at all is the failure mode,
    which is strictly stronger than the old "must stay false" check.
    """
    problems = []

    def bad(code, msg):
        problems.append((code, msg))

    profiles = doc.get("profiles", {})
    exec_row = doc.get("exec", {})
    roles = doc.get("roles", {})
    if not isinstance(profiles, dict) or not profiles:
        bad("POLICY_EMPTY", "no [profiles.*] tables")
        return problems
    for name in PROFILES:
        if name not in profiles:
            bad("POLICY_PROFILE", "profile %r is missing from policy.toml" % name)
    for name, row in sorted(profiles.items()):
        if name not in PROFILES:
            bad("POLICY_PROFILE", "unknown profile %r (known: %s)" % (name, list(PROFILES)))
            continue
        if not isinstance(row, dict):
            bad("POLICY_TYPE", "profile %r must be a table" % name)
            continue
        for key in sorted(set(row) - PROFILE_KEYS):
            bad("POLICY_UNKNOWN_KEY", "profiles.%s: unknown key %r" % (name, key))
        for key in ("include_heavy", "allow_mutating"):
            if key in row and not isinstance(row[key], bool):
                bad("POLICY_TYPE", "profiles.%s.%s must be a bool" % (name, key))
        if "jobs" in row and (not _is_int(row["jobs"]) or row["jobs"] < 1):
            bad("POLICY_JOBS", "profiles.%s.jobs must be an int >= 1" % name)
        if row.get("allow_mutating") is True and name not in MUTATING_ALLOWED_PROFILES:
            bad("POLICY_MUTATING", "profiles.%s.allow_mutating is only allowed for %s"
                % (name, list(MUTATING_ALLOWED_PROFILES)))

    if not isinstance(exec_row, dict) or not exec_row:
        bad("POLICY_EXEC", "no [exec] table")
    else:
        for key in sorted(set(exec_row) - EXEC_KEYS):
            bad("POLICY_UNKNOWN_KEY", "exec: unknown key %r" % key)
        whitelist = exec_row.get("whitelist")
        if not isinstance(whitelist, list) or not whitelist:
            bad("POLICY_EXEC", "exec.whitelist must be a non-empty array")
        else:
            for exe in whitelist:
                if exe not in EXES:
                    bad("POLICY_EXEC", "exec.whitelist: %r is not a known executable" % exe)
        for key in ("default_timeout_s", "heavy_timeout_s"):
            if key not in exec_row or not _is_int(exec_row[key]) or exec_row[key] <= 0:
                bad("POLICY_TIMEOUT", "exec.%s must be a positive int" % key)
        if "env_retry" in exec_row and (not _is_int(exec_row["env_retry"])
                                        or not 0 <= exec_row["env_retry"] <= 3):
            bad("POLICY_RETRY", "exec.env_retry must be 0..3 (environment-only)")
        # ADR-319 TL-W3c：互斥开关只能是 bool。写成 1/"true" 都按类型错误红，
        # 与 allow_mutating 同纪律 —— 开关值的类型松动是「写了没人读」的近亲。
        if "cargo_semaphore" in exec_row and not isinstance(exec_row["cargo_semaphore"], bool):
            bad("POLICY_TYPE", "exec.cargo_semaphore must be a bool")
        prefixes = exec_row.get("mutating_prefixes", [])
        if not isinstance(prefixes, list) or not all(isinstance(p, str) and p for p in prefixes):
            bad("POLICY_TYPE", "exec.mutating_prefixes must be a list of strings")

    if not isinstance(roles, dict) or not roles:
        bad("POLICY_ROLE", "no [roles.*] tables")
    else:
        for name, row in sorted(roles.items()):
            if not isinstance(row, dict):
                bad("POLICY_TYPE", "roles.%s must be a table" % name)
                continue
            for key in sorted(set(row) - ROLE_KEYS):
                bad("POLICY_UNKNOWN_KEY", "roles.%s: unknown key %r" % (name, key))
            allowed = row.get("profiles")
            if not isinstance(allowed, list) or not allowed:
                bad("POLICY_ROLE", "roles.%s.profiles must be a non-empty array" % name)
                continue
            for p in allowed:
                if p not in PROFILES:
                    bad("POLICY_ROLE", "roles.%s: unknown profile %r" % (name, p))
                elif p not in profiles:
                    bad("POLICY_ROLE", "roles.%s grants %r which has no [profiles.%s] table"
                        % (name, p, p))
    return problems


def validate(gates, *, family="gate"):
    """Return [(code, message)]; an empty list means the manifest is valid."""
    problems = []

    def bad(code, msg):
        problems.append((code, msg))

    if not isinstance(gates, list) or not gates:
        bad("EMPTY", "no entries")
        return problems
    seen = set()
    for i, g in enumerate(gates, 1):
        if not isinstance(g, dict):
            bad("TYPE", "entry %d is not a table" % i)
            continue
        gid = str(g.get("id", "?"))
        for key in REQUIRED:
            if key not in g:
                bad("REQUIRED", "%s: missing %s" % (gid, key))
        for key in ("id", "spec_ref", "cmd", "kind", "note"):
            if key in g and (not isinstance(g[key], str) or not g[key].strip()):
                bad("REQUIRED", "%s: %s must be a non-empty string" % (gid, key))
        if isinstance(g.get("id"), str):
            pattern = TASK_ID_RE if family == "task" else ID_RE
            if not pattern.match(g["id"]):
                bad("ID", "%s: id must match %s" % (gid, pattern.pattern))
            if g["id"] in seen:
                bad("DUP", "%s: duplicate id" % gid)
            seen.add(g["id"])
        else:
            bad("ID", "entry %d: id must be a string" % i)
        if "expect" in g and (not _is_int(g["expect"]) or g["expect"] not in (0, 1, 2)):
            bad("EXPECT", "%s: expect must be 0, 1 or 2" % gid)
        if g.get("kind") not in ("light", "heavy"):
            bad("KIND", "%s: kind must be light|heavy" % gid)
        head = str(g.get("cmd", "")).split()[:1]
        if head and head[0] not in EXES:
            bad("EXEC", "%s: executable %r is not whitelisted" % (gid, head[0]))
        for key in sorted(set(g) - KNOWN_KEYS):
            bad("UNKNOWN_KEY", "%s: unknown key %r" % (gid, key))
        for key in ("ci_exempt", "ci_advisory", "test_kind", "owner"):
            if key in g and not isinstance(g[key], str):
                bad("TYPE", "%s: %s must be a string" % (gid, key))
        # ADR-315 W-T0：域化字段的类型与词表校验。
        # WHY 必须校验而不仅放行：域键是闭集（调度器按域聚簇，拼写错误会静默
        # 变成新域 ⇒ 域计数漂移且无门报警）；concurrency 必须是 >=1 的整数
        # （0 或负数会让调度器的并发上限失效或抛异常）；resource 是资源类词表。
        if "group" in g:
            if not isinstance(g["group"], str):
                bad("TYPE", "%s: group must be a string" % gid)
            elif g["group"] not in GATE_GROUPS:
                bad("GROUP", "%s: group must be one of %s" % (gid, list(GATE_GROUPS)))
        if "concurrency" in g:
            if not _is_int(g["concurrency"]) or g["concurrency"] < 1:
                bad("CONCURRENCY", "%s: concurrency must be an int >= 1" % gid)
        if "resource" in g:
            if not isinstance(g["resource"], str):
                bad("TYPE", "%s: resource must be a string" % gid)
            elif g["resource"] not in GATE_RESOURCES:
                bad("RESOURCE", "%s: resource must be one of %s" % (gid, list(GATE_RESOURCES)))
        if "exclusive" in g and not isinstance(g["exclusive"], str):
            bad("TYPE", "%s: exclusive must be a string" % gid)
        if "needs" in g:
            needs = g["needs"]
            if not isinstance(needs, list) or not all(isinstance(x, str) for x in needs):
                bad("TYPE", "%s: needs must be a list of strings" % gid)
        if "priority" in g and g["priority"] not in PRIORITIES:
            bad("PRIORITY", "%s: priority must be one of %s" % (gid, list(PRIORITIES)))
        if "test_kind" in g and g["test_kind"] not in TEST_KINDS:
            bad("TEST_KIND", "%s: test_kind %r not in %s (清单头注声明的词表;"
                             " 只校验类型时写错值不会红 —— ADR-235 S1)"
                % (gid, g["test_kind"], list(TEST_KINDS)))
        if "timeout_s" in g and (not _is_int(g["timeout_s"]) or g["timeout_s"] <= 0):
            bad("TIMEOUT", "%s: timeout_s must be a positive int" % gid)
        if "retry" in g and (not _is_int(g["retry"]) or not -1 <= g["retry"] <= 3):
            bad("RETRY", "%s: retry must be -1..3" % gid)
        if "mutating" in g and not isinstance(g["mutating"], bool):
            bad("MUTATING", "%s: mutating must be bool" % gid)
        if "source" in g and g["source"] not in SOURCES:
            bad("SOURCE", "%s: source must be one of %s" % (gid, list(SOURCES)))
        if "disk_gb" in g:
            v = g["disk_gb"]
            if isinstance(v, bool) or not isinstance(v, (int, float)) or v < 0:
                bad("DISK", "%s: disk_gb must be a number >= 0" % gid)

    if family == "task":
        for g in gates:
            if isinstance(g, dict) and not g.get("source"):
                bad("SOURCE", "%s: tasks.toml rows need a source" % g.get("id", "?"))
    # ADR-332 W-T2：组内 concurrency 一致性——调度器（cli.cmd_run）按 group
    # 分桶后以组 cap 收紧自由任务并发，cap 取组内声明值；组内混值会让 cap
    # 语义歧义（取 max 掩盖声明、取 min 静默降速），故在 schema 层钉死
    # 「同 group ⇒ 同 concurrency」。
    by_group: dict = {}
    for g in gates:
        if (isinstance(g, dict) and isinstance(g.get("group"), str) and g["group"]
                and "concurrency" in g):
            by_group.setdefault(g["group"], {}).setdefault(
                g["concurrency"], []).append(str(g.get("id", "?")))
    for grp, caps in sorted(by_group.items()):
        if len(caps) > 1:
            detail = "; ".join("cap=%s: %s" % (cap, ",".join(ids))
                               for cap, ids in sorted(caps.items()))
            bad("GROUP_UNIFORM", "group %r mixes concurrency caps (%s)" % (grp, detail))
    # Task 11（C-06）：needs 图校验——目标存在（NEEDS_UNKNOWN）+ Kahn 无环
    # （NEEDS_CYCLE）。WHY 在 schema 层判：清单失真必须在调度器起跑前红，而不是
    # 跑到一半崩（G-138 的本职；govd.manifest._finalize 是同口径的第二道闸）。
    id_set = {str(g.get("id")) for g in gates if isinstance(g, dict) and "id" in g}
    graph = {}
    for g in gates:
        if not isinstance(g, dict):
            continue
        gid = str(g.get("id", "?"))
        needs = g.get("needs")
        if isinstance(needs, list) and all(isinstance(x, str) for x in needs):
            unknown = [n for n in needs if n not in id_set]
            if unknown:
                bad("NEEDS_UNKNOWN", "%s: needs unknown task(s) %s" % (gid, unknown))
            graph[gid] = [n for n in needs if n in id_set]
    remaining = {gid: len(graph.get(gid, [])) for gid in id_set}
    dependents: dict = {}
    for gid, deps in graph.items():
        for dep in deps:
            dependents.setdefault(dep, []).append(gid)
    stack = [gid for gid, n in remaining.items() if n == 0]
    while stack:
        cur = stack.pop()
        for nxt in dependents.get(cur, []):
            remaining[nxt] -= 1
            if remaining[nxt] == 0:
                stack.append(nxt)
    cyclic = sorted(gid for gid, n in remaining.items() if n > 0)
    if cyclic:
        bad("NEEDS_CYCLE", "dependency cycle involving: %s" % ", ".join(cyclic))
    for g in gates:
        if not isinstance(g, dict):
            continue
        gid = str(g.get("id", "?"))
        if "profiles" in g:
            profiles = g["profiles"]
            if not isinstance(profiles, list) or not all(isinstance(x, str) for x in profiles):
                bad("PROFILE_TYPE", "%s: profiles must be a list of strings" % gid)
            else:
                for p in profiles:
                    if p not in PROFILES:
                        bad("PROFILE", "%s: unknown profile %r" % (gid, p))
                if g.get("mutating") is True and any(p in ("pr", "nightly") for p in profiles):
                    bad("MUTATING_PROFILE",
                        "%s: mutating task must not be selected by pr/nightly" % gid)

    return problems

def _gate(**kw):
    row = {"id": "G-100", "spec_ref": "x", "cmd": "{python} scripts/a.py",
           "expect": 0, "kind": "light", "note": "n", "test_kind": "cross_crate"}
    row.update(kw)
    return row


def selftest() -> int:
    """One positive fixture and one fixture per failure family (ADR-198 discipline)."""
    import tempfile

    checks = []

    def want(name, cond, detail=""):
        checks.append((name, bool(cond), str(detail)))

    def codes(rows, family="gate"):
        return {c for c, _ in validate(rows, family=family)}

    want("valid-clean", validate([_gate()]) == [])
    cases = [
        ("duplicate-id", [_gate(), _gate()], "DUP"),
        ("missing-note", [{k: v for k, v in _gate().items() if k != "note"}], "REQUIRED"),
        ("bad-expect", [_gate(expect=3)], "EXPECT"),
        ("bad-kind", [_gate(kind="slow")], "KIND"),
        ("bad-timeout", [_gate(timeout_s=0)], "TIMEOUT"),
        ("bad-retry", [_gate(retry=4)], "RETRY"),
        ("bad-mutating", [_gate(mutating="yes")], "MUTATING"),
        ("bad-profile", [_gate(profiles=["weekly"])], "PROFILE"),
        ("mutating-in-pr", [_gate(mutating=True, profiles=["pr"])], "MUTATING_PROFILE"),
        # Task 11（C-06）：needs/priority 真 DAG 字段的夹具（取代 ADR-328 的
        # needs-key-removed 反向夹具——字段恢复后，「缺目标/成环/越词表」才是
        # 该红的三类失真）。
        ("needs-unknown", [_gate(needs=["G-404"])], "NEEDS_UNKNOWN"),
        ("needs-not-list", [_gate(needs="G-404")], "TYPE"),
        ("needs-cycle",
         [_gate(id="G-1", needs=["G-2"]), _gate(id="G-2", needs=["G-1"])],
         "NEEDS_CYCLE"),
        ("needs-self-cycle", [_gate(needs=["G-100"])], "NEEDS_CYCLE"),
        ("bad-priority", [_gate(priority="Urgent")], "PRIORITY"),
        ("priority-not-string", [_gate(priority=2)], "PRIORITY"),
        ("bad-disk", [_gate(disk_gb=-1)], "DISK"),
        ("bad-exec", [_gate(cmd="python3 scripts/a.py")], "EXEC"),
        ("unknown-key", [_gate(ownerx="me")], "UNKNOWN_KEY"),
        # ADR-315 W-T0：域化字段的负例（证明类型/词表校验有牙齿）。
        ("bad-group", [_gate(group="typo-domain")], "GROUP"),
        ("group-not-string", [_gate(group=123)], "TYPE"),
        ("bad-concurrency", [_gate(concurrency=0)], "CONCURRENCY"),
        ("bad-resource", [_gate(resource="gpu")], "RESOURCE"),
        # ADR-332 W-T2：组内 concurrency 混值必红（调度器组 cap 的语义前提）。
        ("group-cap-mixed",
         [_gate(id="G-1", group="doc", concurrency=8),
          _gate(id="G-2", group="doc", concurrency=4)], "GROUP_UNIFORM"),
        ("exclusive-not-string", [_gate(exclusive=True)], "TYPE"),
        ("bad-id", [_gate(id="X-1")], "ID"),
        ("empty", [], "EMPTY"),
        ("bool-expect", [_gate(expect=True)], "EXPECT"),
        ("bad-source", [_gate(source="bogus")], "SOURCE"),
        # ADR-235 S1: 这个值就是 2026-11 前 4 行真实写错的形态（头注里没有它）。
        ("bad-test-kind", [_gate(test_kind="single_crate")], "TEST_KIND"),
    ]
    for name, rows, code in cases:
        want(name, code in codes(rows), codes(rows))
    want("task-needs-source", "SOURCE" in codes([_gate()], family="task"))
    # Task 11 阳性对照：合法 needs 边（无环）+ 合法 priority 不红——
    # NEEDS_UNKNOWN/NEEDS_CYCLE/PRIORITY 只打失真，不误伤合法图。
    want("needs-valid-dag-ok",
         validate([_gate(id="G-1"),
                   _gate(id="G-2", needs=["G-1"], priority="High"),
                   _gate(id="G-3", needs=["G-1", "G-2"])]) == [])
    # ADR-332 W-T2 阳性对照：同组同 cap 不红（GROUP_UNIFORM 只打混值）。
    want("group-cap-uniform-ok",
         validate([_gate(id="G-1", group="doc", concurrency=8),
                   _gate(id="G-2", group="doc", concurrency=8)]) == [])

    def pcodes(doc):
        return {c for c, _ in validate_policy(doc)}

    good_policy = {
        "profiles": {p: {"include_heavy": p != "pr", "jobs": 2,
                        "allow_mutating": p == "release"}
                     for p in PROFILES},
        "exec": {"whitelist": list(EXES), "default_timeout_s": 300,
                 "heavy_timeout_s": 1800, "env_retry": 1,
                 "mutating_prefixes": ["tmp/"], "cargo_semaphore": True},
        "roles": {"local-dev": {"profiles": list(PROFILES)}, "ci": {"profiles": ["pr"]}},
    }
    want("policy-valid-clean", validate_policy(good_policy) == [])
    policy_cases = [
        ("policy-declares-deleted-reuse-ok",
         lambda d: d["profiles"].__setitem__("release",
                                             {**d["profiles"]["release"], "reuse_ok": True}),
         "POLICY_UNKNOWN_KEY"),
        ("policy-mutating-in-pr",
         lambda d: d["profiles"].__setitem__("pr", {**d["profiles"]["pr"], "allow_mutating": True}),
         "POLICY_MUTATING"),
        ("policy-typo-key",
         lambda d: d["profiles"].__setitem__("local", {**d["profiles"]["local"], "alow_mutating": False}),
         "POLICY_UNKNOWN_KEY"),
        ("policy-empty-whitelist",
         lambda d: d["exec"].__setitem__("whitelist", []), "POLICY_EXEC"),
        ("policy-cargo-semaphore-not-bool",
         lambda d: d["exec"].__setitem__("cargo_semaphore", "yes"), "POLICY_TYPE"),
        ("policy-unknown-exe",
         lambda d: d["exec"].__setitem__("whitelist", ["curl"]), "POLICY_EXEC"),
        ("policy-missing-profile",
         lambda d: d["profiles"].pop("nightly", None), "POLICY_PROFILE"),
        ("policy-zero-timeout",
         lambda d: d["exec"].__setitem__("default_timeout_s", 0), "POLICY_TIMEOUT"),
        ("policy-jobs-zero",
         lambda d: d["profiles"].__setitem__("pr", {**d["profiles"]["pr"], "jobs": 0}),
         "POLICY_JOBS"),
        ("policy-role-unknown-profile",
         lambda d: d["roles"].__setitem__("bot", {"profiles": ["weekly"]}), "POLICY_ROLE"),
        ("policy-no-exec",
         lambda d: d.pop("exec", None), "POLICY_EXEC"),
    ]
    for name, mutate, code in policy_cases:
        import copy as _copy
        doc = _copy.deepcopy(good_policy)
        mutate(doc)
        want(name, code in pcodes(doc), pcodes(doc))

    with tempfile.TemporaryDirectory() as tmp:
        good = Path(tmp) / "good.toml"
        good.write_text('[[gate]]\nid = "G-100"\nspec_ref = "x"\n'
                        'cmd = "{python} scripts/a.py"\nexpect = 0\n'
                        'kind = "light"\nnote = "n"\n', encoding="utf-8")
        want("toml-roundtrip", len(load_gates(good)) == 1)
        bad = Path(tmp) / "bad.toml"
        bad.write_text("[[gate]\nid = 'G-100'\n", encoding="utf-8")
        try:
            load_gates(bad)
            want("malformed-raises", False)
        except tomllib.TOMLDecodeError:
            want("malformed-raises", True)

    failed = [c for c in checks if not c[1]]
    for name, _, detail in failed:
        print("FAIL  %s %s" % (name, detail))
    if failed:
        print("SELFTEST: FAILED (%d/%d)" % (len(failed), len(checks)))
        return 1
    print("SELFTEST: ALL ASSERTIONS HELD (%d assertions)" % len(checks))
    return 0

def main(argv=None) -> int:
    p = argparse.ArgumentParser(description="G-138 gate manifest schema")
    p.add_argument("--root", default=str(ROOT))
    p.add_argument("--json", action="store_true")
    p.add_argument("--selftest", action="store_true")
    args = p.parse_args(argv)
    if args.selftest:
        return selftest()
    root = Path(args.root)
    try:
        gates = load_gates(root / "scripts" / "gate_manifest.toml")
        problems = validate(gates)
        tasks = []
        tasks_path = root / "scripts" / "govd" / "tasks.toml"
        if tasks_path.is_file():
            tasks = load_tasks(tasks_path)
            problems += [("TASK:" + c, m) for c, m in validate(tasks, family="task")]
        rows = []
        reg_path = root / "scripts" / "tool_registry.toml"
        if reg_path.is_file():
            sys.path.insert(0, str(root / "scripts"))
            from govd.manifest import load_registry, validate_registry
            rows = list(load_registry(reg_path))
            problems += [("REGISTRY", m) for m in validate_registry(rows)]
        policy_path = root / "scripts" / "govd" / "policy.toml"
        policy_profiles = 0
        if policy_path.is_file():
            policy_doc = load_policy(policy_path)
            policy_profiles = len(policy_doc.get("profiles", {}))
            problems += [("POLICY", m) for m in validate_policy(policy_doc)]
    except (OSError, ValueError, tomllib.TOMLDecodeError) as exc:
        print("FAIL  cannot read manifest: %s: %s" % (type(exc).__name__, exc))
        return 2
    light = sum(1 for g in gates if g.get("kind") == "light")
    heavy = sum(1 for g in gates if g.get("kind") == "heavy")
    print("manifest=%s gates=%d light=%d heavy=%d tasks=%d registry=%d policy_profiles=%d"
          % (root / "scripts" / "gate_manifest.toml", len(gates), light, heavy,
             len(tasks), len(rows), policy_profiles))
    if args.json:
        print(json.dumps([{"code": c, "message": m} for c, m in problems],
                         ensure_ascii=False, indent=2))
    else:
        for code, message in problems:
            print("  [%s] %s" % (code, message))
    if problems:
        print("[FAIL] %d schema finding(s)" % len(problems))
        return 1
    print("[OK] manifest schema valid (%d gates)" % len(gates))
    return 0


if __name__ == "__main__":
    import gate_rc

    sys.exit(gate_rc.run(lambda: main(sys.argv[1:])))
