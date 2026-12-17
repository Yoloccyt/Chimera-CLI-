
#!/usr/bin/env python3
"""分支治理门：可恢复性（J1）与可持续性（J2）两条机器判据。

WHY 需要这个门：本仓的分支治理此前全靠人记——分支要不要推远端、要不要开 PR、
僵尸分支何时清理，都不在任何判据里，于是长期存在三种实测形态：

1) 有独立提交却只在本机磁盘（磁盘故障即永久丢失；实测曾有单分支 179 个提交
   叠加 123 条未提交改动只在本地，无远端副本、无 PR、无 CI）；
2) 已推送却无 PR ⇒ ci.yml 不触发（CONTRIBUTING `1：CI 仅在 PR 目标 main 与
   push main 时触发）⇒ 该分支的提交从未被任何判决覆盖；
3) 三十余条已并入 main 的分支仍留在本地，真实在途面被僵尸分支掩盖。

这三条都不是风格问题，是**可恢复性**与**可见性**的资产问题。本门把其中可机械
判定的两条（1 与 3）固化为判据；第 2 条依赖 PR 存在性（CI 无 API 凭据，本地 git
也看不到 PR）——不假装能判，明确留白。

判据（全部只读本地 git 事实：零网络、零编译、零写盘）：

  J1 可恢复性：分支相对 trunk 有独立提交（ahead>0）却**没有与本地同 SHA 的远端
     副本** ⇒ 红。允许豁免者逐条登记在 scripts/branch_hygiene_freeze.txt 的
     [no-remote-copy] 段，且必须给理由（无理由行按失真处理）。
  J2 可持续性：已并入 trunk（ahead==0）却仍留在本地的分支 = 僵尸分支。其**数量**
     不得超过登记册 [merged-zombie-ceiling] 的上限；上限只减不增。
     WHY 用数量上限而不是逐条名单：分支集合是**本机事实**，别的克隆没有这些分支，
     逐条名单会在他人机器上误判；数量上限是可移植的棘轮旋钮。
  J3 可判定性：拿不到本地分支列表、找不到 trunk 引用、或登记册缺失 ⇒ 退 2
     （不可判定），**不判通过**——扫不到对象时判绿是本仓最常见的假绿通道。

退出码：0 = 绿；1 = 红；2 = 不可判定（对象/环境缺失）。

用法：
  python scripts/check_branch_hygiene.py             # 真实判据
  python scripts/check_branch_hygiene.py --selftest  # 夹具证明门有牙齿
"""
from __future__ import annotations

import argparse
import pathlib
import subprocess
import sys

ROOT = pathlib.Path(__file__).resolve().parents[1]
FREEZE = ROOT / "scripts" / "branch_hygiene_freeze.txt"

# trunk 候选：优先远端主干，其次本地主干，最后本地 master。
# WHY 不猜分支名：判据只认「仓库里确实存在的这个引用」，找不到就退 2 而不是退 0。
TRUNK_CANDIDATES = ("refs/remotes/origin/main", "refs/heads/main", "refs/heads/master")


def git(repo, *args):
    """执行一条 git 命令并返回去空白 stdout；失败返回 None。

    WHY 返回 None 而不是抛：git 的非零退出在本门里一律是「环境/对象不可判定」，
    须由调用方翻译成退出码 2（不可判定），绝不能借用 1（红）。
    """
    proc = subprocess.run(
        ["git", "-C", str(repo)] + list(args),
        capture_output=True, text=True, encoding="utf-8", errors="replace",
    )
    if proc.returncode != 0:
        return None
    return proc.stdout.strip()


def load_freeze(path=FREEZE):
    """解析登记册：返回 ({豁免分支: 理由}, 僵尸上限 or None)。"""
    allow = {}
    ceiling = None
    if not path.exists():
        return allow, ceiling
    current = None
    for raw in path.read_text(encoding="utf-8").splitlines():
        line = raw.strip()
        if not line or line.startswith("#"):
            continue
        if line.startswith("[") and line.endswith("]"):
            current = line[1:-1].strip()
            continue
        if current == "no-remote-copy":
            name, _, reason = line.partition("—")
            allow[name.strip()] = reason.strip()
        elif current == "merged-zombie-ceiling":
            head = line.split("#")[0].strip()
            if head.isdigit():
                ceiling = int(head)
    return allow, ceiling


def collect(repo):
    """采集分支治理事实；无法判定时返回 {"error": ...}。"""
    trunk = None
    for candidate in TRUNK_CANDIDATES:
        if git(repo, "rev-parse", "--verify", "--quiet", candidate) is not None:
            trunk = candidate
            break
    if trunk is None:
        return {"error": "找不到 trunk 引用（试过 %s）" % ", ".join(TRUNK_CANDIDATES)}

    listing = git(repo, "for-each-ref", "--format=%(refname:short)", "refs/heads")
    if listing is None:
        return {"error": "git for-each-ref 失败：拿不到本地分支列表"}
    names = [item.strip() for item in listing.splitlines() if item.strip()]
    if not names:
        return {"error": "本地分支列表为空：扫描面塌了，不能据此判绿"}

    rows = []
    for name in names:
        counts = git(repo, "rev-list", "--left-right", "--count", "%s...%s" % (trunk, name))
        if counts is None:
            return {"error": "无法计算 %s 相对 trunk 的提交差" % name}
        parts = counts.split()
        if len(parts) != 2:
            return {"error": "无法解析 %s 的提交差：%r" % (name, counts)}
        behind, ahead = int(parts[0]), int(parts[1])
        local_sha = git(repo, "rev-parse", "refs/heads/%s" % name)
        remote_sha = git(repo, "rev-parse", "--verify", "--quiet", "refs/remotes/origin/%s" % name)
        upstream = git(repo, "rev-parse", "--abbrev-ref", "--symbolic-full-name", "%s@{upstream}" % name)
        if remote_sha is None and upstream:
            remote_sha = git(repo, "rev-parse", "--verify", "--quiet", upstream)
        rows.append({
            "name": name,
            "ahead": ahead,
            "behind": behind,
            "sha": local_sha,
            "remote_sha": remote_sha,
            "has_remote": bool(remote_sha) and remote_sha == local_sha,
        })
    return {"trunk": trunk, "trunk_short": trunk.rsplit("/", 1)[-1], "rows": rows}


def judge(facts, allow, ceiling):
    """把事实翻译成 findings；空列表 = 绿。"""
    findings = []
    if ceiling is None:
        return [("J3", "-", "登记册缺 [merged-zombie-ceiling]：棘轮旋钮缺失，不可判定")]
    zombies = []
    for row in facts["rows"]:
        if row["ahead"] > 0 and not row["has_remote"]:
            if row["name"] in allow:
                if not allow[row["name"]]:
                    findings.append(("J1-EXEMPT", row["name"],
                                     "豁免登记缺理由：无理由的豁免按失真处理"
                                     "（登记册必须写清为何本地是唯一副本）"))
                continue
            if row["remote_sha"]:
                why = "远端副本落后于本地：有 %d 个提交未推送" % row["ahead"]
            else:
                why = "有 %d 个独立提交但没有任何远端副本（磁盘故障即永久丢失）" % row["ahead"]
            findings.append(("J1", row["name"], why))
        if row["ahead"] == 0 and row["name"] != facts.get("trunk_short"):
            zombies.append(row["name"])
    if len(zombies) > ceiling:
        findings.append(("J2", "%d 个" % len(zombies),
                         "僵尸分支（已并入 trunk 却仍在本地）数量 %d 超过上限 %d：%s"
                         % (len(zombies), ceiling, ", ".join(sorted(zombies)))))
    facts["zombies"] = zombies
    return findings


def _fixture_repo(base):
    """构造夹具仓库：trunk + 一个未推送分支 + 一个已并入的僵尸分支。"""
    def g(*args):
        subprocess.run(["git", "-C", str(base)] + list(args),
                       check=True, capture_output=True, text=True)
    # WHY 先建目录：git -C <dir> init 要求 <dir> 已存在，否则 rc=128。
    base.mkdir(parents=True, exist_ok=True)
    g("init", "-b", "main")
    g("config", "user.email", "selftest@example.invalid")
    g("config", "user.name", "branch-hygiene-selftest")
    (base / "f.txt").write_text("x\n", encoding="utf-8")
    g("add", "-A")
    g("commit", "-m", "init")
    g("branch", "old/merged")
    g("checkout", "-b", "feat/unpushed")
    (base / "f.txt").write_text("y\n", encoding="utf-8")
    g("commit", "-am", "change")
    g("checkout", "main")
    return base


def selftest():
    """证明门有牙齿：正反两个方向 + 不可判定不判绿 + 真变异失去承重。"""
    import gate_rc

    cases = []

    def case(label, ok):
        cases.append((label, bool(ok)))
        print("[SELFTEST%s] %s" % ("" if ok else "-FAIL", label))

    tmp = pathlib.Path(gate_rc.tmpdir(prefix="branch-hygiene-selftest-"))
    repo = _fixture_repo(tmp / "repo")

    facts = collect(repo)
    case("夹具仓库可被采集（trunk=%s）" % facts.get("trunk"), "error" not in facts)

    findings = judge(facts, {}, 1)
    codes = {code for code, _n, _m in findings}
    names = {name for _c, name, _m in findings}
    case("未推送分支被判 J1", "J1" in codes and "feat/unpushed" in names)
    over = judge(facts, {}, 0)
    within = judge(facts, {}, 1)
    case("僵尸分支数超上限 ⇒ 判 J2",
         any(code == "J2" for code, _n, _m in over))
    case("僵尸分支数在上限内 ⇒ 不判 J2",
         not any(code == "J2" for code, _n, _m in within))

    registered = judge(facts, {"feat/unpushed": "夹具豁免"}, 1)
    case("登记入豁免清单后 J1 不再判红（豁免是唯一出口）",
         not any(code == "J1" for code, _n, _m in registered))

    # WHY 必须有这一条：豁免是本门唯一的逃逸口，无理由的豁免行就是「静默放行」
    # 的入口——文档写「无理由按失真处理」而实现不查，等于自己写一条假绿通道。
    unreasoned = judge(facts, {"feat/unpushed": ""}, 1)
    case("豁免行缺理由 ⇒ 判 J1-EXEMPT（不得静默放行）",
         any(code == "J1-EXEMPT" for code, _n, _m in unreasoned))

    # 牙齿检验：把 ahead 判定变异成恒 0 ⇒ 未推送分支必须**不再**被发现。
    # 若变异后仍然发现，说明 J1 并不依赖提交差，本检查是摆设。
    mutated = {"trunk": facts["trunk"], "trunk_short": facts["trunk_short"],
               "rows": [dict(row, ahead=0, has_remote=True) for row in facts["rows"]]}
    mutated_findings = judge(mutated, {}, 1)
    case("真变异（ahead 恒 0）会让 J1 失效 ⇒ J1 确实承重",
         not any(code == "J1" for code, _n, _m in mutated_findings))

    collapsed = collect(tmp / "not-a-repo")
    case("非 git 目录 ⇒ 不可判定（不得判绿）", "error" in collapsed)

    missing_register = judge(facts, {}, None)
    case("登记册缺上限 ⇒ 不可判定（不得判绿）",
         any(code == "J3" for code, _n, _m in missing_register))

    rc = sum(1 for _l, ok in cases if not ok)
    print("[SELFTEST] %d/%d fixtures passed" % (len(cases) - rc, len(cases)))
    return 0 if rc == 0 else 1


def main(argv):
    parser = argparse.ArgumentParser(description="分支治理门")
    parser.add_argument("--selftest", action="store_true")
    args = parser.parse_args(argv[1:])
    if args.selftest:
        return selftest()

    facts = collect(ROOT)
    if "error" in facts:
        print("[UNDECIDABLE] %s" % facts["error"])
        return 2
    allow, ceiling = load_freeze()
    if ceiling is None:
        print("[UNDECIDABLE] 登记册缺 [merged-zombie-ceiling]：棘轮旋钮缺失，不判通过")
        return 2
    findings = judge(facts, allow, ceiling)
    zombies = facts.get("zombies", [])
    print("[INFO] trunk=%s; local branches=%d; 豁免登记=%d; 僵尸分支=%d（上限 %d）"
          % (facts["trunk"], len(facts["rows"]), len(allow), len(zombies), ceiling))
    if not findings:
        print("[OK] 分支治理成立：无未推送的在途分支，僵尸分支数未超上限")
        return 0
    for code, name, message in findings:
        print("[FAIL] [%s] %s：%s" % (code, name, message))
    print("[SUM] findings=%d" % len(findings))
    return 1


if __name__ == "__main__":
    import gate_rc  # 崩溃退 2，绝不借用 1（F32/F33）
    sys.exit(gate_rc.run(lambda: main(sys.argv)))
