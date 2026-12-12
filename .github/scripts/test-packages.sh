#!/usr/bin/env bash
# Print the Cargo package arguments for the tests of the given crates.
#
# Takes crate directories under `crates/`, as `ci-changes.sh` reports them in
# `test_crates`, and selects those crates and every workspace crate that
# depends on them through normal or build dependencies. Crates that only
# dev-depend on them are left out: Clippy still compiles their tests, and the
# merge queue runs the whole workspace. Without arguments, or when no
# directory names a workspace crate, selects the whole workspace.
set -euo pipefail

if (($# == 0)); then
    echo --workspace
    exit
fi

packages=$(cargo metadata --locked --no-deps --format-version 1 |
    jq -r --args '
        [.packages[] | {
            name,
            dir: (.manifest_path | [splits("[/\\\\]")] | .[-2]),
            deps: [.dependencies[] | select(.kind != "dev") | .name],
        }] as $packages
        | def dependents($names):
            ($names + [$packages[] | select(any(.deps[]; IN($names[]))) | .name] | unique) as $next
            | if $next == $names then $names else dependents($next) end;
        dependents([$packages[] | select(IN(.dir; $ARGS.positional[])) | .name] | unique)
        | map("-p \(.)")
        | join(" ")
    ' "$@")
# Crates that no longer exist, such as a deleted crate, select nothing.
echo "${packages:---workspace}"
