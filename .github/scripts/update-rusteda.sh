#!/usr/bin/env bash
# Usage: update-rusteda.sh EISENJOCH FORKS
set -euo pipefail

eisenjoch=$(realpath "$1")
mkdir -p "$2"
forks=$(realpath "$2")
owner=https://github.com/KelvinChung2000
upstream=https://github.com/lab-emi

merge_upstream() {
  local name=$1
  git clone --quiet "$owner/$name.git" "$forks/$name"
  git -C "$forks/$name" fetch --quiet "$upstream/$name.git" main
  echo "$name: $(git -C "$forks/$name" rev-list --count HEAD..FETCH_HEAD) new upstream commits"
  if ! git -C "$forks/$name" merge --no-edit FETCH_HEAD; then
    echo "::error::$name conflicts with upstream in $(git -C "$forks/$name" diff --name-only --diff-filter=U | xargs). Merge upstream main into the fork by hand."
    exit 1
  fi
}

pin() {
  local manifest=$1 name=$2 revision
  revision=$(git -C "$forks/$name" rev-parse HEAD)
  sed -i -E "s|($owner/$name\.git\", rev = \")[0-9a-f]{40}\"|\1$revision\"|" "$manifest"
  if ! grep -qF "$owner/$name.git\", rev = \"$revision\"" "$manifest"; then
    echo "::error::$manifest does not pin $name by revision. Give the dependency a full rev."
    exit 1
  fi
}

update_lock() {
  local directory=$1
  shift
  CARGO_NET_GIT_FETCH_WITH_CLI=true \
    GIT_CONFIG_COUNT=2 \
    GIT_CONFIG_KEY_0="url.file://$forks/RustEDA-Common.insteadOf" \
    GIT_CONFIG_VALUE_0="$owner/RustEDA-Common.git" \
    GIT_CONFIG_KEY_1="url.file://$forks/RustSTA.insteadOf" \
    GIT_CONFIG_VALUE_1="$owner/RustSTA.git" \
    cargo update --manifest-path "$directory/Cargo.toml" --recursive "$@"
}

merge_upstream RustEDA-Common
merge_upstream RustSTA

pin "$forks/RustSTA/Cargo.toml" RustEDA-Common
if ! git -C "$forks/RustSTA" diff --quiet; then
  update_lock "$forks/RustSTA" rusteda-core
  git -C "$forks/RustSTA" commit --quiet --all --message "build: follow RustEDA-Common main"
fi

pin "$eisenjoch/crates/eisenjoch/Cargo.toml" RustEDA-Common
pin "$eisenjoch/crates/eisenjoch/Cargo.toml" RustSTA
if git -C "$eisenjoch" diff --quiet; then
  echo "outdated=false" >> "$GITHUB_OUTPUT"
else
  update_lock "$eisenjoch" ruststa rusteda-core
  echo "outdated=true" >> "$GITHUB_OUTPUT"
fi
