#!/usr/bin/env bash
# Prove the configured linter rules accept modern code and reject legacy code.
set -euo pipefail
cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../.."
fixture=$(mktemp -d)
trap 'rm -rf -- "$fixture"' EXIT

expect_rule() {
    local rule=$1
    shift
    if "$@" >"$fixture/result" 2>&1; then
        echo "Expected rejection by $rule" >&2
        exit 1
    fi
    if ! grep -Fq -- "$rule" "$fixture/result"; then
        cat "$fixture/result" >&2
        exit 1
    fi
}

printf 'items: list[int] = []\n' >"$fixture/sample.py"
ruff_check=(ruff check --no-cache --config .ruff.toml -- "$fixture/sample.py")
"${ruff_check[@]}"
printf 'from typing import List\nitems: List[int] = []\n' >"$fixture/sample.py"
expect_rule UP006 "${ruff_check[@]}"

printf 'const values = [1]; console.log(values);\n' >"$fixture/sample.mjs"
oxlint_check=(oxlint --config .oxlintrc.json --no-ignore --deny-warnings -- "$fixture/sample.mjs")
"${oxlint_check[@]}"
node --check -- "$fixture/sample.mjs"
printf 'var values = [1]; console.log(values);\n' >"$fixture/sample.mjs"
expect_rule no-var "${oxlint_check[@]}"
printf 'const value = ;\n' >"$fixture/sample.mjs"
expect_rule SyntaxError node --check -- "$fixture/sample.mjs"

printf '%s\n' '#!/bin/sh' 'value=$(printf "%s" ok)' 'printf "%s\n" "$value"' >"$fixture/sample.sh"
shellcheck_check=(shellcheck --norc --severity=style --include=SC2003,SC2006,SC2166 -- "$fixture/sample.sh")
"${shellcheck_check[@]}"
printf '%s\n' '#!/bin/sh' 'value=`printf "%s" ok`' 'printf "%s\n" "$value"' >"$fixture/sample.sh"
expect_rule SC2006 "${shellcheck_check[@]}"

cat >"$fixture/workflow.yml" <<'YAML'
name: syntax fixture
on: push
jobs:
  check:
    runs-on: ubuntu-24.04
    steps:
      - run: echo "result=ok" >> "$GITHUB_OUTPUT"
YAML
actionlint -pyflakes= -- "$fixture/workflow.yml"
cat >"$fixture/workflow.yml" <<'YAML'
name: syntax fixture
on: push
jobs:
  check:
    runs-on: ubuntu-24.04
    steps:
      - run: echo "::set-output name=result::ok"
YAML
expect_rule set-output actionlint -pyflakes= -- "$fixture/workflow.yml"

# The disabled runtime must not reach tool installation or the linters in either mode.
mkdir "$fixture/bin"
printf '#!/bin/sh\nprintf "24\n"\n' >"$fixture/bin/node"
chmod 755 "$fixture/bin/node"
checker=.github/scripts/check-modern-syntax.sh
expect_rule 'require Node 22' env PATH="$fixture/bin:$PATH" bash "$checker"
expect_rule 'require Node 22' env PATH="$fixture/bin:$PATH" bash "$checker" bootstrap
echo 'Modern lint positive and negative fixtures passed.'
