#!/usr/bin/env bash
# Every check that CI's lint job runs. `lint/run.sh --fix` applies the automatic fixes first.
set -uo pipefail
cd "$(dirname "$0")/.."

sources=(benchmark chip_database crates demo docs examples python tools)
python=(uv run --no-sync)
failed=()

check() {
    echo "== $1"
    "${@:2}" || failed+=("$1")
}

crates_that_skip_the_lint_table() {
    ! grep -L -zP '\[lints\]\nworkspace = true' crates/*/Cargo.toml | grep .
}

cargo_doc() {
    RUSTDOCFLAGS="-D warnings" cargo doc --quiet --no-deps --document-private-items --locked "$@"
}

uv sync --quiet --inexact --no-install-project --locked --extra cli --group lint || exit 1

if [[ "${1:-}" == --fix ]]; then
    cargo clippy --fix --allow-dirty --allow-staged --workspace --all-targets --locked
    cargo fmt --all
    "${python[@]}" ruff check --fix .
    "${python[@]}" ruff format .
fi

check "lint table" crates_that_skip_the_lint_table
check "rustfmt" cargo fmt --all --check
check "ruff format" "${python[@]}" ruff format --check .
check "ruff" "${python[@]}" ruff check .
check "ast-grep rule tests" "${python[@]}" ast-grep test --skip-snapshot-tests
check "ast-grep" "${python[@]}" ast-grep scan "${sources[@]}"
check "ty" "${python[@]}" ty check
check "clippy" cargo clippy --workspace --all-targets --locked -- -D warnings
check "rustdoc" cargo_doc --workspace --exclude eisenjoch-python
check "rustdoc eisenjoch-python" cargo_doc --package eisenjoch-python

if ((${#failed[@]})); then
    printf 'Failed: %s\n' "${failed[*]}" >&2
    exit 1
fi
