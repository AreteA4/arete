#!/usr/bin/env bash
# deny.toml accepts RUSTSEC-2026-0620 (curve25519-dalek, AVX-512 backend) for
# one reviewed configuration only. This fails when that configuration changes
# or the review-by date in deny.toml has passed, so the exception is looked at
# again instead of covering something nobody reviewed. It reads what the
# repository pins; scripts/check-curve25519-compiler.sh checks the compiler a
# build job really uses.
set -euo pipefail

cd "$(dirname "$0")/.."

advisory="RUSTSEC-2026-0620"
reviewed="4.1.3"
failed=0
fail() {
  echo "error: $*" >&2
  failed=1
}

if ! grep -q "id = \"$advisory\"" deny.toml; then
  fail "deny.toml no longer accepts $advisory: remove the two check-curve25519 scripts and their workflow steps"
fi

review_by="$(sed -n "s/^ *# $advisory review-by: \([0-9]\{4\}-[0-9]\{2\}-[0-9]\{2\}\)\$/\1/p" deny.toml)"
if [ -z "$review_by" ]; then
  fail "deny.toml has no '# $advisory review-by: YYYY-MM-DD' line"
elif [[ "$(date -u +%F)" > "$review_by" ]]; then
  # The date is the last day (UTC) the exception holds.
  fail "the $advisory exception was due for review by $review_by"
fi

mapfile -t lockfiles < <(git ls-files 'Cargo.lock' '*/Cargo.lock')
if [ "${#lockfiles[@]}" -eq 0 ]; then
  fail "no tracked Cargo.lock found"
fi
for lockfile in "${lockfiles[@]}"; do
  while IFS= read -r version; do
    if [ "$version" != "$reviewed" ]; then
      fail "$lockfile resolves curve25519-dalek $version; the exception was reviewed for $reviewed only"
    fi
  done < <(awk '/^name = "curve25519-dalek"$/ { getline; gsub(/^version = "|"$/, ""); print }' "$lockfile")
done

channel="$(sed -n 's/^channel = "\(.*\)"$/\1/p' rust-toolchain.toml)"
if ! [[ "$channel" =~ ^[0-9]+\.[0-9]+(\.[0-9]+)?$ ]]; then
  fail "rust-toolchain.toml pins '$channel'; the exception was reviewed for a numbered stable release"
fi

status=0
flags="$(git grep -n 'curve25519_dalek_backend' -- . ':!deny.toml' ':!scripts/check-curve25519-*.sh')" || status=$?
case "$status" in
  0) fail "a curve25519-dalek backend is selected by hand:"$'\n'"$flags" ;;
  1) ;;
  *) fail "could not search the tracked files for a backend override" ;;
esac

# A workflow or script that names its own toolchain builds with a compiler
# rust-toolchain.toml does not pin. This finds the usual ways of writing a
# nightly one; the compiler script catches the rest where the build runs.
nightly='\+nightly|toolchain[^[:alnum:]]{0,4}nightly|rustup[^;&|]*[[:space:]]nightly|RUSTUP_TOOLCHAIN[^[:alnum:]]{0,4}nightly|channel[^[:alnum:]]{0,4}nightly|nightly-[0-9]{4}-'
status=0
selected="$(git grep -n -i -E "$nightly" -- .github scripts '*.sh' 'rust-toolchain*' '*/rust-toolchain*' ':!scripts/check-curve25519-*.sh')" || status=$?
case "$status" in
  0) fail "a workflow or script selects a nightly toolchain:"$'\n'"$selected" ;;
  1) ;;
  *) fail "could not search the workflows and scripts for a toolchain override" ;;
esac

# A tracked cargo config can name the compiler too (`build.rustc`), and the
# compiler script, which reads the environment, would not see it.
status=0
compiler="$(git grep -n -E '^[[:space:]]*rustc[[:space:]]*=' -- '.cargo/config*' '*/.cargo/config*')" || status=$?
case "$status" in
  0) fail "a cargo config names its own compiler:"$'\n'"$compiler" ;;
  1) ;;
  *) fail "could not search the cargo configs for a compiler override" ;;
esac

if [ "$failed" -ne 0 ]; then
  echo "Re-check $advisory against the new configuration, then update deny.toml and the two check-curve25519 scripts." >&2
  exit 1
fi
echo "$advisory exception holds: curve25519-dalek $reviewed in ${#lockfiles[@]} lockfiles, toolchain $channel, review by $review_by."
