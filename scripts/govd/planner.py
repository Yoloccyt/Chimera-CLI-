"""Selection, dependency ordering, ready queue and sharding for govd (ADR-228 §3.3)."""
from __future__ import annotations

import heapq
import time
from collections.abc import Callable

from .model import Profile, Task
from .policy import select


class PlanError(ValueError):
    """The plan cannot be built; the caller must exit 2."""


def toposort(tasks):
    """Kahn 拓扑排序（Task 11 真 needs 图，C-06 裁决）。

    语义：只有 needs 全部指向**本集合内**的任务时才构成排序边；指向集合外
    （被 profile 跳过、或在同清单其他族的）的 needs 不参与排序——那样的门
    不被本计划调度，等待没有意义。

    稳定 tie-break：同刻就绪的任务按清单（入参）序出列（heapq 按 index），
    journal/report 的顺序因此可复现，不随调度噪声漂移。

    成环抛 PlanError（manifest._finalize 已在装载点判过一遍，这里是程序化
    构造 Task 时的第二道闸）：调用方退 2（不可判定），绝不带着环跑调度。
    """
    by_id = {t.id: t for t in tasks}
    index = {t.id: i for i, t in enumerate(tasks)}
    remaining = {t.id: 0 for t in tasks}
    dependents = {t.id: [] for t in tasks}
    for t in tasks:
        for dep in t.needs:
            if dep in by_id:
                remaining[t.id] += 1
                dependents[dep].append(t.id)
    ready = [index[t.id] for t in tasks if remaining[t.id] == 0]
    heapq.heapify(ready)
    out = []
    while ready:
        cur = tasks[heapq.heappop(ready)].id
        out.append(by_id[cur])
        for dep_id in dependents[cur]:
            remaining[dep_id] -= 1
            if remaining[dep_id] == 0:
                heapq.heappush(ready, index[dep_id])
    if len(out) != len(tasks):
        cyclic = sorted(tid for tid, n in remaining.items() if n > 0)
        raise PlanError("dependency cycle involving: %s" % ", ".join(cyclic))
    return out


def dag_critical_path(tasks, attempts) -> tuple[float, str]:
    """真实 DAG 关键路径（Task 11）：最长依赖链的墙钟和。

    取代 ADR-332 W-T2 的近似口径（exclusive 链合计 / 最长单门的 max）——
    近似在真 needs 图存在时系统性低估（并行分支的贡献被链结构决定）。
    口径：每个已尝试任务的贡献取其实测 duration_s 之和（重试按序累加，与其
    占墙钟一致）；未尝试任务（skipped/cancelled）不入链——它们没有墙钟。
    needs=0 时退化为最长单门（链长 1）。返回 (seconds, label)，label 为
    "A -> B -> C" 形态（空图返回 (0.0, "")）。
    """
    by_id = {t.id: t for t in tasks}
    dur: dict = {}
    for a in attempts:
        dur[a.task_id] = dur.get(a.task_id, 0.0) + a.duration_s
    memo: dict = {}

    def cp(tid: str) -> tuple[float, list]:
        if tid in memo:
            return memo[tid]
        memo[tid] = (0.0, [])        # 防环占位：_finalize 已保证无环，双保险
        best_s, best_path = 0.0, []
        for dep in by_id[tid].needs:
            if dep in by_id and dep in dur:
                s, p = cp(dep)
                if s > best_s:
                    best_s, best_path = s, p
        memo[tid] = (dur.get(tid, 0.0) + best_s, best_path + [tid])
        return memo[tid]

    best_s, best_path = 0.0, []
    for tid in dur:
        if tid in by_id:
            s, p = cp(tid)
            if s > best_s:
                best_s, best_path = s, p
    return best_s, " -> ".join(best_path)


class ReadyQueue:
    """优先级就绪队列（含 aging）——调度器的待发射集合（Task 11）。

    排序分 score = priority.weight + 已等待秒数 // AGE_STEP_S：每多等一个
    AGE_STEP，等效优先级上调一档——防止低优先级任务在持续的高优入流下饿死
    （经典 aging；不抢占运行中任务，只影响**待发射**的选择）。
    同分 tie-break 恒为清单序（入参 index 小者先），与 toposort 同一稳定纪律。

    WHY 谓词式 pop(available) 而不是调度器外挂信号量：调度决策单线程化
    （完成事件全在主循环收割），发射点只需判定「此刻资源是否空闲」；资源
    不可用的最高分任务留在队列里继续 aging，绝不队头阻塞后面的独立任务。
    """

    AGE_STEP_S = 5.0

    def __init__(self, clock: Callable[[], float] = time.monotonic):
        self._clock = clock
        self._items: dict = {}       # task_id -> (task, index, enqueue_ts)

    def push(self, task: Task, index: int) -> None:
        self._items[task.id] = (task, index, self._clock())

    def __len__(self) -> int:
        return len(self._items)

    def __bool__(self) -> bool:
        return bool(self._items)

    def _scan(self, available: Callable[[Task], bool] | None):
        now = self._clock()
        best = None
        for tid, (task, index, ts) in self._items.items():
            if available is not None and not available(task):
                continue
            age_steps = int((now - ts) // self.AGE_STEP_S)
            key = (task.priority.weight + age_steps, -index)
            if best is None or key > best[0]:
                best = (key, tid, now - ts)
        return best

    def best(self):
        """当前最高分的任务（不过滤资源谓词）——资源等待归因用；空队列返回 None。"""
        hit = self._scan(None)
        return self._items[hit[1]][0] if hit else None

    def pop(self, available: Callable[[Task], bool]):
        """弹出「可用」候选中 score 最高的任务，返回 (task, 已等待秒数)。

        无可用候选（全被资源谓词挡住）返回 None——调用方据此把等待归因到
        队头任务的资源阻塞，而不是误判成队列空。
        """
        hit = self._scan(available)
        if hit is None:
            return None
        _, tid, waited = hit
        return self._items.pop(tid)[0], waited


def plan(tasks, profile: Profile, allow_mutating: bool):
    """Return (ordered, skipped). `skipped` still gets a journal verdict."""
    selected, skipped = select(tasks, profile, allow_mutating)
    return toposort(selected), skipped


def shards(ordered, jobs: int):
    """Round-robin shards keep deterministic output order when merged."""
    if jobs <= 1:
        return [list(ordered)]
    return [list(ordered[i::jobs]) for i in range(jobs) if ordered[i::jobs]]


def parse_shard(spec):
    """`k/n` -> (k, n); empty spec means "everything".

    Malformed or out-of-range specs raise PlanError so the caller exits 2: a
    typo like `--shard 5/4` must not silently run a different subset (that is
    the same silent-degradation family as F24's unknown-flag bug).
    """
    if not spec:
        return None
    try:
        index, total = (int(part) for part in spec.split("/"))
    except ValueError:
        raise PlanError("shard must be k/n with integers, got %r" % spec)
    if total < 1 or index < 1 or index > total:
        raise PlanError("shard %r out of range (need 1 <= k <= n)" % spec)
    return index, total


def apply_shard(ordered, spec):
    """Return (selected, note).

    Task 11：needs 边恢复为真 DAG 后，带边的计划**拒绝**分片——round-robin
    会把依赖链劈进不同 shard（前置在 1/n、下游在 2/n），下游门会在前置从未
    跑过的前提下点火，静默把 DAG 降级成无约束并行（W3a 删除 needs 时该拒绝
    随死语义退场；真依赖回归 ⇒ 拒绝同步回归）。
    """
    parsed = parse_shard(spec)
    if parsed is None:
        return ordered, ""
    if any(t.needs for t in ordered):
        raise PlanError("cannot shard a plan with needs edges: round-robin "
                        "would split the DAG across shards")
    index, total = parsed
    parts = shards(ordered, total)
    if index > len(parts):          # fewer gates than shards: an empty shard is
        return [], spec             # legitimate, but it must be visible as such
    return parts[index - 1], spec
