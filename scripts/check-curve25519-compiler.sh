#!/usr/bin/env bash
# deny.toml accepts RUSTSEC-2026-0620 (curve25519-dalek, AVX-512 backend) only
# for a stable compiler: 4.1.3 compiles that backend on nightly alone.
# scripts/check-curve25519-exception.sh checks what the repository pins. This
# checks the compiler and the flags a job is about to build with, whatever
# selected them, so run it in the job that builds, after its toolchain is
# selected and before the first cargo call.
set -euo pipefail

advisory="RUSTSEC-2026-0620"
failed=0
fail() {
  echo "error: $*" >&2
  failed=1
}

# The compiler cargo runs: RUSTC, then build.rustc from the environment, then
# the rustc on PATH, which under rustup follows RUSTUP_TOOLCHAIN, a directory
# override and rust-toolchain.toml, in that order.
rustc="${RUSTC:-${CARGO_BUILD_RUSTC:-rustc}}"
# (`tr` drops the carriage return a Windows build of rustc may end a line with.)
release="$("$rustc" -vV 2>/dev/null | tr -d '\r' | sed -n 's/^release: //p' || true)"
if [ -z "$release" ]; then
  fail "could not read the version of '$rustc'"
elif ! [[ "$release" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]]; then
  fail "this job builds with rustc $release; $advisory is accepted for stable releases only"
fi

# A backend chosen by hand through the flags cargo passes to rustc.
for name in $(compgen -e); do
  case "$name" in
    RUSTFLAGS | CARGO_ENCODED_RUSTFLAGS | CARGO_BUILD_RUSTFLAGS | CARGO_TARGET_*_RUSTFLAGS)
      if [[ "${!name}" == *curve25519_dalek_backend* ]]; then
        fail "$name selects a curve25519-dalek backend by hand"
      fi
      ;;
  esac
done

if [ "$failed" -ne 0 ]; then
  echo "Re-check $advisory for this build, then update deny.toml and the two check-curve25519 scripts." >&2
  exit 1
fi
echo "$advisory exception holds for this build: rustc $release, no backend chosen by hand."
