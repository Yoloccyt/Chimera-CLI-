#!/usr/bin/env bash
# Local cargo-llvm-cov bootstrap for Windows GNU hosts.
#
# Why this exists: rustup's x86_64-pc-windows-gnu rust-std ships no
# libprofiler_builtins, so `-C instrument-coverage` fails with E0463. CI runs
# coverage on Linux; this script makes the same cargo-llvm-cov flow runnable on
# a Windows GNU host by assembling a local profiler_builtins rlib from the
# rust-src crate + MSYS2 LLVM 22 compiler-rt, and by linking with rust-lld
# while disabling --gc-sections (rust-lld otherwise drops .lcovfun).
#
# Prerequisites (one-time, local toolchain):
#   pacman -S mingw-w64-clang-x86_64-compiler-rt22
#   rustup component add rust-src llvm-tools-preview
#
# Usage:
#   scripts/run_local_coverage_gnu.sh -p quest-engine --no-cfg-coverage --summary-only
#   scripts/run_local_coverage_gnu.sh --workspace --features hooks --no-cfg-coverage \
#       --json --output-path coverage/coverage.json \
#       --ignore-filename-regex '(/tests/|/benches/|^tests/|^benches/)'
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

# In a linked worktree, .toolchain lives in the primary checkout.
TOOLCHAIN_ROOT="$ROOT"
if [[ ! -d "$TOOLCHAIN_ROOT/.toolchain" ]]; then
  COMMON_DIR="$(git -C "$ROOT" rev-parse --git-common-dir 2>/dev/null || true)"
  if [[ -n "$COMMON_DIR" ]]; then
    TOOLCHAIN_ROOT="$(cd "$(dirname "$COMMON_DIR")" && pwd)"
  fi
fi

if [[ -d "$TOOLCHAIN_ROOT/.toolchain/cargo" ]]; then
  : "${CARGO_HOME:="$TOOLCHAIN_ROOT/.toolchain/cargo"}"
  : "${RUSTUP_HOME:="$TOOLCHAIN_ROOT/.toolchain/rustup"}"
  export CARGO_HOME RUSTUP_HOME
fi
if [[ -d "$TOOLCHAIN_ROOT/tmp" ]]; then
  : "${TMP:="$TOOLCHAIN_ROOT/tmp"}"
  : "${TEMP:="$TMP"}"
  export TMP TEMP
fi

# MinGW bin must precede the rust target bin: the latter ships libgcc_s_seh /
# libwinpthread copies that crash gcc's cc1 when loaded first.
MSYS_ROOT="${MSYS2_ROOT:-/d/msys64}"
CARGO_BIN="$(cygpath -u "${CARGO_HOME:-$HOME/.cargo}/bin" 2>/dev/null || echo "${CARGO_HOME:-$HOME/.cargo}/bin")"
BASE_PATH="$PATH"
export PATH="$MSYS_ROOT/mingw64/bin:$CARGO_BIN:$BASE_PATH"

HOST="$(rustc -vV | awk '/^host:/{print $2}')"
if [[ "$HOST" != "x86_64-pc-windows-gnu" ]]; then
  exec cargo llvm-cov "$@"
fi

SYSROOT="$(rustc --print sysroot | sed 's#\\#/#g')"
SYSROOT_POSIX="$(cygpath -u "$SYSROOT" 2>/dev/null || echo "$SYSROOT")"
TARGET="x86_64-pc-windows-gnu"
TARGET_BIN="$SYSROOT_POSIX/lib/rustlib/$TARGET/bin"
TARGET_LIB="$SYSROOT_POSIX/lib/rustlib/$TARGET/lib"
# Keep MinGW before TARGET_BIN (cc1 DLL resolution), but expose llvm-profdata/
# llvm-cov/rust-lld to PATH as well.
export PATH="$MSYS_ROOT/mingw64/bin:$TARGET_BIN:$CARGO_BIN:$BASE_PATH"

NEEDS_CLEAN=0
# rustc searches libprofiler_builtins*.rlib in the target sysroot; assemble one
# only when the toolchain does not already ship it.
if ! compgen -G "$TARGET_LIB/libprofiler_builtins-*.rlib" >/dev/null; then
  LIB_SRC="$SYSROOT/lib/rustlib/src/rust/library/profiler_builtins/src/lib.rs"
  if [[ ! -f "$LIB_SRC" ]]; then
    echo "error: rust-src missing profiler_builtins source ($LIB_SRC); run: rustup component add rust-src" >&2
    exit 2
  fi
  PROFILE_LIB="$(find "$MSYS_ROOT/clang64/opt" -path '*/clang/*/lib/windows/libclang_rt.profile-x86_64.a' 2>/dev/null | sort | tail -1)"
  if [[ -z "$PROFILE_LIB" || ! -f "$PROFILE_LIB" ]]; then
    echo "error: LLVM 22 profile runtime not found; run: pacman -S mingw-w64-clang-x86_64-compiler-rt22" >&2
    exit 2
  fi
  WORK="$(mktemp -d "${TMPDIR:-/tmp}/chimera-cov-profiler.XXXXXX")"
  trap 'rm -rf "$WORK"' EXIT
  mkdir -p "$WORK/objs"
  RUSTC_BOOTSTRAP=1 rustc --edition 2024 --crate-name profiler_builtins \
    --crate-type rlib --target "$TARGET" -O -C panic=abort --sysroot "$SYSROOT" \
    "$LIB_SRC" -o "$WORK/profiler_builtins.rlib"
  LLVM_AR="$TARGET_BIN/llvm-ar.exe"
  (cd "$WORK/objs" && "$LLVM_AR" x "$PROFILE_LIB")
  cp "$WORK/profiler_builtins.rlib" "$WORK/combined.rlib"
  (cd "$WORK/objs" && "$LLVM_AR" q "$WORK/combined.rlib" ./*.obj && "$LLVM_AR" s "$WORK/combined.rlib")
  cp "$WORK/combined.rlib" "$TARGET_LIB/libprofiler_builtins-local.rlib"
  echo "[cov-setup] installed $TARGET_LIB/libprofiler_builtins-local.rlib from $PROFILE_LIB" >&2
  rm -rf "$WORK"
  trap - EXIT
  NEEDS_CLEAN=1
fi

# Replacing the sysroot profiler runtime invalidates prior instrumented
# artifacts; clean only after a fresh install so cached runs stay fast.
if [[ "$NEEDS_CLEAN" == "1" ]]; then
  cargo llvm-cov clean --workspace >/dev/null
fi

# rust-lld links the GNU target cleanly; --no-gc-sections keeps .lcovfun so
# llvm-cov can map line/region data.
export RUSTFLAGS="-C linker=rust-lld -C link-arg=--no-gc-sections"

# JSON mode on Windows: cargo-llvm-cov's final `llvm-cov export` passes every
# test executable as -object; a 48-crate workspace exceeds CreateProcess's
# 32K command-line limit (os error 206). Run tests with --no-report, then export
# through the short-hardlink helper.
HAS_JSON=0
for arg in "$@"; do
  if [[ "$arg" == "--json" ]]; then
    HAS_JSON=1
    break
  fi
done
if [[ "$HAS_JSON" == "1" ]]; then
  FORWARD=()
  OUT_PATH="coverage/coverage.json"
  IGNORE_REGEX=""
  while (($#)); do
    case "$1" in
      --json) shift ;;
      --output-path)
        OUT_PATH="${2:-$OUT_PATH}"
        shift 2
        ;;
      --output-path=*)
        OUT_PATH="${1#*=}"
        shift
        ;;
      --no-clean) shift ;; # --no-report cannot be combined with --no-clean
      --ignore-filename-regex)
        IGNORE_REGEX="${2:-}"
        shift 2
        ;;
      *)
        FORWARD+=("$1")
        shift
        ;;
    esac
  done
  # Stale objects/profraw/profdata from previous runs would mix into this
  # report; rebuild the coverage target cleanly for the requested scope.
  cargo llvm-cov clean --workspace >/dev/null 2>&1 || true
  cargo llvm-cov --no-report "${FORWARD[@]}" || exit $?
  EXTRA=()
  if [[ -n "$IGNORE_REGEX" ]]; then
    EXTRA=(--ignore-filename-regex "$IGNORE_REGEX")
  fi
  py -3 "$ROOT/scripts/llvm_cov_export_windows.py" \
    --target-dir "$ROOT/target/llvm-cov-target" \
    --output-path "$OUT_PATH" \
    "${EXTRA[@]}"
  exit $?
fi

# MSYS_NO_PATHCONV=1 preserves `/tests/`-style regex arguments verbatim in Git Bash
# (otherwise MSYS rewrites them to C:/Program Files/Git/tests/) and is scoped to
# the final cargo invocation so setup paths above still convert normally.
MSYS_NO_PATHCONV=1 exec cargo llvm-cov "$@"
