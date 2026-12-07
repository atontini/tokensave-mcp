#!/usr/bin/env bash
# Prints `version_only=true` when the only change between two commits is the
# tokensave-mcp version in Cargo.toml and Cargo.lock, else `version_only=false`.
# Usage: version-only.sh <base> <head>
set -euo pipefail

base=${1:-}
head=${2:-HEAD}

no() { echo "version_only=false"; exit 0; }

# A push that creates a branch has an all-zero `before` SHA.
[[ -n "$base" && ! "$base" =~ ^0+$ ]] || no
git cat-file -e "$base^{commit}" 2>/dev/null || no
base=$(git merge-base "$base" "$head") || no

changed=$(git diff --name-only "$base" "$head" | sort)
[[ "$changed" == $'Cargo.lock\nCargo.toml' ]] || no

pkg_version() { git show "$1:Cargo.toml" | sed -n 's/^version = "\(.*\)"$/\1/p' | head -n1; }
old=$(pkg_version "$base")
new=$(pkg_version "$head")
[[ -n "$old" && -n "$new" && "$old" != "$new" ]] || no

# Apply the version bump to the base files; the result must match head exactly.
expected_toml=$(git show "$base:Cargo.toml" | sed "0,/^version = \"$old\"\$/s//version = \"$new\"/")
expected_lock=$(git show "$base:Cargo.lock" | sed "/^name = \"tokensave-mcp\"\$/{n;s/^version = \"$old\"\$/version = \"$new\"/}")
[[ "$expected_toml" == "$(git show "$head:Cargo.toml")" ]] || no
[[ "$expected_lock" == "$(git show "$head:Cargo.lock")" ]] || no

echo "version_only=true"
