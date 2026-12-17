"""Core data-model types for the govd scheduler (ADR-228).

Verdicts are the seven-state vocabulary from the ADR; the aggregate exit code
is still the repository dialect 0/1/2. Nothing here touches the filesystem.
"""
from __future__ import annotations

import hashlib
from dataclasses import dataclass
from enum import Enum

PROFILE_NAMES = ("pr", "nightly", "release", "local")


class Priority(str, Enum):
    """任务优先级——就绪队列调度的基准权重（Task 11, C-06 裁决）。

    取值即清单字面值；weight 是调度分数的基数（aging 在此基础上每 AGE_STEP
    秒上调一档，见 planner.ReadyQueue）。
    """

    Critical = "Critical"
    High = "High"
    Medium = "Medium"
    Low = "Low"

    @property
    def weight(self) -> int:
        return _PRIORITY_WEIGHTS[self]


_PRIORITY_WEIGHTS = {
    Priority.Critical: 3,
    Priority.High: 2,
    Priority.Medium: 1,
    Priority.Low: 0,
}


class Verdict(str, Enum):
    OK = "ok"
    MISMATCH = "mismatch"
    ENV = "env"
    TIMEOUT = "timeout"
    LAUNCH = "launch"
    UNKNOWN = "unknown"
    SKIPPED = "skipped"
    CANCELLED = "cancelled"

    @property
    def retryable(self) -> bool:
        return self in (Verdict.ENV, Verdict.TIMEOUT, Verdict.LAUNCH)

    @property
    def rc(self) -> int:
        if self is Verdict.MISMATCH:
            return 1
        if self in (Verdict.OK, Verdict.SKIPPED):
            return 0
        return 2


@dataclass(frozen=True)
class Task:
    id: str
    cmd: str
    expect: int
    kind: str
    spec_ref: str
    note: str
    timeout_s: int = 0
    retry: int = -1
    mutating: bool = False
    profiles: tuple[str, ...] = ()
    owner: str = ""
    disk_gb: float = 0.0
    # 估算内存预算（GiB；0=未声明，不参与内存账本准入）
    memory_gb: float = 0.0
    source: str = "gate"
    # ADR-315 W-T0/W-T1: the domainization fields. `group` is the concurrency
    # scope, `resource` the host-resource class, `exclusive` the mutual-exclusion
    # key.
    #
    # WHY `exclusive` exists (the `needs` field it replaces was removed in the
    # ADR-328 W-G T-1 batch, 2026-11-21: measured in ADR-315 W-T1, `needs`
    # bought only *inclusion order*, NOT a mutex -- with jobs>1 the executor
    # submits every pending task into the thread pool at once and never reads
    # the dependency list again; see gate_manifest.toml header for the history).
    # Real mutual exclusion must be implemented by the scheduler on an explicit
    # resource key. Concurrent cargo sessions leave same-crate rlibs with
    # different hashes in target/ and break linking (E0460/E0462/E0463/E0786)
    # -- ADR-300 D4 forbids concurrent cargo during regression, so every cargo
    # gate carries `exclusive = "cargo"`.
    group: str = ""
    concurrency: int = 1
    resource: str = ""
    exclusive: str = ""
    # Task 11（x-23 C-06 裁决）按**门级真依赖**恢复 `needs` 并 supersede ADR-328
    # W-G T-1（2026-11-21）的删除：当时实测（ADR-315 W-T1）旧 needs 只买得到
    # planner 的入列顺序——jobs>1 时执行环把 pending 整批 submit 进线程池后不再
    # 读依赖，被依赖者与依赖者同时在跑，且 169 门零使用，故整键删除。
    # 本次恢复的本质区别：调度器（cli._Scheduler）只在依赖门**完成**后才把下游
    # 标 ready，成环/缺目标在 manifest._finalize 与 planner.toposort 双侧判 plan
    # error（退 2，绝不带着坏图跑）。与 `exclusive` 正交：needs 管依赖先后，
    # exclusive 管资源互斥（同一 target/ 的 cargo 并发互踩仍由 exclusive 兜底）。
    # `priority` 同批恢复：就绪队列调度 + aging 的基准（默认 Medium = 旧行为）。
    needs: tuple[str, ...] = ()
    priority: Priority = Priority.Medium
    # gate_manifest.toml 的 `ci_exempt = "<reason>"`：该门按设计**不接 CI**
    # （仅本地/收口执行）。govd 只有在调用方显式要求 CI 面（`--ci`）时才据此
    # 过滤；缺省(None→"") 表示该门属于 CI 面。WHY 让调度器认识这个字段而不是
    # 让 workflow 自行枚举：CI 面的定义已经写在清单里，第二份枚举必然漂移。
    ci_exempt: str = ""

    def selected_by(self, profile_name: str, include_heavy: bool,
                    allow_mutating: bool) -> bool:
        if self.kind == "heavy" and not include_heavy:
            return False
        if self.profiles and profile_name not in self.profiles:
            return False
        if self.mutating and not allow_mutating:
            return False
        return True

    def cmd_digest(self) -> str:
        """Digest of the command string -- the third leg of the `--reuse-ok` key.

        WHY hash the cmd instead of trusting the id: a gate can be edited in
        place (same id, new predicate). Reuse must then be invalidated, or the
        scheduler would report yesterday's verdict for today's gate -- the same
        laundering class F33 guards against, only arriving through the cache side.
        """
        return hashlib.sha256(self.cmd.encode("utf-8")).hexdigest()

    def to_dict(self) -> dict:
        return {
            "id": self.id, "cmd": self.cmd, "expect": self.expect,
            "kind": self.kind, "spec_ref": self.spec_ref, "note": self.note,
            "timeout_s": self.timeout_s, "retry": self.retry,
            "mutating": self.mutating,
            "profiles": list(self.profiles), "owner": self.owner,
            "disk_gb": self.disk_gb, "memory_gb": self.memory_gb,
            "source": self.source,
            "group": self.group, "concurrency": self.concurrency,
            "resource": self.resource, "exclusive": self.exclusive,
            "needs": list(self.needs), "priority": self.priority.value,
            "ci_exempt": self.ci_exempt,
        }


@dataclass(frozen=True)
class Profile:
    name: str
    include_heavy: bool
    jobs: int
    allow_mutating: bool

@dataclass
class Attempt:
    task_id: str
    n: int
    verdict: Verdict
    rc: int | None
    duration_s: float
    reason: str
    log: str = ""
    timed_out: bool = False
    cmd_digest: str = ""
    reused: bool = False
    reused_from: str = ""

    def to_dict(self) -> dict:
        return {
            "task_id": self.task_id, "attempt": self.n,
            "verdict": self.verdict.value, "rc": self.rc,
            "duration_s": round(self.duration_s, 3), "reason": self.reason,
            "log": self.log, "timed_out": self.timed_out,
            "cmd_digest": self.cmd_digest, "reused": self.reused,
            "reused_from": self.reused_from,
        }


@dataclass
class RunMeta:
    run_id: str
    profile: str
    started_at: str
    head: str
    dirty: int
    actor: str
    host: str
    python: str
    manifest_digest: str
    env_fingerprint: str = ""
    role: str = "local-dev"
    status: str = "running"
    # No free-form `extra` bag: it was never written and never read, yet it
    # appeared in every run_start event and report.json as `{}`. A field that
    # promises extensibility while nothing fills it is decorative surface -- the
    # same category this batch removed for parsed-but-unread CLI flags.