#!/usr/bin/env python3
"""Export llvm-cov JSON on Windows without exceeding CreateProcess's 32K command line.

Why this exists: cargo-llvm-cov passes every test executable to
`llvm-cov export -object ...`. A 48-crate workspace has ~660 instrumented
executables (~56KB of arguments), which fails with os error 206 on Windows.
This helper hardlinks the executables into a short temporary directory
(e.g. C:\\cXXXX\\0000.exe) so the same single llvm-cov export fits under the
limit, preserving llvm-cov's cross-binary line mapping.

Usage:
  py -3 scripts/llvm_cov_export_windows.py \\
      --target-dir target/llvm-cov-target \\
      --output-path coverage/coverage.json \\
      --ignore-filename-regex '(/tests/|/benches/)'
"""
import argparse
import glob
import os
import shutil
import subprocess
import sys
import tempfile


def find_tool(name: str) -> str:
    exe = shutil.which(name) or shutil.which(name + ".exe")
    if not exe:
        raise SystemExit(f"error: {name} not found in PATH")
    return exe


def collect_objects(target_dir: str):
    debug_dir = os.path.join(target_dir, "debug")
    objs = []
    objs.extend(sorted(glob.glob(os.path.join(debug_dir, "*.exe"))))
    objs.extend(sorted(glob.glob(os.path.join(debug_dir, "deps", "*.exe"))))
    return [p for p in objs if os.path.isfile(p)]


def resolve_profdata(target_dir: str, llvm_profdata: str) -> str:
    candidates = sorted(
        glob.glob(os.path.join(target_dir, "*.profdata")),
        key=os.path.getmtime,
        reverse=True,
    )
    if candidates:
        return candidates[0]
    raw = sorted(glob.glob(os.path.join(target_dir, "*.profraw")))
    if not raw:
        raise SystemExit(f"error: no .profdata or .profraw under {target_dir}")
    merged = os.path.join(target_dir, "local-coverage.profdata")
    with tempfile.NamedTemporaryFile(
        "w", suffix=".list", delete=False, encoding="utf-8"
    ) as fh:
        fh.write("\n".join(raw))
        list_path = fh.name
    try:
        proc = subprocess.run(
            [llvm_profdata, "merge", "-sparse", "-f", list_path, "-o", merged],
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
        )
        if proc.returncode != 0:
            sys.stderr.write(proc.stderr.decode("utf-8", "replace"))
            raise SystemExit(proc.returncode)
    finally:
        os.unlink(list_path)
    return merged


def short_link_dir(drive_seed: str) -> str:
    drive, _ = os.path.splitdrive(os.path.abspath(drive_seed))
    if drive:
        try:
            return tempfile.mkdtemp(prefix="c", dir=drive + os.sep)
        except OSError:
            pass
    tmp = tempfile.gettempdir()
    if len(tmp) > 12:
        sys.stderr.write(
            f"warning: temp dir is long ({len(tmp)} chars); "
            "command line may still exceed the Windows limit\n"
        )
    return tempfile.mkdtemp(prefix="c", dir=tmp)


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--target-dir", required=True)
    ap.add_argument("--output-path", required=True)
    ap.add_argument(
        "--ignore-filename-regex",
        default=None,
        help="Additional ignore regex; combined with the default workspace ignores.",
    )
    args = ap.parse_args()
    default_ignore = r"(/tests/|/benches/|^tests/|^benches/|/\.toolchain/|/target/|/\.qoder/)"
    ignore_regex = (
        default_ignore
        if not args.ignore_filename_regex
        else f"(?:{default_ignore})|(?:{args.ignore_filename_regex})"
    )

    target_dir = os.path.abspath(args.target_dir)
    llvm_cov = find_tool("llvm-cov")
    llvm_profdata = find_tool("llvm-profdata")
    profdata = resolve_profdata(target_dir, llvm_profdata)
    objects = collect_objects(target_dir)
    if not objects:
        raise SystemExit(f"error: no .exe objects under {target_dir}")

    work = short_link_dir(target_dir)
    try:
        cmd = [llvm_cov, "export", "-format=text", f"-instr-profile={profdata}"]
        for i, src in enumerate(objects):
            dst = os.path.join(work, f"{i:04d}.exe")
            try:
                os.link(src, dst)
            except OSError:
                shutil.copy2(src, dst)
            cmd.extend(["-object", dst])
        cmd.extend(["--ignore-filename-regex", ignore_regex])
        out_path = os.path.abspath(args.output_path)
        os.makedirs(os.path.dirname(out_path), exist_ok=True)
        with open(out_path, "wb") as out:
            proc = subprocess.run(cmd, stdout=out, stderr=subprocess.PIPE)
        if proc.returncode != 0:
            sys.stderr.write(proc.stderr.decode("utf-8", "replace")[:4000])
            return proc.returncode
        print(
            f"[llvm-cov-export] objects={len(objects)} output={out_path} "
            f"bytes={os.path.getsize(out_path)}"
        )
        return 0
    finally:
        shutil.rmtree(work, ignore_errors=True)


if __name__ == "__main__":
    raise SystemExit(main())
