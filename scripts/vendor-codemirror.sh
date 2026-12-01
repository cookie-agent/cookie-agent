#!/usr/bin/env bash
# Builds crates/web/assets/vendor/codemirror.min.mjs, the CodeMirror 6
# bundle of the page's editors (docs/site/specs/file-browsing.md section
# 7.6.1), from the pinned packages and the wrapper module in
# crates/web/assets/vendor/codemirror/, with its license notices beside it.
# Run it by hand when the versions change; it needs Node. The build and CI
# use the committed file.
set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd)"
source="$root/crates/web/assets/vendor/codemirror"
out="$root/crates/web/assets/vendor"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
cp "$source/package.json" "$source/package-lock.json" "$source/editor.mjs" "$work/"
cd "$work"
npm ci --no-audit --no-fund
npx esbuild editor.mjs --bundle --format=esm --minify --legal-comments=none \
    --target=es2020 --outfile="$out/codemirror.min.mjs"
{
    echo "The CodeMirror 6 bundle of the page (codemirror.min.mjs) holds these"
    echo "packages, each under the MIT license:"
    echo
    for package in node_modules/@codemirror/* node_modules/@lezer/* node_modules/@marijn/* \
        node_modules/crelt node_modules/style-mod node_modules/w3c-keyname; do
        [ -f "$package/package.json" ] || continue
        name="$(node -p "require('./$package/package.json').name")"
        version="$(node -p "require('./$package/package.json').version")"
        echo "- $name $version"
    done
    echo
    cat node_modules/@codemirror/state/LICENSE
} > "$out/codemirror-LICENSE.txt"
echo "wrote $out/codemirror.min.mjs ($(wc -c < "$out/codemirror.min.mjs") bytes)"
