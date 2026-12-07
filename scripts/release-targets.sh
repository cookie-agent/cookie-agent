#!/usr/bin/env bash
# Prints, as GitHub step outputs, which of a release's platforms have their
# archive in a directory: `target-flags` (`--target=<triple>` for each, for
# `dist build --artifacts=global` and `dist host`, so the installers,
# checksums, and manifest cover only those) and `missing` (the triples
# without one, space-separated). Fails when none has, or when the x86_64
# Linux archive is missing: it is the one the release's secret scan checks.
#
# Usage: scripts/release-targets.sh <dist-manifest.json> <directory>
#
# The manifest is dist's plan (`dist plan` or `dist manifest`), whose
# `executable-zip` artifacts name every platform's archive.
set -euo pipefail

manifest="$1"
dir="$2"
flags=()
missing=()
while IFS=$'\t' read -r name triples; do
    if [[ -f "$dir/$name" ]]; then
        for triple in $triples; do
            flags+=("--target=$triple")
        done
    else
        missing+=($triples)
    fi
done < <(jq -r '.artifacts | to_entries[] | select(.value.kind == "executable-zip")
    | [.key, (.value.target_triples | join(" "))] | @tsv' "$manifest")

if ((${#flags[@]} == 0)); then
    echo "no platform's archive is in $dir" >&2
    exit 1
fi
if [[ ! " ${flags[*]} " == *" --target=x86_64-unknown-linux-gnu "* ]]; then
    echo "the x86_64-unknown-linux-gnu archive, which the secret scan checks, is missing" >&2
    exit 1
fi
echo "target-flags=${flags[*]}"
echo "missing=${missing[*]}"
