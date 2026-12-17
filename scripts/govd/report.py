"""Report rendering: text/[SUM], JSON, JUnit XML and step summary."""
from __future__ import annotations

import dataclasses
import json
import threading
import time
from collections import Counter
from xml.sax.saxutils import escape

from .model import Verdict

FIELDS = ("ok", "mismatch", "env", "timeout", "launch", "unknown",
          "skipped", "cancelled")

SUMMARY_FIELDS = ("peak_concurrency", "total_wall_s", "serial_wall_s",
                  "parallelism_gain")


class Telemetry:
    """Run-level schedule observability: peak concurrency, wall clock, waits.

    Task 11 起等待口径分三路（都是调度器的属性，不是任何单门 attempt 的属性）：
      * queue_wait —— 任务入 ready 队列到真正发射的墙钟（含等槽位与等资源）；
      * resource_wait —— 队头最高分任务资源被占（exclusive 键 / group cap）
        的墙钟，按键聚合——保留原 snapshot 里 exclusive_wait_s / group_stats
        的键形状，消费方不因调度器换代而断；
      * cancel_cleanup —— 中断杀树的回收统计（killed/lingering/wait_s）。
    观测只增不改键：telemetry 永远不许反过来弄坏一轮 run。
    All methods are thread-safe. A caller that never feeds it still gets zeros
    from `snapshot()` -- observability must never be able to break a run.
    """

    def __init__(self, clock=time.monotonic):
        self._clock = clock
        self._lock = threading.Lock()
        self._active = 0
        self._peak = 0
        self._started = clock()
        self._ended = None
        # exclusive key -> 资源等待秒（任务 ready 但键被占的累计墙钟）
        self._exclusive = {}
        # group -> {"wait_s": f, "peak": i, "active": i}
        self._groups = {}
        self._queue_total = 0.0
        self._queue_max = 0.0
        self._cleanup = {"killed": 0, "lingering": 0, "wait_s": 0.0}
        # (seconds, label) — label 为 dag_critical_path 的 "A -> B -> C"
        self._critical = (0.0, "")

    def gate_entered(self):
        with self._lock:
            self._active += 1
            if self._active > self._peak:
                self._peak = self._active

    def gate_left(self):
        with self._lock:
            if self._active > 0:
                self._active -= 1

    def queue_wait(self, waited_s):
        """任务从入 ready 队列到发射的墙钟（调度循环在发射点喂）。"""
        with self._lock:
            self._queue_total += waited_s
            if waited_s > self._queue_max:
                self._queue_max = waited_s

    def resource_wait_tick(self, kind, key, dt):
        """队头任务因资源不可用的等待切片（调度循环每拍喂一次）。

        kind ∈ {"exclusive", "group"}；其它 kind 忽略（防御：归因失败时
        宁可丢观测，不可写坏既有键的形状）。
        """
        if dt <= 0:
            return
        with self._lock:
            if kind == "exclusive":
                self._exclusive[key] = self._exclusive.get(key, 0.0) + dt
            elif kind == "group":
                row = self._groups.setdefault(
                    key, {"wait_s": 0.0, "peak": 0, "active": 0})
                row["wait_s"] += dt

    def group_gate_entered(self, group):
        with self._lock:
            row = self._groups.setdefault(
                group, {"wait_s": 0.0, "peak": 0, "active": 0})
            row["active"] += 1
            if row["active"] > row["peak"]:
                row["peak"] = row["active"]

    def group_gate_left(self, group):
        with self._lock:
            row = self._groups.get(group)
            if row is not None and row["active"] > 0:
                row["active"] -= 1

    def cancel_cleanup(self, killed, lingering, wait_s):
        """中断杀树回收统计（kill_registered_tree 的结果原样记录）。"""
        with self._lock:
            self._cleanup = {"killed": killed, "lingering": lingering,
                             "wait_s": round(wait_s, 3)}

    def set_critical_path(self, seconds, label):
        with self._lock:
            self._critical = (seconds, label)

    def stop(self):
        with self._lock:
            if self._ended is None:
                self._ended = self._clock()

    def snapshot(self, attempts):
        with self._lock:
            end = self._ended if self._ended is not None else self._clock()
            total = round(max(end - self._started, 0.0), 3)
            peak = self._peak
            waits = {k: round(v, 3)
                     for k, v in sorted(self._exclusive.items())}
            groups = {g: {"wait_s": round(v["wait_s"], 3), "peak": v["peak"]}
                      for g, v in sorted(self._groups.items())}
            critical_s, critical_label = self._critical
            queue_total = self._queue_total
            queue_max = self._queue_max
            cleanup = dict(self._cleanup)
        serial = round(sum(a.duration_s for a in attempts), 3)
        gain = round(serial / total, 3) if total > 0 else 0.0
        return {"peak_concurrency": peak, "total_wall_s": total,
                "serial_wall_s": serial, "parallelism_gain": gain,
                "exclusive_wait_s": waits,
                "group_stats": groups,
                "critical_path_s": round(critical_s, 3),
                "critical_path_label": critical_label,
                "queue_wait_s": round(queue_total, 3),
                "queue_wait_max_s": round(queue_max, 3),
                "cancel_cleanup": cleanup}



def counts(attempts, skipped):
    c = Counter(a.verdict.value for a in attempts)
    c["skipped"] += len(skipped)
    # `reused` is a sub-count of ok, never a new verdict: the seven-state
    # vocabulary from ADR-228 §2.3 stays intact, but a gate that was not
    # executed has to be visible in the ledger instead of hiding inside ok.
    c["reused"] = sum(1 for a in attempts if a.reused)
    return c


def sum_line(attempts, skipped, total):
    c = counts(attempts, skipped)
    accounted = sum(c[f] for f in FIELDS)
    line = ("[SUM] ok=%d mismatch=%d env-fail=%d unknown=%d skip=%d -- total %d/%d"
            % (c["ok"], c["mismatch"], c["env"] + c["timeout"] + c["launch"],
               c["unknown"], c["skipped"], accounted, total))
    if c["reused"]:
        line += " reused=%d(not executed)" % c["reused"]
    if c["cancelled"]:
        line += " cancelled=%d(not started)" % c["cancelled"]
    return line


def exit_code(attempts, skipped, total):
    c = counts(attempts, skipped)
    if sum(c[f] for f in FIELDS) != total:
        return 2
    if c["mismatch"] or c["cancelled"]:
        return 1
    if c["env"] or c["timeout"] or c["launch"] or c["unknown"]:
        return 2
    return 0


def resource_wait_total(snap):
    """resource_wait_s —— exclusive + group 资源等待总墙钟秒（A-30 加性观测）。"""
    return round(
        sum(snap["exclusive_wait_s"].values())
        + sum(g["wait_s"] for g in snap["group_stats"].values()),
        3,
    )


def per_gate_pareto(attempts):
    """per_gate_pareto —— 按耗时降序的门级 Pareto 表（A-30 加性观测）。"""
    rows = sorted(
        (a for a in attempts if getattr(a, "duration_s", 0) > 0),
        key=lambda a: a.duration_s,
        reverse=True,
    )
    serial = sum(a.duration_s for a in attempts) or 1.0
    out = []
    cum = 0.0
    for a in rows:
        cum += a.duration_s
        out.append({
            "task_id": a.task_id,
            "duration_s": round(a.duration_s, 3),
            "cum_share": round(cum / serial, 3),
        })
    return out


def to_json(meta, attempts, skipped, telemetry=None):
    doc = {"run": dataclasses.asdict(meta),
           "attempts": [a.to_dict() for a in attempts],
           "skipped": [t.id for t in skipped],
           "counts": dict(counts(attempts, skipped))}
    # TC-D-1 observability block: additive only -- every pre-existing key keeps
    # its shape. Per-gate wall clock already lives in attempts[].duration_s.
    if telemetry is not None:
        snap = telemetry.snapshot(attempts)
        doc["summary"] = {k: snap[k] for k in SUMMARY_FIELDS}
        doc["exclusive_wait_s"] = snap["exclusive_wait_s"]
        # ADR-332 W-T2 与 Task 11：additive keys only —— 既有键形状不变,
        # 新键只增不改名（queue_wait / cancel_cleanup 为 Task 11 新增）。
        doc["group_stats"] = snap["group_stats"]
        doc["critical_path_s"] = snap["critical_path_s"]
        doc["critical_path_label"] = snap["critical_path_label"]
        doc["queue_wait_s"] = snap["queue_wait_s"]
        doc["queue_wait_max_s"] = snap["queue_wait_max_s"]
        doc["cancel_cleanup"] = snap["cancel_cleanup"]
        # A-30：additive 观测两键（不改既有键形状；旧消费方忽略即可）。
        doc["resource_wait_s"] = resource_wait_total(snap)
        doc["per_gate_pareto"] = per_gate_pareto(attempts)
    return json.dumps(doc, indent=2, sort_keys=True, ensure_ascii=False)


def to_junit(attempts, skipped):
    rows = []
    fails = 0
    reused = 0
    for a in attempts:
        name = escape(a.task_id)
        if a.verdict is Verdict.OK and a.reused:
            # CI artifacts must not show an unexecuted gate as a pass: render it
            # as skipped so the JUnit consumer sees exactly how little ran.
            reused += 1
            rows.append('    <testcase classname="govd" name="%s" time="0.000">'
                        '<skipped message="reused-ok from %s"/></testcase>'
                        % (name, escape(a.reused_from)))
            continue
        if a.verdict is Verdict.OK:
            rows.append('    <testcase classname="govd" name="%s" time="%.3f"/>' % (name, a.duration_s))
            continue
        fails += 1
        body = escape((a.reason + chr(10) + a.log)[-4000:])
        rows.append('    <testcase classname="govd" name="%s" time="%.3f"><failure message="%s">%s</failure></testcase>' % (name, a.duration_s, escape(a.reason), body))
    for task in skipped:
        rows.append('    <testcase classname="govd" name="%s"><skipped/></testcase>' % escape(task.id))
    head = '<?xml version="1.0" encoding="utf-8"?>'
    open_tag = '<testsuite name="govd" tests="%d" failures="%d" skipped="%d">' % (len(rows), fails, len(skipped) + reused)
    return head + chr(10) + open_tag + chr(10) + chr(10).join(rows) + chr(10) + "</testsuite>" + chr(10)


def step_summary(meta, attempts, skipped, journal_sha, telemetry=None):
    c = counts(attempts, skipped)
    lines = ["### govd run %s" % meta.run_id, "", "| verdict | n |", "|---|---|"]
    for f in FIELDS:
        if c[f]:
            lines.append("| %s | %d |" % (f, c[f]))
    if c["reused"]:
        lines.append("| reused (not executed) | %d |" % c["reused"])
    lines += ["", "journal=%s" % journal_sha, "profile=%s head=%s python=%s"
              % (meta.profile, meta.head, meta.python)]
    if telemetry is not None:
        snap = telemetry.snapshot(attempts)
        lines += ["", "#### schedule telemetry", "| metric | value |", "|---|---|"]
        lines.append("| peak_concurrency | %d |" % snap["peak_concurrency"])
        lines.append("| total_wall_s | %.3f |" % snap["total_wall_s"])
        lines.append("| serial_wall_s | %.3f |" % snap["serial_wall_s"])
        lines.append("| parallelism_gain | %.3f |" % snap["parallelism_gain"])
        for key, wait_s in snap["exclusive_wait_s"].items():
            lines.append("| exclusive_wait_s.%s | %.3f |" % (key, wait_s))
        for grp, stats in snap["group_stats"].items():
            lines.append("| group_wait_s.%s | %.3f |" % (grp, stats["wait_s"]))
            lines.append("| group_peak.%s | %d |" % (grp, stats["peak"]))
        lines.append("| queue_wait_s(total) | %.3f |" % snap["queue_wait_s"])
        lines.append("| queue_wait_max_s | %.3f |" % snap["queue_wait_max_s"])
        cleanup = snap["cancel_cleanup"]
        lines.append("| cancel_cleanup.killed | %d |" % cleanup["killed"])
        lines.append("| cancel_cleanup.lingering | %d |" % cleanup["lingering"])
        lines.append("| cancel_cleanup.wait_s | %.3f |" % cleanup["wait_s"])
        # Task 11：真实 DAG 关键路径（planner.dag_critical_path），非近似口径。
        lines.append("| critical_path_s | %.3f |" % snap["critical_path_s"])
        lines.append("| critical_path_label | %s |" % snap["critical_path_label"])
    return chr(10).join(lines) + chr(10)

