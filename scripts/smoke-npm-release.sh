#!/usr/bin/env bash
set -euo pipefail

platform=$1
version=$2
artifacts="$(pwd)/dist/artifacts"
scratch=$(mktemp -d)
trap 'rm -rf "$scratch"' EXIT

for manager in npm bun; do
  mkdir "$scratch/$manager"
  (
    cd "$scratch/$manager"
    printf '{"private":true}\n' > package.json
    "$manager" install --ignore-scripts "$artifacts/lost-saint-svelint-$version.tgz" \
      "$artifacts/lost-saint-svelint-$platform-$version.tgz"
    if [[ "$manager" == npm ]]; then
      cli=(npm exec --offline -- svelint)
    else
      cli=(bun x --bun --no-install svelint)
    fi
    [[ $("${cli[@]}" --version) == "svelint $version" ]]
    printf '<p>Hello</p>\n' > Clean.svelte
    printf '{@html unsafe}\n' > LintError.svelte
    printf '{"rules":{"svelte/no-at-html-tags":"error"}}\n' > svelint.config.json
    "${cli[@]}" lint Clean.svelte
    status=0
    "${cli[@]}" lint LintError.svelte --json > diagnostics.json || status=$?
    [[ "$status" == 1 ]]
    node -e 'if (!require("./diagnostics.json").some(({rule}) => rule === "svelte/no-at-html-tags")) process.exit(1)'
  )
done
