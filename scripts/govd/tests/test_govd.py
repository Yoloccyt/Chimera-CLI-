"""govd self-tests (stdlib unittest). ADR-228 P3 batches I3-I5."""
from __future__ import annotations

import ast
import io
import json
import subprocess
import sys
import tempfile
import threading
import unittest
from unittest import mock
import xml.etree.ElementTree as ET
from contextlib import ExitStack, redirect_stderr, redirect_stdout
from concurrent.futures import ThreadPoolExecutor as _RealPool
from pathlib import Path
from types import SimpleNamespace
ROOT = Path(__file__).resolve().parents[3]
if str(ROOT) not in sys.path:
    sys.path.insert(0, str(ROOT))

from scripts.govd import classify, cli, executor, manifest, planner, policy, report, store
from scripts.govd.model import Attempt, Profile, RunMeta, Task, Verdict

MANIFEST = ROOT / "scripts" / "gate_manifest.toml"
POLICY = ROOT / "scripts" / "govd" / "policy.toml"

# Single pinned census of gate_manifest.toml. Adding or removing a gate must
# update these three numbers in the same commit (G-147 wiring: 159 =
# 152 light + 7 heavy; 2026-11-14 合流 = HEAD 144 道 + feat 侧 5 道，两门重号按
# G-148/G-149 顺延，见 gate_manifest.toml 的「合流裁决」块；ADR-315 W-T1 新增
# G-160 exclusive 互斥负控 ⇒ 156 → 157；L1-B-4 新增 G-161/G-162 零装配面登记门
# (正式门 + --selftest 自测门，均 light) ⇒ 157 → 159). Every other assertion in this file derives from here
# instead of repeating the literals -- on the wiring day three separate
# assertions failed for what is one fact, which is the cost of duplicating it.
# 自锁已实测：只加门不改这三值 ⇒ 本文件自己的 test_real_census 先红（159 != 157）。
# L1-F 波次（2026-11-18）新增 G-165/G-166（L1 公开面棘轮）与 G-167/G-168
# （L1 错误模型）四条 light 门 ⇒ 159 → 163；同时把 G-163/G-164 漏登的 +2 补齐
# （实测量尺 = 165 = 158 light + 7 heavy）。
# L2 Round-2 W7（2026-11-19/20，ADR-325/326/327）新增 G-169/G-170/G-171/G-172
# 四条 light 门 ⇒ 165 → 169（实测量尺 = 169 = 162 light + 7 heavy；
# ADR-328 W-G G-6 校正 2026-11-21——加门批未同批更新钉点致 G-147 红）。
CENSUS_TOTAL, CENSUS_LIGHT, CENSUS_HEAVY = 169, 162, 7
PR_SUM_LINE = f"selected={CENSUS_LIGHT} total={CENSUS_TOTAL} skipped={CENSUS_HEAVY}"

def make_task(**kw):
    base = {"id": "T-1", "cmd": "{python} -c pass", "expect": 0,
            "kind": "light", "spec_ref": "test", "note": "test"}
    base.update(kw)
    return Task(**base)


class TempDirTest(unittest.TestCase):

    def setUp(self):
        base = ROOT / "tmp"
        base.mkdir(exist_ok=True)
        self.tmp = Path(tempfile.mkdtemp(prefix="govd-test-", dir=str(base)))

    def tearDown(self):
        for p in sorted(self.tmp.rglob("*"), key=lambda x: len(str(x)), reverse=True):
            if p.is_file():
                p.unlink()
            elif not any(p.iterdir()):
                p.rmdir()
        self.tmp.rmdir()

    def write(self, name, text):
        p = self.tmp / name
        p.parent.mkdir(parents=True, exist_ok=True)
        p.write_text(text, encoding="utf-8")
        return p


class ClassifyTests(unittest.TestCase):
    ENV_CASES = (
        ("ghost-pipefail-two-line",
         "scripts/check_doc_drift.sh: line 40: set: pipefail\n: invalid option name\n",
         "bash s.sh", True),
        ("ghost-bad-interpreter", "/bin/sh: Bad interpreter.\n", "sh s.sh", True),
        ("py-crash-traceback",
         "Traceback (most recent call last):\n  File \"x.py\", line 1\n",
         "{python} x.py", True),
        ("real-finding-nosuchfile-midbody",
         "[GAP-A] a -> b violates rule\nref: No such file or directory (context only)\n",
         "bash s.sh", False),        ("real-verdict-chinese-undecidable",
         "!! 不可判定：找不到可执行 pwsh\n", "{python} x.py", False),
        ("real-verdict-normal-fail",
         "[FAIL] three-way reconciliation found gaps\n", "bash s.sh", False),
        ("shell-sig-without-error-shape",
         "note: invalid option name is not accepted here\n[FAIL] 2 gaps\n",
         "bash s.sh", False),
        # Measured shape from release-lane task R-01 on a Windows host: cargo
        # aborts on a long path and prints its usage banner, then exits 1 --
        # identical to a real "rustfmt found diffs" verdict.
        ("cargo-longpath-usage-banner",
         "文件名或扩展名太长。 (os error 206)\nThis utility formats all bin and lib files"
         " of the current crate using rustfmt.\n\nUsage: cargo fmt [OPTIONS]\n",
         "cargo fmt --all -- --check", True),
        ("shell-quoting-longpath-mid-body",
         "scripts/x.sh: cannot stat: os error 206\n[FAIL] real finding\n",
         "bash s.sh", False),
        ("empty-log", "\n\n", "bash s.sh", False),
    )

    VERDICT_CASES = (
        ("expect1-crash-is-not-ok", 1, 1,
         "Traceback (most recent call last):\nSyntaxError: bad decode\n", Verdict.ENV),
        ("cargo-longpath-exit1-is-env-not-mismatch", 1, 0,
         "文件名或扩展名太长。 (os error 206)\nUsage: cargo fmt [OPTIONS] [-- <rustfmt_options>...]\n",
         Verdict.ENV),
        ("expect1-real-red-is-ok", 1, 1,
         "[GAP] two sources disagree\n[FAIL] 2 gaps\n", Verdict.OK),
        ("expect0-green-is-ok", 0, 0, "[OK] all gates as expected\n", Verdict.OK),
        ("expect0-undecidable-is-env", 2, 0,
         "[UNDECIDABLE] missing data file: scripts/x.toml\n", Verdict.ENV),
        # Codes outside the 0/1/2 dialect cannot be verdicts (G-138 enforces the
        # expect side); each of these three was measured as a false `mismatch`.
        ("abnormal-shell-127-is-env", 127, 0, "", Verdict.ENV),
        ("abnormal-fastfail-is-env", 3221225773, 1, "", Verdict.ENV),
        ("abnormal-rpc-console-is-env", 2147516553, 0, "", Verdict.ENV),
        ("expect2-is-honoured-as-ok", 2, 2, "[UNDECIDABLE] declared\n", Verdict.OK),
    )

    def test_env_fixture_count_is_ten(self):
        self.assertEqual(len(self.ENV_CASES), 10)

    def test_env_fixtures(self):
        for name, text, cmd, want in self.ENV_CASES:
            with self.subTest(name=name):
                got = classify.env_failure_reason(text, cmd) is not None
                self.assertEqual(got, want)

    def test_verdict_order(self):
        for name, rc, exp, text, want in self.VERDICT_CASES:
            with self.subTest(name=name):
                got = classify.classify(rc, exp, text, "{python} x.py")[0]
                self.assertIs(got, want)

    def test_legacy_and_govd_classifiers_agree_on_every_env_fixture(self):
        """The rollback surface must not disagree with the default surface.

        Both engines keep their own classifier on purpose (a fallback that imports
        the thing it replaces is not a fallback), but then "pinned by the same
        fixtures" has to be *checked*, not asserted: this run drives every fixture
        through both implementations and compares the outcome.
        """
        from scripts import run_gate_manifest as legacy
        for name, text, cmd, want in self.ENV_CASES:
            with self.subTest(name=name):
                self.assertEqual(legacy.env_failure_reason(text, cmd) is not None, want)
        for sig in classify.AMBIGUOUS_ENV_SIGS:
            self.assertIn(sig, legacy.AMBIGUOUS_ENV_SIGS, "legacy missing signature")
        for sig in classify.UNCONDITIONAL_ENV_SIGS:
            self.assertIn(sig, legacy.UNCONDITIONAL_ENV_SIGS, "legacy missing signature")
        # Same comparison one level up: the three-way verdict itself.
        for name, rc, expect, text, want in self.VERDICT_CASES:
            with self.subTest(verdict=name):
                self.assertEqual(legacy.classify(rc, expect, text, "{python} x.py")[0],
                                 want.value)

    def test_attempt_precedence(self):
        launch = classify.classify_attempt(0, 0, "", "x", launch_error="OSError")
        self.assertIs(launch[0], Verdict.LAUNCH)
        timeout = classify.classify_attempt(None, 0, "note", "x", timed_out=True)
        self.assertIs(timeout[0], Verdict.TIMEOUT)
        self.assertEqual(timeout[1], "timeout")

GATE = """[[gate]]
id = "%s"
spec_ref = "test"
cmd = "{python} -c pass"
expect = 0
kind = "light"
note = "test"
"""


class ManifestTests(TempDirTest):

    def test_real_census(self):
        tasks = manifest.load(MANIFEST)
        ids = [t.id for t in tasks]
        self.assertEqual(len(tasks), CENSUS_TOTAL)
        self.assertEqual(len(set(ids)), CENSUS_TOTAL)
        self.assertEqual(sum(1 for t in tasks if t.kind == "light"), CENSUS_LIGHT)
        self.assertEqual(sum(1 for t in tasks if t.kind == "heavy"), CENSUS_HEAVY)

    def test_digest_is_order_independent_and_sensitive(self):
        tasks = manifest.load(MANIFEST)
        self.assertEqual(manifest.digest(tasks), manifest.digest(tuple(reversed(tasks))))
        self.assertNotEqual(manifest.digest(tasks), manifest.digest(tasks[:-1]))
        self.assertEqual(len(manifest.digest(tasks)), 64)

    def test_v2_defaults_are_explicit(self):
        path = self.write("ok.toml", GATE % "G-1")
        task = manifest.load(path)[0]
        self.assertEqual(task.timeout_s, 300)
        self.assertEqual(task.retry, -1)
        self.assertFalse(task.mutating)
        self.assertEqual(task.profiles, ())
        self.assertEqual(task.source, "gate")

    def test_invalid_manifests_are_rejected(self):
        base = GATE % "G-1"
        cases = (
            ("duplicate", base + GATE % "G-1", "duplicate gate id"),
            ("expect", base.replace("expect = 0", "expect = 3"), "expect must be"),
            ("kind", base.replace('kind = "light"', 'kind = "medium"'), "kind must be"),
            ("profile", base + 'profiles = ["staging"]\n', "unknown profile"),
            ("retry", base + "retry = 9\n", "retry must be"),
            ("timeout", base + "timeout_s = 0\n", "timeout_s must be"),
        )
        for name, text, needle in cases:
            with self.subTest(name=name):
                path = self.write(name + ".toml", text)
                with self.assertRaises(manifest.ManifestError) as ctx:
                    manifest.load(path)
                self.assertIn(needle, str(ctx.exception))

    def test_empty_manifest_is_never_a_pass(self):
        path = self.write("empty.toml", "# no gates\n")
        with self.assertRaises(manifest.ManifestError):
            manifest.load(path)

    def test_registry_rows_need_lifecycle_and_evidence(self):
        rows = (
            {"script": "scripts/a.py", "status": "active", "owner": "x", "evidence": "y"},
            {"script": "scripts/a.py", "status": "zombie"},
            {"script": "a.py", "status": "active", "owner": "", "evidence": ""},
        )
        text = chr(10).join(manifest.validate_registry(rows))
        self.assertIn("duplicate script", text)
        self.assertIn("status must be one of", text)
        self.assertIn("under scripts/", text)
        self.assertIn("owner is required", text)
        # Spec 3.2 requires BOTH columns per row: owner without evidence is an
        # unevaluated claim, which is what this register exists to prevent.
        self.assertIn("evidence is required", text)


class PlannerTests(unittest.TestCase):

    # W3a（ADR-328 T-1, 2026-11-21）：needs 边删除 ⇒ toposort 退化为恒等稳定序,
    # 原 test_toposort_respects_needs_and_is_stable / test_cycle_is_plan_error
    # 的被测语义（边约束 + 防环）不复存在,随面退场（测试不留假绿）。

    def test_shards_cover_every_task_once(self):
        tasks = [make_task(id="T-%02d" % i) for i in range(5)]
        parts = planner.shards(tasks, 4)
        self.assertEqual(len(parts), 4)
        flat = [t.id for part in parts for t in part]
        self.assertEqual(sorted(flat), sorted(t.id for t in tasks))

    def test_mutating_requires_both_profile_and_flag(self):
        tasks = [make_task(id="M-1", mutating=True), make_task(id="L-1")]
        pr = Profile("pr", False, 1, False)
        selected, skipped = planner.plan(tasks, pr, False)
        self.assertEqual([t.id for t in selected], ["L-1"])
        self.assertEqual([t.id for t in skipped], ["M-1"])
        rel = Profile("release", True, 1, True)
        self.assertEqual(len(planner.plan(tasks, rel, True)[0]), 2)
        self.assertEqual(len(planner.plan(tasks, rel, False)[0]), 1)


class PolicyTests(unittest.TestCase):

    def setUp(self):
        self.pol = policy.load(POLICY)

    def test_profiles_and_roles(self):
        self.assertEqual(sorted(self.pol.profiles), ["local", "nightly", "pr", "release"])
        self.assertEqual(self.pol.profiles["pr"].jobs, 4)
        self.assertFalse(self.pol.profiles["pr"].include_heavy)
        self.assertTrue(self.pol.profiles["nightly"].include_heavy)
        self.assertTrue(self.pol.profiles["release"].allow_mutating)
        self.assertIsNone(policy.role_check(self.pol, "ci", "pr"))
        self.assertIn("may not run", policy.role_check(self.pol, "ci", "release"))
        self.assertIn("unknown role", policy.role_check(self.pol, "root", "pr"))

    def test_whitelist_and_tokenizer(self):
        self.assertIsNone(policy.whitelist_check(self.pol, "{python} scripts/x.py"))
        self.assertIsNone(policy.whitelist_check(self.pol, "bash scripts/x.sh"))
        self.assertIn("not whitelisted", policy.whitelist_check(self.pol, "powershell -c x"))
        self.assertIn("cannot tokenize", policy.whitelist_check(self.pol, 'python "oops'))
        self.assertIn("empty cmd", policy.whitelist_check(self.pol, "   "))

    def test_timeouts_and_retry_budget(self):
        heavy = [t for t in manifest.load(MANIFEST) if t.kind == "heavy"][0]
        self.assertEqual(heavy.timeout_s, 1800)
        self.assertEqual(policy.timeout_for(make_task(), self.pol), 300)
        self.assertEqual(policy.timeout_for(heavy, self.pol), 1800)
        self.assertEqual(policy.timeout_for(make_task(timeout_s=7), self.pol), 7)
        self.assertEqual(policy.retry_budget(make_task(), self.pol), 1)
        self.assertEqual(policy.retry_budget(make_task(retry=0), self.pol), 0)
        self.assertEqual(policy.retry_budget(make_task(retry=2), self.pol), 2)

    def test_violations_ignore_mutable_prefixes(self):
        before = {"scripts/a.py"}
        after = {"scripts/a.py", "tmp/x.log", "target/debug/y", "scripts/b.py"}
        got = policy.violations(before, after, self.pol.mutable_prefixes)
        self.assertEqual(got, ["scripts/b.py"])


class StoreTests(TempDirTest):

    def test_chain_roundtrip_and_verify(self):
        j = store.Journal(self.tmp, "r1")
        j.append("run_start", {"profile": "pr"})
        j.attempt(Attempt("T-1", 1, Verdict.OK, 0, 0.5, "rc=0"))
        j.append("run_end", {"counts": {"ok": 1}})
        ok, n, bad, reason = store.verify(j.events)
        self.assertTrue(ok, reason)
        self.assertEqual((n, bad), (3, 0))

    def test_tamper_payload_is_detected(self):
        j = store.Journal(self.tmp, "r2")
        j.append("run_start", {"profile": "pr"})
        doc = json.loads(j.events.read_text(encoding="utf-8").splitlines()[0])
        doc["payload"]["profile"] = "release"
        line = json.dumps(doc, sort_keys=True, separators=(",", ":"), ensure_ascii=False)
        j.events.write_text(line + chr(10), encoding="utf-8")
        ok, n, bad, reason = store.verify(j.events)
        self.assertFalse(ok)
        self.assertEqual((n, bad), (0, 1))
        self.assertIn("sha mismatch", reason)

    def test_bad_json_and_missing_journal(self):
        p = self.write("j.jsonl", "{not json}" + chr(10))
        ok, n, bad, reason = store.verify(p)
        self.assertFalse(ok)
        self.assertEqual((n, bad), (0, 1))
        self.assertIn("bad json", reason)
        ok, n, bad, reason = store.verify(self.tmp / "nope.jsonl")
        self.assertFalse(ok)
        self.assertEqual(reason, "journal missing")

    def test_index_rebuild_and_latest_pointer(self):
        for rid in ("r4", "r5"):
            j = store.Journal(self.tmp, rid)
            j.attempt(Attempt("T-1", 1, Verdict.OK, 0, 0.1, "rc=0"))
            j.attempt(Attempt("T-2", 1, Verdict.MISMATCH, 1, 0.2, "rc=1!=0"))
        self.assertEqual(store.rebuild_index(self.tmp), 4)
        store.write_latest(self.tmp, "r5", {"status": "done"})
        self.assertEqual(store.read_latest(self.tmp), "r5")
        (self.tmp / "tmp" / "govd" / "latest.json").unlink()
        self.assertEqual(store.read_latest(self.tmp), "")


class ReportTests(unittest.TestCase):

    def attempts(self):
        return [Attempt("T-1", 1, Verdict.OK, 0, 0.1, "rc=0"),
                Attempt("T-2", 1, Verdict.MISMATCH, 1, 0.2, "rc=1!=0")]

    def test_counts_and_sum_line(self):
        line = report.sum_line(self.attempts(), [make_task(id="T-3"), make_task(id="T-4")], 4)
        self.assertIn("ok=1 mismatch=1", line)
        self.assertIn("skip=2", line)
        self.assertIn("total 4/4", line)

    def test_exit_code_dialect(self):
        one_ok = [Attempt("T-1", 1, Verdict.OK, 0, 0.1, "")]
        self.assertEqual(report.exit_code(one_ok, [], 1), 0)
        self.assertEqual(report.exit_code(self.attempts(), [], 2), 1)
        for verdict in (Verdict.ENV, Verdict.TIMEOUT, Verdict.LAUNCH, Verdict.UNKNOWN):
            row = [Attempt("T-1", 1, verdict, None, 0.1, "")]
            self.assertEqual(report.exit_code(row, [], 1), 2, verdict)
        self.assertEqual(report.exit_code(one_ok, [], 2), 2)

    def test_junit_is_well_formed(self):
        xml = report.to_junit(self.attempts(), [make_task(id="T-3")])
        root = ET.fromstring(xml)
        self.assertEqual(root.tag, "testsuite")
        self.assertEqual(root.get("tests"), "3")
        self.assertEqual(root.get("failures"), "1")
        self.assertEqual(root.get("skipped"), "1")

    def test_json_and_step_summary(self):
        meta = RunMeta("r1", "pr", "2026-10-29T00:00:00Z", "abc1234", 0,
                       "ci", "host", sys.version.split()[0], "d" * 64)
        doc = json.loads(report.to_json(meta, self.attempts(), []))
        self.assertEqual(doc["run"]["run_id"], "r1")
        self.assertEqual(doc["counts"]["ok"], 1)
        summary = report.step_summary(meta, self.attempts(), [], "sha")
        self.assertIn("govd run r1", summary)
        self.assertIn("| mismatch | 1 |", summary)


class ExecutorTests(TempDirTest):

    def test_resolve_python_token(self):
        self.assertEqual(executor.resolve_argv("{python} -c pass"),
                         [sys.executable, "-c", "pass"])

    def test_resolve_bash_is_pinned_to_verified_path(self):
        args = executor.resolve_argv("bash x.sh --flag", bash_path=r"C:\Git\bash.exe")
        self.assertEqual(args[0], r"C:\Git\bash.exe")
        self.assertEqual(args[1:], ["x.sh", "--flag"])

    def test_resolve_rejects_empty_and_missing_bash(self):
        with self.assertRaises(LookupError):
            executor.resolve_argv("bash x.sh")
        with self.assertRaises(ValueError):
            executor.resolve_argv("   ")

    def test_fingerprint_is_16_hex(self):
        fp = executor.env_fingerprint()
        self.assertEqual(len(fp), 16)
        int(fp, 16)

    def test_run_ok(self):
        log = self.tmp / "ok.log"
        att = executor.run_attempt(make_task(), str(log), 60)
        self.assertIs(att.verdict, Verdict.OK, att.reason)
        self.assertEqual(att.rc, 0)

    def test_red_against_expect_one(self):
        task = make_task(expect=1)
        att = executor.run_attempt(task, str(self.tmp / "m.log"), 60)
        self.assertIs(att.verdict, Verdict.MISMATCH)
        self.assertEqual(att.rc, 0)
        self.assertEqual(att.reason, "rc=0!=1")

    def test_hard_budget(self):
        task = make_task(cmd='{python} -c "import time; time.sleep(30)"')
        att = executor.run_attempt(task, str(self.tmp / "t.log"), 1)
        self.assertEqual(att.verdict, Verdict.TIMEOUT)
        self.assertIsNone(att.rc)
        self.assertTrue(att.timed_out)
        self.assertLess(att.duration_s, 20)

    def test_missing_launcher(self):
        task = make_task(cmd="ghostcmd-xyz --help")
        att = executor.run_attempt(task, str(self.tmp / "l.log"), 5)
        self.assertEqual(att.verdict, Verdict.LAUNCH)
        self.assertIsNone(att.rc)

    def test_missing_log_returns_empty(self):
        self.assertEqual(executor.read_log(self.tmp / "nope.log"), "")


class CliTests(TempDirTest):

    def test_list_pr_profile(self):
        buf = io.StringIO()
        with redirect_stdout(buf):
            rc = cli.main(["list", "--profile", "pr"])
        out = buf.getvalue()
        self.assertEqual(rc, 0)
        self.assertIn(PR_SUM_LINE, out)

    def test_list_rejects_role_profile_pair(self):
        buf = io.StringIO()
        with redirect_stdout(buf):
            rc = cli.main(["list", "--profile", "release", "--role", "ci"])
        self.assertEqual(rc, 2)
        self.assertIn("UNDECIDABLE", buf.getvalue())

    def test_module_entrypoint(self):
        proc = subprocess.run([sys.executable, "-m", "scripts.govd", "list",
                               "--profile", "pr"], cwd=str(ROOT), capture_output=True,
                              text=True, encoding="utf-8", errors="replace", timeout=120)
        self.assertEqual(proc.returncode, 0, proc.stderr[-2000:])
        self.assertIn(PR_SUM_LINE, proc.stdout)


class SelectionTests(unittest.TestCase):

    def test_task_profile_restriction(self):
        task = make_task(profiles=("release",))
        self.assertFalse(task.selected_by("pr", True, True))
        self.assertTrue(task.selected_by("release", True, True))

    def test_completed_reads_attempt_events_only(self):
        import tempfile as tf
        base = ROOT / "tmp"
        run = Path(tf.mkdtemp(prefix="govd-test-", dir=str(base)))
        try:
            j = store.Journal(run, "r9")
            j.append("run_start", {})
            j.attempt(Attempt("T-1", 1, Verdict.OK, 0, 0.1, ""))
            self.assertEqual(cli._completed(j.events), {"T-1"})
            self.assertEqual(cli._completed(run / "missing.jsonl"), set())
        finally:
            for f in sorted(run.rglob("*"), key=lambda x: len(str(x)), reverse=True):
                if f.is_file():
                    f.unlink()
                elif not any(f.iterdir()):
                    f.rmdir()
            run.rmdir()

class ReuseTests(TempDirTest):
    """--reuse-ok keys on (manifest digest, task id, cmd digest, env fingerprint)."""

    def write_report(self, run_id, digest, env, attempts):
        run = self.tmp / "tmp" / "govd" / "runs" / run_id
        run.mkdir(parents=True)
        (run / "report.json").write_text(json.dumps({
            "run": {"manifest_digest": digest, "env_fingerprint": env},
            "attempts": attempts}), encoding="utf-8")
        return run

    def test_cmd_digest_tracks_the_command_not_the_id(self):
        before = make_task(id="T-1", cmd="{python} scripts/x.py")
        after = make_task(id="T-1", cmd="{python} scripts/x.py --new-predicate")
        self.assertNotEqual(before.cmd_digest(), after.cmd_digest())

    def test_reuse_requires_matching_digest_and_env(self):
        task = make_task(id="T-1")
        self.write_report("r1", "d" * 64, "env-a",
                          [{"task_id": "T-1", "verdict": "ok",
                            "cmd_digest": task.cmd_digest()}])
        self.assertEqual(store.reusable_ok_runs(self.tmp, "d" * 64, "env-a"),
                         {"T-1": ("r1", task.cmd_digest())})
        self.assertEqual(store.reusable_ok_runs(self.tmp, "e" * 64, "env-a"), {})
        self.assertEqual(store.reusable_ok_runs(self.tmp, "d" * 64, "env-b"), {})
        self.assertEqual(store.reusable_ok_runs(self.tmp, "d" * 64, "env-a",
                                                exclude_run="r1"), {})

    def test_reuse_ignores_reused_sources_and_unreadable_reports(self):
        task = make_task(id="T-1")
        self.write_report("r1", "d" * 64, "env-a", [
            {"task_id": "T-1", "verdict": "ok",
             "cmd_digest": task.cmd_digest(), "reused": True},
            {"task_id": "T-2", "verdict": "ok"},
            {"task_id": "T-3", "verdict": "mismatch", "cmd_digest": "f" * 64},
        ])
        self.assertEqual(store.reusable_ok_runs(self.tmp, "d" * 64, "env-a"), {})
        broken = self.write_report("r2", "d" * 64, "env-a", [])
        (broken / "report.json").write_text("{not json", encoding="utf-8")
        self.assertEqual(store.reusable_ok_runs(self.tmp, "d" * 64, "env-a"), {})

    def test_release_profile_refuses_reuse(self):
        self.assertIn("release", cli._reuse_refusal("release", True))
        self.assertEqual(cli._reuse_refusal("pr", True), "")
        self.assertEqual(cli._reuse_refusal("release", False), "")

    def test_report_marks_reused_separately(self):
        att = Attempt("T-1", 0, Verdict.OK, 0, 0.0, "reused-ok from r1",
                      cmd_digest="a" * 64, reused=True, reused_from="r1")
        self.assertIn("ok=1", report.sum_line([att], [], 1))
        self.assertIn("reused=1(not executed)", report.sum_line([att], [], 1))
        self.assertIn("reused", report.counts([att], []))
        xml = report.to_junit([att], [])
        self.assertIn('skipped message="reused-ok from r1"', xml)
        self.assertEqual(ET.fromstring(xml).get("skipped"), "1")


class ReportCliTests(TempDirTest):
    """`govd report --format` must really surface the artefacts it advertises."""

    def make_run(self, rid="r1"):
        run = self.tmp / "tmp" / "govd" / "runs" / rid
        store.Journal(self.tmp, rid).append("run_start", {"run_id": rid})   # run/ + logs/ + events.jsonl
        (run / "report.json").write_text(json.dumps(
            {"run": {"run_id": rid}, "attempts": [], "skipped": [], "counts": {}}),
            encoding="utf-8")
        (run / "junit.xml").write_text("<testsuite/>", encoding="utf-8")
        (run / "summary.md").write_text("summary-for-" + rid + chr(10), encoding="utf-8")
        return run

    def run_report(self, argv, fmt="text"):
        args = cli.build_parser().parse_args(argv + ["--format", fmt])
        buf = io.StringIO()
        with redirect_stdout(buf):
            rc = cli.cmd_report(args, root=self.tmp)
        return rc, buf.getvalue()

    def test_report_formats_pick_their_own_artefact(self):
        run = self.make_run("r1")
        rc, out = self.run_report(["report", "r1"], "text")
        self.assertEqual(rc, 0)
        self.assertIn("summary-for-r1", out)
        rc, out = self.run_report(["report", "r1"], "json")
        self.assertEqual(rc, 0)
        self.assertEqual(json.loads(out)["run"]["run_id"], "r1")
        rc, out = self.run_report(["report", "r1"], "junit")
        self.assertEqual(rc, 0)
        self.assertIn("<testsuite/>", out)
        rc, out = self.run_report(["report", "--run-id", "r1"], "all")
        self.assertEqual(rc, 0)
        self.assertIn("summary-for-r1", out)
        self.assertIn("<testsuite/>", out)

    def test_report_refuses_missing_journal_and_missing_artefact(self):
        self.make_run("r1")
        rc, out = self.run_report(["report", "nope"], "text")
        self.assertEqual(rc, 2)
        self.assertIn("UNDECIDABLE", out)
        (self.tmp / "tmp" / "govd" / "runs" / "r1" / "report.json").unlink()
        rc, out = self.run_report(["report", "r1"], "json")
        self.assertEqual(rc, 2)
        self.assertIn("missing artefact", out)

    def test_report_subparser_rejects_unknown_format(self):
        buf, err = io.StringIO(), io.StringIO()
        with self.assertRaises(SystemExit) as cm, redirect_stdout(buf), redirect_stderr(err):
            cli.build_parser().parse_args(["report", "r1", "--format", "yaml"])
        self.assertEqual(cm.exception.code, 2)
        self.assertIn("invalid choice", err.getvalue())


class ShardTests(unittest.TestCase):
    """--shard k/n: deterministic partitioning (W3a: the needs-refusal is gone
    with the deleted field)."""

    def tasks(self, n):
        return [make_task(id="T-%d" % (i + 1)) for i in range(n)]

    def test_parse_shard_accepts_only_valid_k_over_n(self):
        self.assertIsNone(planner.parse_shard(""))
        self.assertEqual(planner.parse_shard("2/4"), (2, 4))
        for bad in ("5/4", "0/4", "abc", "2/0", "1"):
            with self.assertRaises(planner.PlanError, msg=bad):
                planner.parse_shard(bad)

    def test_shards_partition_without_overlap_and_cover_everything(self):
        tasks = self.tasks(10)
        parts = planner.shards(tasks, 3)
        self.assertEqual([len(p) for p in parts], [4, 3, 3])
        ids = [t.id for p in parts for t in p]
        self.assertEqual(sorted(ids), sorted(t.id for t in tasks))
        self.assertEqual(len(set(ids)), len(ids))

    def test_apply_shard_reports_an_empty_shard_instead_of_hiding_it(self):
        selected, note = planner.apply_shard(self.tasks(2), "3/5")
        self.assertEqual(selected, [])
        self.assertEqual(note, "3/5")
        whole, noteshard = planner.apply_shard(self.tasks(2), "")
        self.assertEqual(len(whole), 2)
        self.assertEqual(noteshard, "")

    def test_shard_flag_is_parsed_by_cli(self):
        args = cli.build_parser().parse_args(
            ["list", "--profile", "pr", "--shard", "1/4"])
        self.assertEqual(args.shard, "1/4")


class ResumeLedgerTests(TempDirTest):
    """A resumed run must carry the prior verdicts, not just the prior ids."""

    def test_prior_verdicts_reads_verdict_not_just_id(self):
        journal = store.Journal(self.tmp, "r9")
        journal.attempt(Attempt("T-1", 1, Verdict.OK, 0, 0.1, "rc=0"))
        journal.attempt(Attempt("T-2", 1, Verdict.MISMATCH, 1, 0.1, "rc=1!=0"))
        self.assertEqual(cli._prior_verdicts(journal.events),
                         {"T-1": "ok", "T-2": "mismatch"})
        self.assertEqual(cli._prior_verdicts(self.tmp / "missing.jsonl"), {})

    def test_resume_carried_verdicts_keep_the_run_red(self):
        journal = store.Journal(self.tmp, "r10")
        journal.attempt(Attempt("T-1", 1, Verdict.MISMATCH, 1, 0.1, "rc=1!=0"))
        carried = Attempt("T-1", 0, Verdict(cli._prior_verdicts(journal.events)["T-1"]),
                         None, 0.0, "resumed from journal")
        self.assertEqual(report.exit_code([carried], [], 1), 1)

    def test_resume_subparser_defers_profile_to_the_journal(self):
        args = cli.build_parser().parse_args(["resume", "r1"])
        self.assertEqual(args.cmd, "resume")
        self.assertEqual(args.resume_id, "r1")
        self.assertEqual(args.profile, "")   # "" = read it back from report.json


class TaskFamilySelectionTests(unittest.TestCase):
    """Which lane sees which task family (ADR-228 §3.2)."""

    def ids(self, profile):
        tasks, _policy = cli.load_all(profile)
        return {t.id for t in tasks if t.source != "gate"}

    def test_pr_lane_sees_no_task_families(self):
        pr_ids = self.ids("pr")
        self.assertEqual(pr_ids, set(), "pr must stay gate-only (no task families)")

    def test_nightly_gets_external_rows_only(self):
        nightly = self.ids("nightly")
        self.assertTrue(nightly, "E-01..E-03 must be scheduled by nightly")
        self.assertTrue(all(i.startswith("E-") for i in nightly), sorted(nightly))
        self.assertFalse(any(i.startswith("R-") for i in nightly),
                         "rust rows stay release-only (they shell out to cargo)")

    def test_release_gets_every_family(self):
        release = self.ids("release")
        self.assertTrue(any(i.startswith("R-") for i in release), sorted(release))
        self.assertTrue(any(i.startswith("E-") for i in release), sorted(release))


class CancellationTests(TempDirTest):
    """Spec §3.4: Ctrl-C cancels honestly, and the journal stays resumable.

    Three claims, none of which the unit-level tests covered: the run must exit 2
    (never "all green"), finished attempts must already be on disk (not buffered
    until the end), and `--resume` of that same run must carry the earlier verdict
    and execute only what never ran.
    """

    def setUp(self):
        super().setUp()
        self.tasks = (make_task(id="T-1"), make_task(id="T-2"))
        self.policy = policy.load(str(POLICY))

    def run_args(self, extra=()):
        return cli.build_parser().parse_args(["run", "--profile", "local", *extra])

    def events(self, rid):
        path = self.tmp / "tmp" / "govd" / "runs" / rid / "events.jsonl"
        return [json.loads(ln) for ln in path.read_text(encoding="utf-8").splitlines()]

    def _interrupt_one_of_two(self):
        """Run T-1 to completion, interrupt on T-2; return the run id."""
        ok = Attempt("T-1", 1, Verdict.OK, 0, 0.05, "rc=0")
        with mock.patch.object(cli, "ROOT", self.tmp), \
             mock.patch.object(cli, "load_all", lambda profile="": (self.tasks, self.policy)), \
             mock.patch.object(policy, "snapshot", lambda root: set()), \
             mock.patch.object(cli, "_execute_one",
                               side_effect=[ok, KeyboardInterrupt()]):
            buf = io.StringIO()
            with redirect_stdout(buf):
                rc = cli.cmd_run(self.run_args())
        return rc, buf.getvalue()

    def _cancelled_run(self):
        """Interrupt a two-task run once; return (run_id, rc, stdout).

        A helper rather than ``test_a()`` calling ``test_b()``: unittest warns on
        non-None returns from a test, and shared fixtures must not depend on test
        discovery order.
        """
        rc, out = self._interrupt_one_of_two()
        return store.read_latest(self.tmp), rc, out

    def test_interrupt_keeps_journal_and_exits_undecidable(self):
        rid, rc, out = self._cancelled_run()
        self.assertEqual(rc, 2, out)
        self.assertIn("CANCELLED", out)
        kinds = [e["kind"] for e in self.events(rid)]
        self.assertIn("cancelled", kinds)
        # run_end still lands so the ledger is closed, but the cancelled event is
        # what proves which gates genuinely ran.
        self.assertIn("run_end", kinds)
        cancelled = [e for e in self.events(rid) if e["kind"] == "cancelled"][0]
        self.assertEqual(cancelled["payload"]["done"], ["T-1"])
        report = json.loads((self.tmp / "tmp" / "govd" / "runs" / rid / "report.json")
                            .read_text(encoding="utf-8"))
        self.assertEqual([a["task_id"] for a in report["attempts"]], ["T-1"])

    def test_resume_of_a_cancelled_run_only_fills_the_gap(self):
        rid, _rc, _out = self._cancelled_run()
        ok2 = Attempt("T-2", 1, Verdict.OK, 0, 0.05, "rc=0")
        with mock.patch.object(cli, "ROOT", self.tmp), \
             mock.patch.object(cli, "load_all", lambda profile="": (self.tasks, self.policy)), \
             mock.patch.object(policy, "snapshot", lambda root: set()), \
             mock.patch.object(cli, "_execute_one", return_value=ok2):
            buf = io.StringIO()
            with redirect_stdout(buf):
                rc = cli.cmd_run(self.run_args(["--resume", rid]))
        out = buf.getvalue()
        self.assertEqual(rc, 0, out)
        self.assertIn("T-1 ok (resumed, not re-run)", out)
        # One attempt event for T-1 in the first run, one for T-2 in the second:
        # the resume must not re-execute the finished gate.
        self.assertEqual(len([e for e in self.events(rid)
                              if e["kind"] == "attempt"]), 2)


class ReportSurfaceTests(TempDirTest):
    """`run --report X` must guarantee the artefact, not merely accept the flag.

    The CI lane is wired as `run --profile pr --jobs 4 --report junit`. That flag
    used to be parsed and ignored -- a decorative surface. It is now a
    post-condition: the requested artefact must exist and be non-empty, or the run
    exits 2 instead of claiming to have delivered a report it did not.
    """

    def test_requested_artefact_is_surfaced_with_its_size(self):
        run = self.tmp / "r1"
        run.mkdir()
        (run / "junit.xml").write_text("<testsuites/>", encoding="utf-8")
        surfaced, missing = cli.report_surface(run, "junit")
        self.assertEqual(missing, [])
        self.assertEqual(len(surfaced), 1)
        self.assertIn("junit.xml", surfaced[0])
        self.assertIn("bytes", surfaced[0])

    def test_missing_and_empty_are_both_undelivered(self):
        run = self.tmp / "r2"
        run.mkdir()
        (run / "junit.xml").write_text("", encoding="utf-8")   # empty != delivered
        surfaced, missing = cli.report_surface(run, "all")
        self.assertEqual(surfaced, [])
        self.assertEqual(sorted(missing), ["junit.xml", "report.json", "summary.md"])

    def test_run_prints_the_surface_it_promised(self):
        ok = Attempt("T-1", 1, Verdict.OK, 0, 0.01, "rc=0")
        tasks, pol = (make_task(id="T-1"),), policy.load(str(POLICY))
        with mock.patch.object(cli, "ROOT", self.tmp), \
             mock.patch.object(cli, "load_all", lambda profile="": (tasks, pol)), \
             mock.patch.object(policy, "snapshot", lambda root: set()), \
             mock.patch.object(cli, "_execute_one", return_value=ok):
            buf = io.StringIO()
            with redirect_stdout(buf):
                rc = cli.cmd_run(cli.build_parser().parse_args(
                    ["run", "--profile", "local", "--report", "junit"]))
        out = buf.getvalue()
        self.assertEqual(rc, 0, out)
        self.assertIn("REPORT junit.xml=", out)
        self.assertNotIn("summary.md=", out)   # junit was the only promise




class RetrySemanticsTests(TempDirTest):
    """Spec 3.4 / default decision 8.4: which verdicts may be retried, and how far.

    `policy.retry_budget` was already unit-tested, but the loop that *applies* the
    budget (`_execute_one`) had no test: the invariant "a red verdict is never
    retried, an environment failure is retried exactly once" lived only in reading
    the code. These cases count executor calls, which is the only observable that
    distinguishes "retried" from "reported".
    """

    def setUp(self):
        super().setUp()
        self.policy = policy.load(str(POLICY))
        self.calls = []

    def execute_with(self, verdicts):
        """Drive _execute_one with a stubbed executor returning these verdicts."""
        def fake_run_attempt(task, log_path, timeout_s, bash_path):
            self.calls.append(task.id)
            verdict = verdicts[min(len(self.calls) - 1, len(verdicts) - 1)]
            rc = verdict.rc if verdict is not Verdict.ENV else 2
            return Attempt(task.id, 1, verdict, rc, 0.01, "stub")

        with mock.patch.object(cli, "run_attempt", side_effect=fake_run_attempt):
            attempt = cli._execute_one(make_task(id="T-1"), self.policy,
                                       "bash", self.tmp, 1)
        return attempt

    def test_verdict_vocabulary_matches_the_spec(self):
        # 3.4: only env/timeout/launch may retry; a mismatch and a disk-shortfall
        # unknown must not, or a red gate gets re-rolled until it looks green.
        self.assertEqual([v for v in Verdict if v.retryable],
                         [Verdict.ENV, Verdict.TIMEOUT, Verdict.LAUNCH])
        self.assertFalse(Verdict.MISMATCH.retryable)
        self.assertFalse(Verdict.UNKNOWN.retryable)

    def test_mismatch_is_never_retried(self):
        attempt = self.execute_with([Verdict.MISMATCH])
        self.assertEqual(len(self.calls), 1, "a red verdict must not re-run")
        self.assertIs(attempt.verdict, Verdict.MISMATCH)
        self.assertEqual(attempt.n, 1)

    def test_env_failure_is_retried_exactly_once(self):
        attempt = self.execute_with([Verdict.ENV, Verdict.OK])
        self.assertEqual(len(self.calls), 2)
        self.assertIs(attempt.verdict, Verdict.OK)
        self.assertEqual(attempt.n, 2, "the second attempt must be recorded as n=2")

    def test_env_failure_exhausting_the_budget_stays_env(self):
        attempt = self.execute_with([Verdict.ENV, Verdict.ENV])
        self.assertEqual(len(self.calls), 2, "budget is one retry, not two")
        self.assertIs(attempt.verdict, Verdict.ENV)
        self.assertEqual(attempt.rc, 2)

    def test_policy_refusal_never_reaches_the_executor(self):
        """An executable outside the whitelist is decided before any subprocess."""
        task = make_task(id="T-9", cmd="curl https://example.invalid/x")
        with mock.patch.object(cli, "run_attempt",
                               side_effect=AssertionError("must not run")):
            attempt = cli._execute_one(task, self.policy, "bash", self.tmp, 1)
        self.assertIs(attempt.verdict, Verdict.LAUNCH)
        self.assertEqual(attempt.reason, "policy")


AUDIT_FIELDS = ("run_id", "profile", "started_at", "head", "dirty", "actor",
                "host", "python", "manifest_digest", "env_fingerprint", "role")


class AuditFieldTests(TempDirTest):
    """Spec 3.5: the authoritative journal must carry provenance itself.

    The audit fields used to exist only in report.json -- the artefact that is
    *derived* from the journal. If every derived file were deleted, events.jsonl
    could not answer "who ran which HEAD under which role with which digest",
    which is precisely what an append-only authority is supposed to remember.
    """

    def test_run_start_event_carries_the_full_audit_field_set(self):
        tasks, pol = (make_task(id="T-1"),), policy.load(str(POLICY))
        ok = Attempt("T-1", 1, Verdict.OK, 0, 0.01, "rc=0")
        with mock.patch.object(cli, "ROOT", self.tmp), \
             mock.patch.object(cli, "load_all", lambda profile="": (tasks, pol)), \
             mock.patch.object(policy, "snapshot", lambda root: set()), \
             mock.patch.object(cli, "_execute_one", return_value=ok):
            buf = io.StringIO()
            with redirect_stdout(buf):
                rc = cli.cmd_run(cli.build_parser().parse_args(["run", "--profile", "local"]))
        self.assertEqual(rc, 0, buf.getvalue())

        rid = store.read_latest(self.tmp)
        run = self.tmp / "tmp" / "govd" / "runs" / rid
        events = [json.loads(line) for line in
                  (run / "events.jsonl").read_text(encoding="utf-8").splitlines()]
        start = [e for e in events if e["kind"] == "run_start"][0]["payload"]
        self.assertEqual([f for f in AUDIT_FIELDS if f not in start], [], sorted(start))
        self.assertEqual(start["manifest_digest"],
                         json.loads((run / "report.json").read_text(
                             encoding="utf-8"))["run"]["manifest_digest"])
        # selection is recorded too, so a later reader can tell what was planned
        self.assertEqual(start["selected"], 1)



class DependencyFreedomTests(unittest.TestCase):
    """Spec default decision 8.1 / ADR-228 §6: stdlib-only is a hard constraint.

    WHY a test rather than trust the census: `audit_python_surface.py` reports
    repo-wide third-party importers, but a gate that reports a number is not a
    fence that fails. The pinned CI interpreter has no site-packages, so a single
    `import yaml` inside govd would pass locally on a dev box and crash the lane
    that runs the scheduler -- the exact failure mode G-121 exists to prevent.
    """

    PACKAGE = Path(__file__).resolve().parents[1]        # scripts/govd
    SCRIPTS = PACKAGE.parent                             # scripts/

    def is_local(self, root):
        """A module is local if it resolves inside this repo.

        Sibling resolution matters: `scripts/govd/__main__.py` imports `gate_rc`,
        which lives one level up and only becomes importable because __main__.py
        injects scripts/ into sys.path (Spec 3.1). Treating "same directory" as the
        whole of local is the exact bug the census tool shipped with first.
        """
        if root in {"scripts", "govd", self.PACKAGE.name}:
            return True
        return (self.SCRIPTS / (root + ".py")).is_file() or (self.SCRIPTS / root).is_dir()

    def module_roots(self):
        """(file, module root) for every non-relative import in the package."""
        found = []
        for path in sorted(self.PACKAGE.rglob("*.py")):
            tree = ast.parse(path.read_text(encoding="utf-8"), filename=str(path))
            for node in ast.walk(tree):
                if isinstance(node, ast.Import):
                    for alias in node.names:
                        found.append((path, alias.name.split(".")[0]))
                elif isinstance(node, ast.ImportFrom):
                    if node.level:                        # relative import: local
                        continue
                    if node.module:
                        found.append((path, node.module.split(".")[0]))
        return found

    def test_package_imports_only_stdlib_and_itself(self):
        stdlib = set(sys.stdlib_module_names) | {"__future__"}
        offenders = [(p.name, root) for p, root in self.module_roots()
                     if root not in stdlib and not self.is_local(root)]
        self.assertEqual(offenders, [], "govd must stay stdlib-only")

    NETWORK_ROOTS = {"urllib", "urllib3", "requests", "http", "ftplib", "smtplib",
                     "telnetlib", "xmlrpc", "socketserver"}

    def test_no_network_module_is_imported(self):
        """The scheduler runs local commands; it never reaches the network.

        The first draft of this case scanned the source for text needles and
        matched its own list of needles -- a textbook self-reference. Detection is
        by import root now, which cannot be tripped by the test's own prose.
        """
        offenders = []
        for path in sorted(self.PACKAGE.rglob("*.py")):
            tree = ast.parse(path.read_text(encoding="utf-8"), filename=str(path))
            for node in ast.walk(tree):
                names = set()
                if isinstance(node, ast.Import):
                    names = {alias.name.split(".")[0] for alias in node.names}
                elif isinstance(node, ast.ImportFrom) and node.module:
                    names = {node.module.split(".")[0]}
                hit = names & self.NETWORK_ROOTS
                if hit:
                    offenders.append((path.name, sorted(hit)))
        self.assertEqual(offenders, [])

    def test_socket_is_used_only_to_record_the_hostname(self):
        """Spec 3.5 wants `host` in the audit fields; that must not slide into sockets."""
        offenders = []
        for path in sorted(self.PACKAGE.rglob("*.py")):
            tree = ast.parse(path.read_text(encoding="utf-8"), filename=str(path))
            for node in ast.walk(tree):
                if (isinstance(node, ast.Attribute) and isinstance(node.value, ast.Name)
                        and node.value.id == "socket" and node.attr != "gethostname"):
                    offenders.append((path.name, "socket." + node.attr))
        self.assertEqual(offenders, [])


class MutatingGuardTests(TempDirTest):
    """Spec 3.5 at the CLI seam: the mutating gate must both refuse and allow-run.

    The policy-layer selection and the snapshot helpers were tested, but nothing
    proved cmd_run's own behaviour in either direction -- and it turned out the
    flag check could never fire: planner.plan() drops mutating rows first, so the
    "refusal" had become a silent skip. These cases pin the loud version plus the
    two directions a guard usually gets wrong (runs when allowed, still fails when
    the tree changed outside the whitelisted prefixes).
    """

    def setUp(self):
        super().setUp()
        self.ok = Attempt("M-1", 1, Verdict.OK, 0, 0.01, "rc=0")
        self.pol = policy.load(str(POLICY))

    def drive(self, tasks, snapshots, flags, profile="release"):
        """cmd_run over `tasks` with stubs; return (rc, stdout, executed ids)."""
        calls = []

        def execute(task, _policy, bash_path, logs, n):
            calls.append(task.id)
            return self.ok

        args = cli.build_parser().parse_args(["run", "--profile", profile] + flags)
        with mock.patch.object(cli, "ROOT", self.tmp), \
             mock.patch.object(cli, "load_all", lambda name="": (tasks, self.pol)), \
             mock.patch.object(policy, "snapshot", side_effect=snapshots), \
             mock.patch.object(cli, "_execute_one", side_effect=execute):
            buf = io.StringIO()
            with redirect_stdout(buf):
                rc = cli.cmd_run(args)
        return rc, buf.getvalue(), calls

    def test_mutating_without_flag_refuses_before_any_execution(self):
        rc, out, calls = self.drive((make_task(id="M-1", mutating=True),), [set()], [])
        self.assertEqual(rc, 2)
        self.assertIn("M-1 need --allow-mutating", out)
        self.assertEqual(calls, [], "the guard must fire before the executor")

    def test_mutating_on_dirty_tree_refuses_even_with_the_flag(self):
        tasks = (make_task(id="M-1", mutating=True),)
        rc, out, calls = self.drive(tasks, [{"M Cargo.lock"}], ["--allow-mutating"])
        self.assertEqual(rc, 2)
        self.assertIn("dirty tree", out)
        self.assertEqual(calls, [])

    def test_mutating_with_flag_on_clean_tree_runs(self):
        tasks = (make_task(id="M-1", mutating=True),)
        rc, out, calls = self.drive(tasks, [set(), set()], ["--allow-mutating"])
        self.assertEqual(rc, 0, out)
        self.assertEqual(calls, ["M-1"], "the allowed path must actually execute")

    def test_change_outside_the_prefixes_overrides_a_green_ledger(self):
        """tmp/ and target/ are whitelisted; anything else the task touched is not."""
        tasks = (make_task(id="M-1", mutating=True),)
        rc, out, calls = self.drive(tasks, [set(), {"scripts/sneaky.py"}], ["--allow-mutating"])
        self.assertEqual(calls, ["M-1"], "the task did run")
        self.assertIn("POLICY-VIOLATION scripts/sneaky.py", out)
        self.assertEqual(rc, 2, "a violated guard cannot be reported as a pass")

    def test_row_not_selected_by_this_profile_does_not_force_a_refusal(self):
        """A mutating row scoped to release must not block the pr lane."""
        tasks = (make_task(id="M-1", mutating=True, profiles=("release",)),)
        rc, out, calls = self.drive(tasks, [set(), set()], [], profile="pr")
        self.assertEqual(rc, 0, out)
        self.assertNotIn("UNDECIDABLE", out)
        self.assertEqual(calls, [])

class JobsAndDiskSamplingTests(TempDirTest):
    """ADR-234 S6: `profile.jobs` must have a consumer, and the disk budget must
    be read where it is applied.

    Two defects, both invisible to any single-gate test:

    * `policy.toml` declared pr=4 / nightly=2 / release=1 / local=1, but the run
      loop only ever looked at `args.jobs` (default 0) -- so every lane was
      serial and the declared numbers were a decorative surface. A flag that is
      parsed and ignored never goes red on its own, hence these cases drive
      `cmd_run` and observe the executor that actually got constructed.
    * the free-disk reading was taken once, before the loop. Serially that is
      indistinguishable from sampling per gate; concurrently, later gates judge
      against a stale snapshot, which turns UNKNOWN ("this gate genuinely cannot
      be decided here") into "we did not look in time". The discriminator below
      feeds two different readings and requires the second gate to see the
      second number.
    """

    def setUp(self):
        super().setUp()
        self.pol = policy.load(str(POLICY))

    def _attempt(self, task):
        return Attempt(task.id, 1, Verdict.OK, 0, 0.01, "rc=0")

    def drive(self, tasks, flags, profile, disk_free_gib=None, pool_spy=None,
              probe=None):
        """Run `cmd_run` over stubbed execution; return (rc, stdout, executed ids).

        `probe` overrides the host-resource probe (cores / mem / disk) that
        `resolve_jobs` uses to press `profile.jobs` DOWN. Defaults to a
        generous fixture so that the "profile N lands on pool N" assertions
        are host-independent.
        """
        calls = []

        def execute(task, _policy, bash_path, logs, n):
            calls.append(task.id)
            return self._attempt(task)

        args = cli.build_parser().parse_args(["run", "--profile", profile] + flags)
        # 默认探测值：宽裕，让 profile 声明值不受压制。
        # 真实 derive_jobs 会在磁盘 < 30GiB 时压 ceiling=2；单元测试不依赖真实主机。
        default_probe = policy.Resources(cores=16, mem_gb=32.0,
                                          disk_free_gb=500.0)
        patches = [
            mock.patch.object(cli, "ROOT", self.tmp),
            mock.patch.object(cli, "load_all", lambda name="": (tasks, self.pol)),
            mock.patch.object(policy, "snapshot", side_effect=[set(), set()]),
            mock.patch.object(cli, "_execute_one", side_effect=execute),
            mock.patch.object(policy, "probe_resources",
                              return_value=(probe if probe is not None
                                            else default_probe)),
        ]
        if disk_free_gib is not None:
            readings = iter([g * 1024 ** 3 for g in disk_free_gib])
            counter = {"n": 0}

            def fake_usage(_path):
                counter["n"] += 1
                return SimpleNamespace(free=next(readings))

            patches.append(mock.patch.object(cli.shutil, "disk_usage",
                                             side_effect=fake_usage))
            self.disk_calls = counter
        if pool_spy is not None:
            patches.append(mock.patch.object(cli, "ThreadPoolExecutor",
                                             lambda *a, **kw: pool_spy(a, kw)))
        with ExitStack() as stack:
            for p in patches:
                stack.enter_context(p)
            buf = io.StringIO()
            with redirect_stdout(buf):
                rc = cli.cmd_run(args)
        return rc, buf.getvalue(), calls

    # -- judgement 1: which worker count does the pool actually get? -----------

    def recorded_pools(self):
        seen = []

        def spy(args, kwargs):
            workers = kwargs.get("max_workers", args[0] if args else None)
            seen.append(workers)
            return _RealPool(workers)

        self.pools = seen
        return spy

    def test_unspecified_jobs_falls_back_to_the_profile_number(self):
        """`--jobs` absent (0 = "unspecified") must land on profile.jobs, not on serial."""
        tasks = tuple(make_task(id="J-%d" % i) for i in range(3))
        rc, out, calls = self.drive(tasks, [], "pr", pool_spy=self.recorded_pools())
        self.assertEqual(rc, 0, out)
        self.assertEqual(sorted(calls), sorted(t.id for t in tasks), out)
        self.assertEqual(self.pools, [self.pol.profiles["pr"].jobs],
                         "profile pr declares jobs=4; the pool must be sized by it")

    def test_explicit_jobs_wins_over_the_profile(self):
        tasks = tuple(make_task(id="J-%d" % i) for i in range(3))
        rc, _out, _calls = self.drive(tasks, ["--jobs", "2"], "pr",
                                      pool_spy=self.recorded_pools())
        self.assertEqual(rc, 0, _out)
        self.assertEqual(self.pools, [2], "explicit CLI must override the profile")

    def test_jobs_one_stays_serial_even_when_the_profile_is_concurrent(self):
        """The parity leg depends on this: `--jobs 1` must not quietly become pr's 4."""
        tasks = tuple(make_task(id="J-%d" % i) for i in range(3))
        rc, out, calls = self.drive(tasks, ["--jobs", "1"], "pr",
                                    pool_spy=self.recorded_pools())
        self.assertEqual(rc, 0, out)
        self.assertEqual(sorted(calls), sorted(t.id for t in tasks))
        self.assertEqual(self.pools, [], "jobs=1 must take the serial branch")

    def test_local_profile_jobs_one_is_serial(self):
        tasks = (make_task(id="J-1"),)
        rc, out, calls = self.drive(tasks, [], "local",
                                    pool_spy=self.recorded_pools())
        self.assertEqual(rc, 0, out)
        self.assertEqual(calls, ["J-1"])
        self.assertEqual(self.pools, [], "local declares jobs=1")

    # -- judgement 2: the disk budget is read per gate, not per run ------------

    def test_disk_budget_sampled_at_the_gate_that_uses_it(self):
        """Two heavies, generous then stingy: only the second may go UNKNOWN.

        Under run-level sampling both gates read the *first* number, so both
        execute and the stale-reading bug is undetectable in-process. Here the
        second gate must be UNKNOWN("disk") -- which is only possible if its own
        reading was taken.
        """
        tasks = (make_task(id="H-1", kind="heavy", disk_gb=20.0),
                 make_task(id="H-2", kind="heavy", disk_gb=20.0))
        rc, out, calls = self.drive(tasks, [], "release", disk_free_gib=[100.0, 10.0])
        self.assertEqual(calls, ["H-1"], "gate 2 must not execute on a 10 GiB disk")
        self.assertIn("H-2 unknown", out)
        self.assertIn("H-1 ok", out)
        self.assertEqual(self.disk_calls["n"], 2,
                         "one reading per disk-gated gate; a single call means the "
                         "sample was taken outside the executor")
        self.assertEqual(rc, 2,
                         "unknown is undecidable, and undecidable never exits 0 "
                         "(the lane's own dialect: a gate that could not be judged "
                         "must not be reported as a pass)")


# W3a（ADR-328 T-1, 2026-11-21）：`NeedsSemanticsTests` 整类随 `needs` 字段
# 退场——它的被测语义（needs 只买排队序、不是互斥锁）正是删除该字段的实测
# 依据（ADR-315 W-T1）。被测面消失 ⇒ 测试随面退场,不留假绿;历史结论已沉档
# 在 gate_manifest.toml 头注与 ADR-315。互斥语义的现役锁 = ExclusiveSemanticsTests。


class ExclusiveSemanticsTests(TempDirTest):
    """What `exclusive` buys: real mutual exclusion, keyed by resource.

    ADR-315 W-T1. The retired `NeedsSemanticsTests` had established the measured
    fact that `needs` bought ordering only -- with jobs>1 the executor submits
    every pending task into the pool at once and never reads the dependency list
    again (that field is now deleted, ADR-328 T-1). Concurrent cargo sessions
    leave same-crate rlibs with different hashes in target/ and break linking
    (E0460/E0462/E0463/E0786); ADR-300 D4 forbids concurrent cargo during
    regression. `exclusive` is the key that carries that constraint, so these
    tests lock the *enforcement*, not the intent.

    Three legs, all needed:
    - same key + jobs=2 => intervals must NOT overlap (the enforcement);
    - same key + jobs=1 => intervals must not overlap (positive control:
      without it the overlap assertion above could be vacuous);
    - different keys + jobs=2 => intervals MUST overlap (proves the mutex
      is per-key and does not accidentally serialise the whole run).
    """

    SLEEP = '"import time;time.sleep(0.25)"'

    def drive(self, flags, tasks):
        order = []
        intervals = {}
        tick = {"n": 0}
        lock = threading.Lock()
        real_execute_one = cli._execute_one

        def spy(task, policy_arg, bash_path, logs, n):
            with lock:
                tick["n"] += 1
                start = tick["n"]
                order.append(task.id)
            attempt = real_execute_one(task, policy_arg, bash_path, logs, n)
            with lock:
                tick["n"] += 1
                intervals[task.id] = (start, tick["n"])
            return attempt

        args = cli.build_parser().parse_args(["run", "--profile", "pr"] + flags)
        with mock.patch.object(cli, "ROOT", self.tmp), \
             mock.patch.object(cli, "load_all", lambda name="": (tasks, policy.load(str(POLICY)))), \
             mock.patch.object(policy, "snapshot", side_effect=[set(), set()]), \
             mock.patch.object(cli, "_execute_one", side_effect=spy):
            buf = io.StringIO()
            with redirect_stdout(buf):
                rc = cli.cmd_run(args)
        self.assertEqual(rc, 0, buf.getvalue())
        self.assertEqual(set(intervals), {t.id for t in tasks},
                         "每道门都应真跑出 attempt")
        return intervals, order

    def test_same_exclusive_key_never_overlaps_under_jobs_two(self):
        tasks = (
            make_task(id="T-A", cmd="{python} -c " + self.SLEEP, exclusive="cargo"),
            make_task(id="T-B", cmd="{python} -c " + self.SLEEP, exclusive="cargo"),
        )
        intervals, _order = self.drive(["--jobs", "2"], tasks)
        start_a, end_a = intervals["T-A"]
        start_b, end_b = intervals["T-B"]
        self.assertTrue(
            end_a <= start_b or end_b <= start_a,
            "同 exclusive 键的两道门区间重叠（%s / %s）⇒ 互斥未生效。"
            "cargo 类门并发会让 target/ 留下同 crate 不同 hash 的 rlib，"
            "链接期 E0460/E0462/E0463/E0786。" % (intervals["T-A"], intervals["T-B"]),
        )

    def test_same_exclusive_key_serial_under_jobs_one_positive_control(self):
        tasks = (
            make_task(id="T-A", cmd="{python} -c " + self.SLEEP, exclusive="cargo"),
            make_task(id="T-B", cmd="{python} -c " + self.SLEEP, exclusive="cargo"),
        )
        intervals, _order = self.drive(["--jobs", "1"], tasks)
        start_a, end_a = intervals["T-A"]
        start_b, _end_b = intervals["T-B"]
        self.assertLess(
            end_a, start_b,
            "串行腿必须测出'A 完全结束后 B 才开始'。若这里也重叠，说明区间仪器"
            "分辨不出串行，上一条测试的互斥断言就是空转（恒真）",
        )

    def test_different_exclusive_keys_still_run_in_parallel(self):
        """The mutex must be per-key, not a global lock.

        A global lock would serialise the whole run and defeat the parallel
        scheduler -- which is the entire point of the exercise (ADR-315 D1:
        the scheduler had the capability, the manifest had no feed).
        """
        tasks = (
            make_task(id="T-A", cmd="{python} -c " + self.SLEEP, exclusive="cargo"),
            make_task(id="T-B", cmd="{python} -c " + self.SLEEP, exclusive="disk-io"),
        )
        intervals, _order = self.drive(["--jobs", "2"], tasks)
        start_a, end_a = intervals["T-A"]
        start_b, end_b = intervals["T-B"]
        self.assertLess(
            start_b, end_a,
            "不同 exclusive 键的两道门必须能并行（区间 %s / %s）。"
            "若这里也串行，说明互斥被实现成了全局锁 —— 并行调度收益归零。"
            % (intervals["T-A"], intervals["T-B"]),
        )

    def test_unconstrained_gates_are_not_serialised_by_the_mutex(self):
        """Gates without an `exclusive` key must keep running concurrently."""
        tasks = (
            make_task(id="T-A", cmd="{python} -c " + self.SLEEP),
            make_task(id="T-B", cmd="{python} -c " + self.SLEEP),
        )
        intervals, _order = self.drive(["--jobs", "2"], tasks)
        start_a, end_a = intervals["T-A"]
        start_b, _end_b = intervals["T-B"]
        self.assertLess(
            start_b, end_a,
            "无 exclusive 键的两道门必须并行（区间 %s / %s）—— "
            "资源互斥不得退化成全局串行。" % (intervals["T-A"], intervals["T-B"]),
        )


class GroupCapTests(TempDirTest):
    """What a declared group `concurrency` buys: a per-group submission cap.

    ADR-332 W-T2. The manifest has declared `group`/`concurrency` on every gate
    since ADR-315 W-T0, but cmd_run only partitioned by `exclusive` -- the cap
    was comment-promised, never enforced (声明-强制背离). These tests lock the
    enforcement, mirroring ExclusiveSemanticsTests' three-leg discipline:

    - same group + cap=1 + jobs=2 => intervals must NOT overlap (the cap binds);
    - same group + cap=2 + jobs=2 => intervals MUST overlap (cap ≥ jobs is
      a no-op -- a cap above the pool width must not cost wall time);
    - different groups + cap=1 + jobs=2 => intervals MUST overlap (the cap is
      per-group, not a global lock);
    - no group (group="") + jobs=2 => MUST overlap (undeclared ⇒ uncapped --
      the cap enforces declared values only, keeping the legacy path intact).
    """

    SLEEP = '"import time;time.sleep(0.25)"'

    def drive(self, flags, tasks):
        # Same harness shape as ExclusiveSemanticsTests.drive (interval spy).
        order = []
        intervals = {}
        tick = {"n": 0}
        lock = threading.Lock()
        real_execute_one = cli._execute_one

        def spy(task, policy_arg, bash_path, logs, n):
            with lock:
                tick["n"] += 1
                start = tick["n"]
                order.append(task.id)
            attempt = real_execute_one(task, policy_arg, bash_path, logs, n)
            with lock:
                tick["n"] += 1
                intervals[task.id] = (start, tick["n"])
            return attempt

        args = cli.build_parser().parse_args(["run", "--profile", "pr"] + flags)
        with mock.patch.object(cli, "ROOT", self.tmp), \
             mock.patch.object(cli, "load_all", lambda name="": (tasks, policy.load(str(POLICY)))), \
             mock.patch.object(policy, "snapshot", side_effect=[set(), set()]), \
             mock.patch.object(cli, "_execute_one", side_effect=spy):
            buf = io.StringIO()
            with redirect_stdout(buf):
                rc = cli.cmd_run(args)
        self.assertEqual(rc, 0, buf.getvalue())
        self.assertEqual(set(intervals), {t.id for t in tasks},
                         "每道门都应真跑出 attempt")
        return intervals, order

    def test_same_group_cap_one_never_overlaps_under_jobs_two(self):
        tasks = (
            make_task(id="T-A", cmd="{python} -c " + self.SLEEP,
                      group="doc", concurrency=1),
            make_task(id="T-B", cmd="{python} -c " + self.SLEEP,
                      group="doc", concurrency=1),
        )
        intervals, _order = self.drive(["--jobs", "2"], tasks)
        start_a, end_a = intervals["T-A"]
        start_b, _end_b = intervals["T-B"]
        self.assertTrue(
            end_a <= start_b or end_b <= start_a,
            "同组 cap=1 的两道门区间重叠（%s / %s）⇒ 组级并发上限未生效。"
            % (intervals["T-A"], intervals["T-B"]),
        )

    def test_same_group_cap_ge_jobs_stays_parallel(self):
        tasks = (
            make_task(id="T-A", cmd="{python} -c " + self.SLEEP,
                      group="doc", concurrency=8),
            make_task(id="T-B", cmd="{python} -c " + self.SLEEP,
                      group="doc", concurrency=8),
        )
        intervals, _order = self.drive(["--jobs", "2"], tasks)
        start_a, end_a = intervals["T-A"]
        start_b, _end_b = intervals["T-B"]
        self.assertLess(
            start_b, end_a,
            "cap=8 ≥ jobs=2 时组限不得收紧并行（区间 %s / %s）——"
            "高于池宽的 cap 必须是 no-op。" % (intervals["T-A"], intervals["T-B"]),
        )

    def test_different_groups_cap_one_still_parallel(self):
        tasks = (
            make_task(id="T-A", cmd="{python} -c " + self.SLEEP,
                      group="doc", concurrency=1),
            make_task(id="T-B", cmd="{python} -c " + self.SLEEP,
                      group="lint-static", concurrency=1),
        )
        intervals, _order = self.drive(["--jobs", "2"], tasks)
        start_a, end_a = intervals["T-A"]
        start_b, _end_b = intervals["T-B"]
        self.assertLess(
            start_b, end_a,
            "不同组的 cap=1 不得互串（区间 %s / %s）——"
            "组限是按组的,不是全局锁。" % (intervals["T-A"], intervals["T-B"]),
        )

    def test_undeclared_group_stays_uncapped(self):
        tasks = (
            make_task(id="T-A", cmd="{python} -c " + self.SLEEP),
            make_task(id="T-B", cmd="{python} -c " + self.SLEEP),
        )
        intervals, _order = self.drive(["--jobs", "2"], tasks)
        start_a, end_a = intervals["T-A"]
        start_b, _end_b = intervals["T-B"]
        self.assertLess(
            start_b, end_a,
            "未声明 group 的任务不得被组限约束（区间 %s / %s）——"
            "cap 只强制声明了的值,未声明组保持既有并行行为。"
            % (intervals["T-A"], intervals["T-B"]),
        )


if __name__ == "__main__":
    # F30 dialect: an uncaught crash must exit 2, never borrow the interpreter's 1
    # (which would read as "ran and judged red" to run_gate_manifest).
    scripts_dir = str(ROOT / "scripts")
    if scripts_dir not in sys.path:
        sys.path.insert(0, scripts_dir)
    import gate_rc
    sys.exit(gate_rc.run(lambda: unittest.main(verbosity=2)))
