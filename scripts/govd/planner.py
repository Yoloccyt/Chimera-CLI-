"""Selection, dependency ordering and sharding for govd (ADR-228 §3.3)."""
from __future__ import annotations

from .model import Profile
from .policy import select


class PlanError(ValueError):
    """The plan cannot be built; the caller must exit 2."""


def toposort(tasks):
    """Stable identity-order pass (W3a: `needs` edges removed, 2026-11-21).

    Ordering carries NO dependency semantics anymore (there are no declared
    edges; mutual exclusion lives in `exclusive` chains). It exists only to
    keep the journal/report ordering stable and readable.
    """
    return list(tasks)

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

    W3a history (ADR-328 T-1, 2026-11-21): this used to refuse splitting a
    plan that declared `needs` edges; the field is deleted (0 usages, order
    only, never a mutex), so the refusal is dead semantics and is removed.
    Round-robin sharding keeps deterministic output order when merged.
    """
    parsed = parse_shard(spec)
    if parsed is None:
        return ordered, ""
    index, total = parsed
    parts = shards(ordered, total)
    if index > len(parts):          # fewer gates than shards: an empty shard is
        return [], spec             # legitimate, but it must be visible as such
    return parts[index - 1], spec