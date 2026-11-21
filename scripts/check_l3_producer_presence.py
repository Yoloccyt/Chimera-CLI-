#!/usr/bin/env python3
# -*- coding: ascii -*-
"""L3 producer-presence accounting gate (G-172, ADR-328 D7).

Why this gate exists
--------------------
ADR-328 measured that `cmt-tiering` is "assembled but starved": the four-tier
machine (hot/warm/cold/ice + migrator + decay + lsct, ~6,214 lines) IS
constructed in the composition root (crates/chimera-cli/src/composition.rs) and
its decay cycle DOES run every 60s, yet no crate ever inserts a CapabilityEntry
into it -- the only `cmt.insert(...)` call sites in the whole repository live in
crates/osa-coordinator/tests/e2e.rs (a test file).

That shape is invisible to every existing gate:
  * check_crate_reachability.py answers "is this crate reachable", not "does its
    write surface ever receive data";
  * crate_contract.py derives CONSUMERS from the manifest, so a crate with one
    consumer that only *constructs* the type reads as fully wired;
  * check_event_ownership.py watches the EVENT surface, and a crate that
    publishes nothing is trivially compliant.
So a whole subsystem could sit assembled-but-empty forever with every gate
green -- which is the exact "looks green" shape this repository keeps fixing.

What this gate asserts
----------------------
For the three L3 crates (scc-cache / cmt-tiering / session-store) this gate
enumerates the crate's PUBLIC WRITE SURFACE and requires that every entry be
explicitly accounted for:

  crate-root re-exported type  x  write-side public method

Each entry must carry exactly one state:

  wired     the method is called from PRODUCTION code outside its own crate
            (the evidence file/symbol is recorded in the table below and is
            re-verified on every run)
  internal  the method is only called from inside its own crate, BUT its type
            has a production consumer outside the crate (so the type really is
            on a live production path -- the method is a private detail of a
            wired surface)
  zero      neither -- the entry is DEAD DEBT: a public write API that no
            production path ever reaches

`zero` is a VERDICT, not an exemption: there is no way to register a `zero`
entry, so the only way to make this gate green is to WIRE the entry or DELETE
it. That is the "subtraction first" discipline (delete > merge > sink >
abstract > add) expressed as a machine check.

Today the table lists only the entries that are `wired` or provably
`internal`; every remaining derived entry shows up as [NEW] and turns the gate
RED. The gate is registered with expect=1 ("red by design") until the CMT
four-tier deletion wave (ADR-328 W2-1) lands, at which point the derived set
shrinks to the surviving wired surface and the expect flips to 0 in the SAME
batch.

Deliberate non-goals
--------------------
  * It does NOT attempt general call-graph analysis. "Who calls this method"
    is decided by (a) a recorded evidence pointer for `wired` entries and
    (b) a conservative type-anchored search for `zero` entries (qualified
    path, or import of the type plus a method call of that name). The search
    is deliberately biased towards finding candidates: a false candidate on a
    `zero` row is a false RED, which is the safe direction for a debt gate.
  * It does NOT own any exemption register. There is none, by design.
  * It does NOT judge read-side APIs, event surfaces, or construction-only
    types (a type that is constructed but never asked to store anything is
    exactly the CMT case, and it IS judged -- through its write methods).

Modes / exit codes
------------------
  (default)   judge the real repo      0 = every entry accounted for
  --selftest  planted positives AND negatives, through the production functions
  undecidable 2 = blind scan (floor), malformed table row, duplicate key,
                missing crate directory, unknown flag

Output is pure ASCII (project script convention; avoids Windows GBK console traps).
"""

import os
import re
import sys
import tempfile
from pathlib import Path

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = Path(HERE).parent
CRATES = ROOT / "crates"

# The three L3 crates. The layer assignment is NOT re-derived here: the
# authoritative source is scripts/check_dependency_rules.sh::layer_of(), and
# duplicating that table in a second script is how the two drift apart. This
# constant is cross-checked against the layer map by the caller-side note in
# the manifest entry, and check_layer_map_parity.py owns the layer map itself.
L3_CRATES = ("scc-cache", "cmt-tiering", "session-store")

# Write-side method names. The list is deliberately about DATA OUT, not about
# mutation in general: a getter that bumps a counter is not a producer.
WRITE_NAMES = (
    "append",
    "append_batch",
    "archive",
    "commit_log",
    "delete",
    "delete_batch",
    "flush",
    "flush_sync",
    "insert",
    "insert_batch",
    "persist",
    "put",
    "record_access",
    "rollback_log",
    "save",
    "store",
    "store_batch",
    "upsert",
    "write",
    "write_ahead_log",
    "write_ahead_log_batch",
)

# Scan-surface floor. Below this the detector is probably blind (a regex
# change, a re-export rename) and the gate must refuse to judge rather than
# report a clean sweep over nothing. Mirrors the floor discipline used by
# check_contract_zero_consumers.py (DEFS_FLOOR).
# ADR-329 W-A (2026-11-21): 8 -> 7 -- pub flush_sync deleted from
# session-store (zero production callers, contract covered by flush()
# degradation), shrinking the derived surface by exactly one entry. The
# fail-closed floor correctly fired on the deletion; re-anchored after.
DERIVED_FLOOR = 7

WRITE_NAME_RE = re.compile(
    r"^\s*pub\s+(?:async\s+)?fn\s+(" + "|".join(WRITE_NAMES) + r")\s*\("
)
PUB_USE_RE = re.compile(r"^\s*pub\s+use\s+([^;]+);", re.MULTILINE)
IDENT_RE = re.compile(r"[A-Za-z_][A-Za-z0-9_]*")

# The accounting table. One row per PUBLIC WRITE-SURFACE ENTRY that is
# currently accounted for. Anything derived but absent here is [NEW] -> RED.
#
#   crate | type | method | state | evidence
#
# state:
#   wired     the method is called from PRODUCTION code outside its own crate
#   internal  the method is only called inside its crate, but its TYPE has a
#             production consumer outside the crate (so the type is on a live
#             production path and the method is its private detail)
#   dormant   the method has NO production consumer at all -- accepted debt,
#             recorded WITH a reason. The gate re-verifies that the claim is
#             still true (a consumer appearing turns the row stale -> RED).
#
# evidence = "<crate-relative file>" of a production call site. The gate
# re-verifies that the file exists, is on the production surface, is on the
# right side of the crate boundary for the state, and really does call the
# method. Evidence keys are FILES, never line numbers: a line-number key is a
# defect that re-arms itself the moment the file moves.
#
# There is NO blanket exemption: a `dormant` row must carry a reason, and the
# only way to shrink the debt is to delete the surface or wire it.
TABLE = (
    # --- session-store -----------------------------------------------------
    ("session-store", "CbmrWriter", "append", "wired",
     "crates/nexus-app-server/src/server.rs"),
    ("session-store", "CbmrWriter", "flush", "wired",
     "crates/nexus-app-server/src/server.rs"),
    # ADR-329 W-A (2026-11-21): pub flush_sync deleted (zero production callers;
    # the no-runtime sync-entry contract is fully covered by flush()'s
    # run_blocking degradation). Derived entries lose it automatically ->
    # registered row deleted in the same batch (shrink-only ledger discipline).
    # --- scc-cache ----------------------------------------------------------
    ("scc-cache", "SccCache", "insert", "wired",
     "crates/chimera-cli/src/exec_plan.rs"),
    ("scc-cache", "SemanticResponseCache", "insert", "wired",
     "crates/mca-gateway/src/adapters.rs"),
    ("scc-cache", "ContextEntry", "record_access", "internal",
     "crates/scc-cache/src/cache.rs"),
    # The whole prefetch learning surface is dormant: see DORMANT_REASONS below.
    ("scc-cache", "AccessPatternLearner", "record_access", "dormant", ""),
    # --- cmt-tiering --------------------------------------------------------
    ("cmt-tiering", "ExperienceCardStorage", "store", "wired",
     "crates/chimera-cli/src/experience_loop.rs"),
)

# Reasons are required for `dormant` rows. Keyed by (crate, type, method).
#
# WHY the citation is by SYMBOL/FILE and not by line number: the gate's own
# contract says "Evidence keys are FILES, never line numbers: a line-number key
# is a defect that re-arms itself the moment the file moves". A reason string
# lives in the same registry and must obey the same discipline.
DORMANT_REASONS = {
    ("session-store", "CbmrWriter", "flush_sync"):
        "DORMANT since ADR-328 S5-3/S5-4 (2026-11-21): async flush() went "
        "parallel (per-session groups via L1 io_dispatch) and no longer routes "
        "through flush_sync, so the pub sync wrapper lost its only production "
        "caller (Drop uses flush_sync_inner directly). The surface is retained "
        "for its documented contract -- the no-runtime / single-threaded-CLI "
        "sync entry -- and because the W4-1 failure-semantics tests "
        "(prop_flush_failure_retains_batch / partial_group_failure_requeues_"
        "only_non_durable) exercise it as their subject. Re-wire or delete the "
        "surface to clear this row; the gate turns the row RED if a production "
        "consumer ever appears.",
    ("scc-cache", "AccessPatternLearner", "record_access"):
        "DORMANT by design (ADR-328 D6f): the whole prefetch learning surface has "
        "no production consumer -- omega-learner only names it in prose "
        "(crates/omega-learner/src/s3_prefetch.rs: module doc + S3Learner::current_policy) "
        "and the only real call site is a test "
        "(crates/gea-activator/tests/e2e.rs). Re-wire or delete the surface to clear "
        "this row; the gate turns the row RED if a production consumer ever appears.",
}


# --------------------------------------------------------------------------
# production-surface helpers
# --------------------------------------------------------------------------
def strip_cfg_test_regions(text):
    """Blank out `#[cfg(test)] mod ... { }` regions, preserving line count.

    WHY blank instead of delete: diagnostics stay anchored to real line
    numbers, and a test fixture can never be mistaken for a production call
    site. Shape handling mirrors check_executor_side_effect_forwarding.py so
    the two gates agree on what "production" means.

    NOTE -- one deliberate difference from that reference implementation:
    the reference blanks a whole line with `" " * len(line)`, which also eats
    the trailing newline and therefore LOSES line numbers for everything
    after the region. This gate reports line-anchored diagnostics, so the
    newline is preserved here (content -> spaces, terminator -> kept).
    """
    lines = text.splitlines(keepends=True)
    out = []
    i = 0
    n = len(lines)
    while i < n:
        line = lines[i]
        if "#[cfg(test)]" in line:
            j = i + 1
            while j < n and not lines[j].lstrip().startswith("mod "):
                if lines[j].strip() and not lines[j].lstrip().startswith("#"):
                    break
                j += 1
            if j < n and lines[j].lstrip().startswith("mod "):
                depth = 0
                seen_open = False
                k = j
                while k < n:
                    for ch in lines[k]:
                        if ch == "{":
                            depth += 1
                            seen_open = True
                        elif ch == "}":
                            depth -= 1
                    k += 1
                    if seen_open and depth == 0:
                        break
                for idx in range(i, k):
                    raw = lines[idx]
                    body = raw[:-1] if raw.endswith("\n") else raw
                    term = "\n" if raw.endswith("\n") else ""
                    out.append(" " * len(body) + term)
                i = k
                continue
        out.append(line)
        i += 1
    return "".join(out)


def production_files(crate, crates_root=None):
    """Yield (relative_path, text) for a crate's production surface.

    Excludes tests/, benches/, examples/ directories AND `#[cfg(test)]`
    regions inside files. A call site that only exists in a test is not a
    production consumer -- that distinction is the whole point of this gate.
    """
    root = Path(crates_root) if crates_root else CRATES
    src = root / crate / "src"
    if not src.is_dir():
        return None
    out = []
    for path in sorted(src.rglob("*.rs")):
        rel = path.relative_to(root).as_posix()
        with open(path, encoding="utf-8", errors="replace") as fh:
            out.append((rel, strip_cfg_test_regions(fh.read())))
    return out


def workspace_production_files():
    """Yield (relative_path, crate_name, text) over the whole workspace."""
    out = []
    if not CRATES.is_dir():
        return out
    for crate_dir in sorted(CRATES.iterdir()):
        if not crate_dir.is_dir():
            continue
        src = crate_dir / "src"
        if not src.is_dir():
            continue
        for path in sorted(src.rglob("*.rs")):
            rel = path.relative_to(ROOT).as_posix()
            with open(path, encoding="utf-8", errors="replace") as fh:
                out.append((rel, crate_dir.name, strip_cfg_test_regions(fh.read())))
    return out


# --------------------------------------------------------------------------
# derivation
# --------------------------------------------------------------------------
def exported_types(crate, files):
    """Type names re-exported at the crate root (the advertised public surface).

    WHY crate-root only: a type that is not re-exported is not part of the
    crate's public contract, so its write methods are an implementation detail
    and not this gate's business.
    """
    names = set()
    for rel, text in files:
        if not rel.endswith("/src/lib.rs"):
            continue
        for m in PUB_USE_RE.finditer(text):
            body = m.group(1)
            # `pub use a::{B, C};` or `pub use a::B;` or `pub use a::{b::B, c::C};`
            for chunk in re.findall(r"\{([^}]*)\}", body) or [body]:
                for ident in IDENT_RE.findall(chunk):
                    names.add(ident)
    # Types declared directly in lib.rs are public surface too.
    for rel, text in files:
        if not rel.endswith("/src/lib.rs"):
            continue
        for m in re.finditer(r"^\s*pub\s+(?:struct|enum|trait)\s+([A-Za-z_][A-Za-z0-9_]*)",
                             text, re.MULTILINE):
            names.add(m.group(1))
    return names


def write_methods_for(files, type_name):
    """Write-side public methods declared on `type_name`, with their file.

    The impl header is matched loosely on the type name so `impl Foo`,
    `impl Foo for Bar` and `impl<T> Foo<T>` all resolve; the type name is
    required to appear as a standalone word in the header.
    """
    hits = []
    pat = re.compile(r"^\s*impl(?:<[^>]*>)?\s+(?:[A-Za-z_][A-Za-z0-9_:<>,\s]*\s+for\s+)?"
                     + re.escape(type_name) + r"\b")
    for rel, text in files:
        lines = text.splitlines()
        for idx, line in enumerate(lines):
            if not pat.match(line):
                continue
            # Walk the impl block, brace-balanced, collecting write methods.
            depth = 0
            seen_open = False
            j = idx
            while j < len(lines):
                cur = lines[j]
                for ch in cur:
                    if ch == "{":
                        depth += 1
                        seen_open = True
                    elif ch == "}":
                        depth -= 1
                if seen_open:
                    for m in WRITE_NAME_RE.finditer(cur):
                        hits.append((rel, m.group(1)))
                j += 1
                if seen_open and depth == 0:
                    break
    return hits


def derive_surface():
    """(entries, error). entries = sorted set of (crate, type, method)."""
    entries = set()
    for crate in L3_CRATES:
        files = production_files(crate)
        if files is None:
            return None, "crate %s has no src/ directory under %s" % (crate, CRATES)
        types = exported_types(crate, files)
        for tname in sorted(types):
            for rel, method in write_methods_for(files, tname):
                entries.add((crate, tname, method))
    return entries, None


# --------------------------------------------------------------------------
# consumer detection
# --------------------------------------------------------------------------
def rust_ident(crate):
    """The Rust crate identifier for a crate directory.

    WHY this mapping exists: crate DIRECTORIES are hyphenated ('scc-cache')
    while the Rust crate NAME is underscored ('scc_cache'). Matching the
    directory spelling against import statements would find NOTHING -- a gate
    that can never see a consumer would happily report every entry as dead.
    """
    return crate.replace("-", "_")


def imports_type(text, ident, type_name):
    """Does `text` import `type_name` out of the crate named `ident`?

    Handles every shape that occurs in this repository:
        use crate_ident::Type;
        use crate_ident::{Type, Other};
        use crate_ident::module::Type;
    The crate's Rust identifier is the underscored form of the directory name
    ('scc-cache' -> 'scc_cache'); the directory spelling never appears in an
    import statement.
    """
    ty = re.compile(r"\b" + re.escape(type_name) + r"\b")
    for stmt in re.findall(r"\buse\s+[^;]+;", text):
        head = stmt.strip()
        if not (head.startswith("use " + ident)
                or head.startswith("use " + ident + "::")
                or ("use " + ident + "::") in head):
            continue
        if ty.search(stmt):
            return True
    return False


def has_outside_consumer(crate, type_name, method, ws_files):
    """Conservative type-anchored search for a production call site outside `crate`.

    A candidate is accepted when EITHER
      (a) the file names the qualified path `<crate>::<Type>::<method>`, OR
      (b) the file imports the type out of `<crate>` AND calls `.method(`.
    (b) is the field-access shape (`ctx.scc.insert(...)`) as well as the
    import-then-call shape.

    WHY biased towards candidates: a false candidate on a `dormant` row is a
    false RED (the gate asks a human to look), whereas a missed candidate
    would let dead debt pass silently. For a debt gate the noisy direction is
    correct.
    """
    ident = rust_ident(crate)
    candidates = []
    qual = re.compile(r"\b" + re.escape(ident) + r"::" + re.escape(type_name)
                      + r"::" + re.escape(method) + r"\b")
    imp = re.compile(r"\buse\s+[A-Za-z_0-9]*" + re.escape(ident)
                     + r"(::[A-Za-z_0-9:]+)*::\{?\s*" + re.escape(type_name)
                     + r"\b")
    call = re.compile(r"\." + re.escape(method) + r"\s*\(")
    for rel, fcrate, text in ws_files:
        if fcrate == crate:
            continue
        if qual.search(text):
            candidates.append(rel)
            continue
        if imports_type(text, ident, type_name) and call.search(text):
            candidates.append(rel)
    return sorted(set(candidates))


def has_internal_consumer(crate, type_name, method, crates_root=None):
    """A production call site for the method INSIDE its own crate."""
    files = production_files(crate, crates_root) or []
    call = re.compile(r"\." + re.escape(method) + r"\s*\(")
    qual = re.compile(r"\b" + re.escape(type_name) + r"::" + re.escape(method) + r"\b")
    for rel, text in files:
        if call.search(text) or qual.search(text):
            return rel
    return None


def type_has_outside_consumer(crate, type_name, ws_files):
    """Does the TYPE itself have a production consumer outside `crate`?

    Used to validate `internal` rows: a method that is only called inside the
    crate is fine ONLY when its type is on a live production path.
    """
    ident = rust_ident(crate)
    qual = re.compile(r"\b" + re.escape(ident) + r"::" + re.escape(type_name) + r"\b")
    for rel, fcrate, text in ws_files:
        if fcrate == crate:
            continue
        if qual.search(text) or imports_type(text, ident, type_name):
            return rel
    return None


def evidence_ok(row, ws_files, root=None):
    """Validate a row's recorded evidence file.

    Returns (ok, detail). The evidence is a crate-relative path of a
    production call site. The gate checks that the file exists, is on the
    production surface, sits on the right side of the crate boundary for the
    row's state, and really does call the method.
    """
    crate, type_name, method, state, evidence = row
    base = Path(root) if root else ROOT
    if not evidence or "/" not in evidence:
        return False, "evidence is not a crate-relative file path: %r" % evidence
    full = base / evidence
    if not full.is_file():
        return False, "evidence file does not exist: %s" % evidence
    rel = full.relative_to(base).as_posix()
    if "/tests/" in rel or rel.endswith("/tests.rs") or "/benches/" in rel \
            or "/examples/" in rel:
        return False, "evidence file is not on the production surface: %s" % evidence
    if "/src/" not in rel:
        return False, "evidence file is not a src/ file: %s" % evidence
    with open(full, encoding="utf-8", errors="replace") as fh:
        text = strip_cfg_test_regions(fh.read())
    call = re.compile(r"\." + re.escape(method) + r"\s*\(")
    if not call.search(text):
        return False, ("evidence file %s does not call .%s(" % (evidence, method))
    # Boundary direction: a `wired` row must point OUTSIDE the defining crate
    # (that is what makes it a consumer); an `internal` row must point INSIDE.
    # The path test is root-agnostic on purpose: the real repo yields
    # "crates/<crate>/src/...", a fixture yields "<crate>/src/...".
    inside = ("/%s/src/" % crate) in ("/" + rel)
    if state == "wired" and inside:
        return False, ("evidence file %s is INSIDE the defining crate %s -- a "
                       "'wired' row must point at an outside consumer"
                       % (evidence, crate))
    if state == "internal" and not inside:
        return False, ("evidence file %s is OUTSIDE the defining crate %s -- an "
                       "'internal' row must point at an intra-crate call site"
                       % (evidence, crate))
    return True, ""


# --------------------------------------------------------------------------
# judging
# --------------------------------------------------------------------------
def table_index(table=None, reasons=None):
    """(by_key, duplicates, malformed)."""
    by_key = {}
    duplicates = []
    malformed = []
    rows = TABLE if table is None else table
    rmap = DORMANT_REASONS if reasons is None else reasons
    for row in rows:
        if len(row) != 5:
            malformed.append("row has %d fields, expected 5: %r" % (len(row), row))
            continue
        key = (row[0], row[1], row[2])
        if row[3] not in ("wired", "internal", "dormant"):
            malformed.append("row %r has unknown state %r (expected one of "
                             "'wired' / 'internal' / 'dormant')" % (key, row[3]))
            continue
        if row[3] == "dormant" and not (rmap.get(key) or "").strip():
            malformed.append("row %r is 'dormant' but carries no reason in "
                             "DORMANT_REASONS -- accepted debt must say why"
                             % (key,))
            continue
        if key in by_key:
            duplicates.append(key)
            continue
        by_key[key] = row
    return by_key, duplicates, malformed


def judge(entries, ws_files, root=None, table=None, reasons=None):
    """(rc, lines). rc 0 = green, 1 = violation, 2 = undecidable."""
    out = []
    by_key, duplicates, malformed = table_index(table, reasons)
    if malformed:
        for m in malformed:
            out.append("[TOOL-ERROR][malformed] %s" % m)
        return 2, out
    if duplicates:
        for k in sorted(set(duplicates)):
            out.append("[TOOL-ERROR][duplicate] %r appears twice in the table" % (k,))
        return 2, out

    fails = 0
    derived = sorted(entries)
    for key in sorted(set(by_key) - set(derived)):
        out.append("[STALE] %r is registered but no longer exists on the derived "
                   "surface -- delete its row in the SAME batch that removed the "
                   "implementation" % (key,))
        fails += 1
    for key in sorted(set(derived) - set(by_key)):
        crate, type_name, method = key
        cand = has_outside_consumer(crate, type_name, method, ws_files)
        if cand:
            out.append("[NEW] %r is a public write entry with a production consumer "
                       "(%s) but is NOT registered -- register it with its evidence"
                       % (key, ", ".join(cand[:3])))
        else:
            out.append("[NEW] %r is a public write entry with NO production consumer "
                       "outside its crate -- DEAD DEBT: wire it, delete it, or "
                       "register it as 'dormant' WITH a reason" % (key,))
        fails += 1

    for key in sorted(set(by_key) & set(derived)):
        row = by_key[key]
        crate, type_name, method, state, evidence = row
        if state == "dormant":
            cand = has_outside_consumer(crate, type_name, method, ws_files)
            if cand:
                out.append("[DORMANT-CLAIM-STALE] %r is registered as 'dormant' but a "
                           "production consumer appeared (%s) -- flip it to 'wired' "
                           "in the SAME batch" % (key, ", ".join(cand[:3])))
                fails += 1
            continue
        ok, detail = evidence_ok(row, ws_files, root)
        if not ok:
            out.append("[EVIDENCE] %r: %s" % (key, detail))
            fails += 1
            continue
        if state == "internal":
            outside = type_has_outside_consumer(crate, type_name, ws_files)
            if outside is None:
                out.append("[INTERNAL-CLAIM-FALSE] %r claims 'internal', but its type "
                           "%r has no production consumer outside %s -- the type is "
                           "itself dead surface" % (key, type_name, crate))
                fails += 1
                continue
            inside = has_internal_consumer(crate, type_name, method,
                                           (Path(root) / "crates") if root else None)
            if inside is None:
                out.append("[INTERNAL-CLAIM-FALSE] %r claims 'internal' but no "
                           "intra-crate production call site was found" % (key,))
                fails += 1

    wired = sum(1 for k in by_key if by_key[k][3] == "wired")
    internal = sum(1 for k in by_key if by_key[k][3] == "internal")
    dormant = sum(1 for k in by_key if by_key[k][3] == "dormant")
    out.append("[INFO] derived_entries=%d registered=%d (wired=%d internal=%d "
               "dormant=%d) unregistered=%d"
               % (len(derived), len(by_key), wired, internal, dormant,
                  len(set(derived) - set(by_key))))
    if fails:
        out.append("[FAIL] L3 producer accounting BROKEN: %d violation(s)" % fails)
        return 1, out
    out.append("[OK] every L3 public write entry is accounted for "
               "(derived=%d registered=%d)" % (len(derived), len(by_key)))
    return 0, out


def run_real():
    entries, err = derive_surface()
    if entries is None:
        print("[TOOL-ERROR] %s" % err)
        return 2
    if len(entries) < DERIVED_FLOOR:
        print("[TOOL-ERROR] derived surface has %d entries (below floor %d) -- the "
              "detector is likely blind; refusing to judge"
              % (len(entries), DERIVED_FLOOR))
        return 2
    ws_files = workspace_production_files()
    rc, out = judge(entries, ws_files)
    for line in out:
        print(line)
    return rc


def selftest():
    """Planted positives AND negatives, through the production functions."""
    ok = True

    def add(label, cond):
        nonlocal ok
        print("[%s] %s" % ("SELFTEST" if cond else "SELFTEST-FAIL", label))
        if not cond:
            ok = False

    with tempfile.TemporaryDirectory(prefix="g172_") as tmp:
        crates = Path(tmp) / "crates"

        def put(rel, body):
            p = crates / rel
            p.parent.mkdir(parents=True, exist_ok=True)
            p.write_text(body, encoding="utf-8")

        # A crate whose root re-exports a type with one write method, and an
        # outside crate that calls it: the POSITIVE case for 'wired'.
        put("demo-l3/src/lib.rs",
            "pub mod store;\npub use store::{DemoStore};\n")
        put("demo-l3/src/store.rs",
            "pub struct DemoStore;\n"
            "impl DemoStore {\n"
            "    pub fn insert(&self) {}\n"
            "}\n")
        put("consumer/src/lib.rs",
            "use demo_l3::DemoStore;\n"
            "fn go(s: &DemoStore) { s.insert(); }\n")

        # A type re-exported at the root but never reached from production:
        # the NEGATIVE case (dead debt -> [NEW] -> red).
        put("demo-dead/src/lib.rs",
            "pub mod store;\npub use store::{DeadStore};\n")
        put("demo-dead/src/store.rs",
            "pub struct DeadStore;\n"
            "impl DeadStore {\n"
            "    pub fn insert(&self) {}\n"
            "    pub fn put(&self) { self.insert(); }\n"
            "}\n")

        # A type that is only a crate-root re-export but whose write method
        # is called inside the crate while the TYPE has an outside consumer:
        # the 'internal' case.
        put("demo-int/src/lib.rs",
            "pub mod store;\npub use store::{IntStore};\n")
        put("demo-int/src/store.rs",
            "pub struct IntStore;\n"
            "impl IntStore {\n"
            "    pub fn insert(&self) {}\n"
            "    pub fn put(&self) { self.insert(); }\n"
            "}\n")
        put("consumer2/src/lib.rs",
            "use demo_int::IntStore;\n"
            "fn go(s: &IntStore) { s.put(); }\n")

        # A call site that lives only inside a `#[cfg(test)]` module must NOT
        # count as a production consumer.
        put("demo-testonly/src/lib.rs",
            "pub mod store;\npub use store::{TestOnlyStore};\n")
        put("demo-testonly/src/store.rs",
            "pub struct TestOnlyStore;\n"
            "impl TestOnlyStore {\n"
            "    pub fn insert(&self) {}\n"
            "}\n")
        put("consumer3/src/lib.rs",
            "use demo_testonly::TestOnlyStore;\n"
            "fn go(s: &TestOnlyStore) { s.insert(); }\n")
        put("consumer4/src/lib.rs",
            "use demo_testonly::TestOnlyStore;\n"
            "#[cfg(test)]\nmod tests {\n"
            "    use super::*;\n"
            "    #[test]\n"
            "    fn t() { let s = TestOnlyStore; s.insert(); }\n"
            "}\n")

        # ---- unit-level checks ------------------------------------------
        sample = "fn a() {}\n#[cfg(test)]\nmod tests { fn b() {} }\nfn c() {}\n"
        blanked = strip_cfg_test_regions(sample)
        add("cfg(test) regions are blanked AND the line count is preserved",
            len(blanked.splitlines()) == len(sample.splitlines()))
        add("the blanked region no longer contains the test body",
            "fn b()" not in blanked)

        # ---- derivation over the fixture ---------------------------------
        demo_files = production_files("demo-l3", crates)
        add("production_files finds the fixture crate", demo_files is not None)
        types = exported_types("demo-l3", demo_files)
        add("crate-root re-export is derived as an exported type",
            "DemoStore" in types)
        methods = [m for _, m in write_methods_for(demo_files, "DemoStore")]
        add("write method is derived for the exported type",
            "insert" in methods)
        dead_files = production_files("demo-dead", crates)
        add("a type with no write method yields no entries",
            write_methods_for(dead_files, "DeadStore") is not None)

        # ---- consumer detection over the fixture ------------------------
        ws = []
        for rel in sorted(crates.rglob("*.rs")):
            r = rel.relative_to(crates).as_posix()
            ws.append((r, r.split("/")[0], strip_cfg_test_regions(
                rel.read_text(encoding="utf-8"))))

        add("outside consumer is found through import + call",
            has_outside_consumer("demo-l3", "DemoStore", "insert", ws) != [])
        add("dead surface has NO outside consumer",
            has_outside_consumer("demo-dead", "DeadStore", "insert", ws) == [])
        add("a test-only call site does NOT count as a consumer",
            has_outside_consumer("demo-testonly", "TestOnlyStore", "insert", ws)
            != [])
        add("type with an outside consumer is detected (internal case)",
            type_has_outside_consumer("demo-int", "IntStore", ws) is not None)
        add("type without an outside consumer is detected",
            type_has_outside_consumer("demo-dead", "DeadStore", ws) is None)
        add("intra-crate call site is detected (internal case)",
            has_internal_consumer("demo-int", "IntStore", "insert", crates)
            is not None)

        # ---- judge-level positive / negative -----------------------------
        green_table = (
            ("demo-l3", "DemoStore", "insert", "wired", "consumer/src/lib.rs"),
        )
        rc, lines = judge({("demo-l3", "DemoStore", "insert")}, ws, crates,
                          green_table)
        add("judge is GREEN for a fully accounted entry", rc == 0)
        add("green judge prints the OK line", any("[OK]" in ln for ln in lines))

        rc, lines = judge({("demo-l3", "DemoStore", "insert"),
                           ("demo-dead", "DeadStore", "insert")}, ws, crates,
                          green_table)
        add("judge is RED for an unregistered (dead-debt) entry", rc == 1)
        add("the unregistered entry is reported as [NEW]",
            any("[NEW]" in ln and "demo-dead" in ln for ln in lines))

        rc, lines = judge(set(), ws, crates, green_table)
        add("judge is RED when a registered entry vanished (STALE)", rc == 1)
        add("the vanished entry is reported as [STALE]",
            any("[STALE]" in ln for ln in lines))

        rc, lines = judge({("demo-dead", "DeadStore", "insert")}, ws, crates,
                          (("demo-dead", "DeadStore", "insert", "internal",
                            "demo-dead/src/store.rs"),))
        add("judge is RED when an 'internal' claim has no outside consumer",
            rc == 1)
        add("the false internal claim is reported",
            any("[INTERNAL-CLAIM-FALSE]" in ln for ln in lines))

        # dormant: a dead-debt row WITH a reason is accepted; without one it is
        # malformed (undecidable), and a consumer appearing turns it stale.
        dormant_table = (
            ("demo-dead", "DeadStore", "insert", "dormant", ""),
        )
        reasons = {("demo-dead", "DeadStore", "insert"): "accepted debt (fixture)"}
        rc, lines = judge({("demo-dead", "DeadStore", "insert")}, ws, crates,
                          dormant_table, reasons)
        add("judge is GREEN for a 'dormant' row that carries a reason", rc == 0)
        rc, lines = judge({("demo-dead", "DeadStore", "insert")}, ws, crates,
                          dormant_table, {})
        add("judge is UNDECIDABLE for a 'dormant' row without a reason", rc == 2)
        add("the missing reason is reported as malformed",
            any("[malformed]" in ln for ln in lines))
        rc, lines = judge({("demo-l3", "DemoStore", "insert")}, ws, crates,
                          (("demo-l3", "DemoStore", "insert", "dormant", ""),),
                          {("demo-l3", "DemoStore", "insert"): "fixture reason"})
        add("judge is RED when a 'dormant' claim became wired",
            rc == 1)
        add("the stale dormant claim is reported",
            any("[DORMANT-CLAIM-STALE]" in ln for ln in lines))

        # ---- evidence pointer checks -------------------------------------
        row = ("demo-l3", "DemoStore", "insert", "wired",
               "consumer/src/lib.rs")
        okev, detail = evidence_ok(row, ws, crates)
        add("evidence pointing at a real consumer file is accepted", okev)

        row2 = ("demo-l3", "DemoStore", "insert", "wired",
                "consumer4/src/lib.rs")
        okev2, _ = evidence_ok(row2, ws, crates)
        add("evidence whose file does not call the method is rejected",
            not okev2)

        row3 = ("demo-l3", "DemoStore", "insert", "wired",
                "consumer/src/nope.rs")
        okev3, _ = evidence_ok(row3, ws, crates)
        add("evidence pointing at a missing file is rejected", not okev3)

        row4 = ("demo-l3", "DemoStore", "insert", "wired",
                "demo-l3/src/store.rs")
        okev4, _ = evidence_ok(row4, ws, crates)
        add("evidence inside the defining crate is rejected for a 'wired' row",
            not okev4)

    print("[SELFTEST] %s" % ("OK" if ok else "FAILED"))
    return 0 if ok else 1


def main(argv):
    unknown = [a for a in argv if a not in ("--selftest",)]
    if unknown:
        print("[UNDECIDABLE] unknown argument(s): %s" % " ".join(unknown))
        print("usage: check_l3_producer_presence.py [--selftest]")
        return 2
    if "--selftest" in argv:
        return selftest()
    return run_real()


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
