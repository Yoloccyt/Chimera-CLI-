"""Manifest loader for govd (ADR-228)."""
from __future__ import annotations

import hashlib
import json
import tomllib

from .model import PROFILE_NAMES, Priority, Task

REQUIRED = ("id", "spec_ref", "cmd", "expect", "kind", "note")
REGISTRY_STATUS = ("active", "diagnostic", "evidence", "retired")


class ManifestError(ValueError):
    """Bad manifest: the caller must exit 2, never judge a gate."""


def _default_timeout(kind: str) -> int:
    return 1800 if kind == "heavy" else 300


def _str_tuple(raw, name: str, gid: str) -> tuple[str, ...]:
    if raw is None:
        return ()
    if not isinstance(raw, list) or not all(isinstance(x, str) for x in raw):
        raise ManifestError("%s: %s must be a list of strings" % (gid, name))
    return tuple(raw)

def _task_from(g: dict) -> Task:
    gid = g.get("id")
    if not isinstance(gid, str) or not gid:
        raise ManifestError("a [[gate]] entry has no string id")
    missing = [k for k in REQUIRED if k not in g]
    if missing:
        raise ManifestError("%s: missing required field(s) %s" % (gid, missing))
    if not isinstance(g["expect"], int) or g["expect"] not in (0, 1, 2):
        raise ManifestError("%s: expect must be 0, 1 or 2" % gid)
    if g["kind"] not in ("light", "heavy"):
        raise ManifestError("%s: kind must be light|heavy" % gid)
    profiles = _str_tuple(g.get("profiles"), "profiles", gid)
    bad = [p for p in profiles if p not in PROFILE_NAMES]
    if bad:
        raise ManifestError("%s: unknown profile(s) %s" % (gid, bad))
    retry = g.get("retry", -1)
    if not isinstance(retry, int) or retry < -1 or retry > 3:
        raise ManifestError("%s: retry must be -1..3" % gid)
    timeout_s = g.get("timeout_s", _default_timeout(g["kind"]))
    if not isinstance(timeout_s, int) or timeout_s <= 0:
        raise ManifestError("%s: timeout_s must be a positive int" % gid)
    if not isinstance(g.get("mutating", False), bool):
        raise ManifestError("%s: mutating must be bool" % gid)
    # ADR-315 W-T1: domainization fields. Parsed with the same fail-closed
    # discipline as the rest -- a malformed value must be an error, never a
    # silently ignored default (a gate that declares concurrency=0 would make
    # the scheduler's cap meaningless without any error surfacing).
    group = g.get("group", "")
    if not isinstance(group, str):
        raise ManifestError("%s: group must be a string" % gid)
    concurrency = g.get("concurrency", 1)
    if not isinstance(concurrency, int) or isinstance(concurrency, bool) or concurrency < 1:
        raise ManifestError("%s: concurrency must be an int >= 1" % gid)
    resource = g.get("resource", "")
    if not isinstance(resource, str):
        raise ManifestError("%s: resource must be a string" % gid)
    exclusive = g.get("exclusive", "")
    if not isinstance(exclusive, str):
        raise ManifestError("%s: exclusive must be a string" % gid)
    # Task 11（C-06 裁决）：真 needs / priority。类型与取值必须 fail-closed——
    # needs 拼错目标或 priority 越词表若被静默吞成默认，调度图就是一份没人
    # 声明过的图（与 concurrency=0 同纪律）。
    needs = _str_tuple(g.get("needs"), "needs", gid)
    raw_priority = g.get("priority", Priority.Medium.value)
    if not isinstance(raw_priority, str):
        raise ManifestError("%s: priority must be a string" % gid)
    try:
        priority = Priority(raw_priority)
    except ValueError:
        raise ManifestError("%s: priority must be one of %s"
                            % (gid, [p.value for p in Priority]))
    # CI 面声明：非空字符串 = 该门按设计不接 CI。类型错必须报错而不是退化成
    # "属于 CI 面"（后者会让一条笔误把本地门塞进阻塞面）。
    ci_exempt = g.get("ci_exempt", "")
    if not isinstance(ci_exempt, str):
        raise ManifestError("%s: ci_exempt must be a string" % gid)
    return Task(
        id=gid, cmd=str(g["cmd"]), expect=g["expect"], kind=g["kind"],
        spec_ref=str(g["spec_ref"]), note=str(g["note"]),
        timeout_s=timeout_s, retry=retry, mutating=g.get("mutating", False),
        profiles=profiles,
        owner=str(g.get("owner", "")), disk_gb=float(g.get("disk_gb", 0)),
        source=str(g.get("source", "gate")),
        group=group, concurrency=concurrency, resource=resource,
        exclusive=exclusive, needs=needs, priority=priority,
        ci_exempt=ci_exempt,
    )

def read_gates(path) -> list[dict]:
    with open(path, "rb") as fh:
        doc = tomllib.load(fh)
    gates = doc.get("gate", [])
    if not isinstance(gates, list) or not gates:
        raise ManifestError("no [[gate]] entries in %s" % path)
    return gates


def _finalize(tasks) -> tuple[Task, ...]:
    ids = [t.id for t in tasks]
    dup = sorted({i for i in ids if ids.count(i) > 1})
    if dup:
        raise ManifestError("duplicate gate id(s): %s" % dup)
    # Task 11（C-06 裁决）：真 needs 图在装载点校验——目标必须存在（plan error 退 2），
    # 且 Kahn 拓扑必须无环。WHY 在 _finalize 而不是调度器：清单失真必须在起跑前红，
    # 不能等执行到一半才崩；ci_surface 在本函数**之后**过滤，校验始终针对完整清单。
    id_set = set(ids)
    for t in tasks:
        unknown = [n for n in t.needs if n not in id_set]
        if unknown:
            raise ManifestError("%s: needs unknown task(s) %s" % (t.id, unknown))
    remaining = {t.id: len(t.needs) for t in tasks}
    dependents: dict = {}
    for t in tasks:
        for dep in t.needs:
            dependents.setdefault(dep, []).append(t.id)
    stack = [tid for tid, n in remaining.items() if n == 0]
    seen = 0
    while stack:
        cur = stack.pop()
        seen += 1
        for nxt in dependents.get(cur, []):
            remaining[nxt] -= 1
            if remaining[nxt] == 0:
                stack.append(nxt)
    if seen != len(tasks):
        cyclic = sorted(tid for tid, n in remaining.items() if n > 0)
        raise ManifestError("dependency cycle involving: %s" % ", ".join(cyclic))
    return tasks


def load(path) -> tuple[Task, ...]:
    gates = read_gates(path)
    return _finalize(tuple(_task_from(g) for g in gates))


def load_tasks(path) -> tuple[Task, ...]:
    """Load [[task]] rows (rust/external/diagnostic families).

    Only the release profile merges these; they are not gates and must never
    inflate the pr/nightly accounting (ADR-228 §3.2).
    """
    with open(path, "rb") as fh:
        doc = tomllib.load(fh)
    rows = doc.get("task", [])
    if not isinstance(rows, list):
        raise ManifestError("task is not an array of tables in %s" % path)
    return _finalize(tuple(_task_from(row) for row in rows))


def cmd_digest(cmd: str) -> str:
    return hashlib.sha256(cmd.encode("utf-8")).hexdigest()[:16]


def digest(tasks) -> str:
    payload = [t.to_dict() for t in sorted(tasks, key=lambda x: x.id)]
    raw = json.dumps(payload, sort_keys=True, separators=(",", ":")).encode("utf-8")
    return hashlib.sha256(raw).hexdigest()

def load_registry(path) -> tuple[dict, ...]:
    """Return [[tool]] rows. Missing file is an error, never an empty pass."""
    with open(path, "rb") as fh:
        doc = tomllib.load(fh)
    rows = doc.get("tool", [])
    if not isinstance(rows, list):
        raise ManifestError("tool must be an array of tables in %s" % path)
    return tuple(rows)


def validate_registry(rows) -> list[str]:
    problems = []
    seen = set()
    for i, row in enumerate(rows, 1):
        if not isinstance(row, dict):
            problems.append("row %d is not a table" % i)
            continue
        for key in ("script", "status", "owner", "evidence"):
            if not str(row.get(key, "")).strip():
                problems.append("row %d: %s is required" % (i, key))
        name = str(row.get("script", ""))
        if not name.startswith("scripts/"):
            problems.append("row %d: script must be repo-relative under scripts/" % i)
        if name in seen:
            problems.append("row %d: duplicate script %s" % (i, name))
        seen.add(name)
        if row.get("status") not in REGISTRY_STATUS:
            problems.append("row %d: status must be one of %s" % (i, REGISTRY_STATUS))
    return problems