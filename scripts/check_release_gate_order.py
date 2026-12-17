#!/usr/bin/env python3
# =============================================================================
# check_release_gate_order.py - 发布门序守卫（G-174，A-28）
# =============================================================================
# WHY this gate exists
#   `release.yml` 的 `docker` job 曾只 `needs: build`（测试未过就能推 GHCR），
#   `release` job 曾不依赖 `dual-build`（双构建交叉验证失败仍可创建 Release）。
#   A-28 修正为 `docker.needs ⊇ [build, test]` 与
#   `release.needs ⊇ [build, test, docker, dual-build]`；本门把这两个序约束
#   变成静态机检，防止后续改动把门序悄悄改回去（恒真/恒假守卫都无牙）。
#
# 判据（对 `.github/workflows/release.yml` 为目标，可 `--file` 覆盖）
#   C1 docker job 的 needs 含 build 与 test
#   C2 release job 的 needs 含 build、test、docker、dual-build
#
# Exit dialect (shared with gate_rc): 0 全过 / 1 有发现 / 2 文件缺失或无法解析
#
# Usage:
#   py -3 scripts/check_release_gate_order.py
#   py -3 scripts/check_release_gate_order.py --file <path>
#   py -3 scripts/check_release_gate_order.py --selftest
#   py -3 scripts/check_release_gate_order.py --json
# =============================================================================
import argparse
import json
import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
DEFAULT_REL = ".github/workflows/release.yml"

REQUIRED = {
    "docker": ("build", "test"),
    "release": ("build", "test", "docker", "dual-build"),
}

_JOB_RE = re.compile(r"^  ([A-Za-z0-9_-]+):\s*$")
_NEEDS_RE = re.compile(r"^    needs:\s*(.*)$")


def parse_jobs_needs(text):
    """从 workflow 文本解析 {job_id: set(needs)}（只扫 `jobs:` 块）。

    返回 dict；未找到任何 job 时返回空 dict（调用方判 2 不可判定）。
    """
    jobs = {}
    cur = None
    in_jobs = False
    lines = text.splitlines()
    i = 0
    while i < len(lines):
        line = lines[i]
        if re.match(r"^jobs:\s*$", line):
            in_jobs = True
            cur = None
            i += 1
            continue
        if in_jobs and re.match(r"^\S", line):
            in_jobs = False
            cur = None
        if in_jobs:
            m = _JOB_RE.match(line)
            if m:
                cur = m.group(1)
                jobs.setdefault(cur, set())
            elif cur is not None:
                m2 = _NEEDS_RE.match(line)
                if m2:
                    rest = m2.group(1).strip()
                    if rest.startswith("["):
                        items = [x.strip().strip("'\"") for x in rest.strip("[]").split(",") if x.strip()]
                        jobs[cur].update(items)
                    elif rest:
                        jobs[cur].add(rest.strip("'\""))
                    else:
                        j = i + 1
                        while j < len(lines) and re.match(r"^\s+-\s+", lines[j]):
                            jobs[cur].add(lines[j].split("-", 1)[1].strip().strip("'\""))
                            j += 1
        i += 1
    return jobs


def check_text(text):
    """返回 (rc, findings)。"""
    jobs = parse_jobs_needs(text)
    if not jobs:
        return 2, ["[G-174] UNDECIDABLE: 未解析出任何 jobs（文件缺失/改动格式）"]
    findings = []
    for job, required in REQUIRED.items():
        if job not in jobs:
            findings.append("[G-174] 找不到 job `%s`（被改名或删除，门序无从判定）" % job)
            continue
        missing = [n for n in required if n not in jobs[job]]
        if missing:
            findings.append(
                "[G-174] `%s.needs` 缺少 %s（实际=%s）"
                % (job, ", ".join(missing), sorted(jobs[job]) or [])
            )
    return (1 if findings else 0), findings


def run_all(root, file_path=None):
    path = Path(file_path) if file_path else Path(root) / DEFAULT_REL
    if not path.is_file():
        return 2, ["[G-174] UNDECIDABLE: %s 不存在" % path], []
    try:
        text = path.read_text(encoding="utf-8", errors="replace")
    except OSError as exc:
        return 2, ["[G-174] UNDECIDABLE: 无法读取 %s (%s)" % (path, exc)], []
    rc, findings = check_text(text)
    return rc, findings, [{"file": str(path)}]


OLD_SAMPLE = """\
jobs:
  build:
    runs-on: ubuntu-latest
  dual-build:
    needs: [build]
  test:
    needs: [build]
  docker:
    needs: build
    runs-on: ubuntu-latest
  release:
    needs: [build, test, docker]
    runs-on: ubuntu-latest
"""

NEW_SAMPLE = """\
jobs:
  build:
    runs-on: ubuntu-latest
  dual-build:
    needs: [build]
  test:
    needs: [build]
  docker:
    needs: [build, test]
    runs-on: ubuntu-latest
  release:
    needs: [build, test, docker, dual-build]
    runs-on: ubuntu-latest
"""


def selftest():
    checks = []
    rc, f = check_text(NEW_SAMPLE)
    checks.append(("正例（新样式）→ rc=0", rc == 0, "rc=%d findings=%s" % (rc, f)))
    rc, f = check_text(OLD_SAMPLE)
    checks.append((
        "负例（旧样式缺 test/dual-build）→ rc=1 且双发现",
        rc == 1 and len(f) == 2 and any("docker" in x for x in f) and any("release" in x for x in f),
        "rc=%d findings=%s" % (rc, f),
    ))
    rc, f = check_text("jobs:\n  docker:\n    needs: [build, test]\n")
    checks.append((
        "缺 release job → rc=1 且指出缺 job",
        rc == 1 and any("release" in x for x in f),
        "rc=%d findings=%s" % (rc, f),
    ))
    rc, f = check_text("not a workflow at all\n")
    checks.append(("无法解析 → rc=2 不可判定（不判绿）", rc == 2, "rc=%d findings=%s" % (rc, f)))
    rc, f, _ = run_all(ROOT)
    checks.append(("仓库真文件 release.yml → rc=0", rc == 0, "rc=%d findings=%s" % (rc, f)))

    failed = 0
    for name, ok, detail in checks:
        print("%-52s %s%s" % (name, "OK" if ok else "FAIL", "" if ok else "  (%s)" % detail))
        if not ok:
            failed += 1
    print("[selftest] %d/%d assertions passed" % (len(checks) - failed, len(checks)))
    return 0 if failed == 0 else 1


def main(argv=None):
    parser = argparse.ArgumentParser(description="G-174 release gate-order guard")
    parser.add_argument("--selftest", action="store_true")
    parser.add_argument("--json", action="store_true")
    parser.add_argument("--root", default=str(ROOT))
    parser.add_argument("--file", default=None)
    args = parser.parse_args(argv)

    if args.selftest:
        return selftest()

    rc, findings, meta = run_all(args.root, args.file)
    if args.json:
        print(json.dumps({"rc": rc, "findings": findings, "meta": meta}, ensure_ascii=False))
        return rc
    for line in findings:
        print(line)
    print("[VERDICT] rc=%d (%s)" % (
        rc, {0: "发布门序 C1+C2 全绿", 1: "有发现", 2: "不可判定"}[rc]))
    return rc


if __name__ == "__main__":
    import gate_rc
    sys.exit(gate_rc.run(lambda: main(sys.argv[1:])))
