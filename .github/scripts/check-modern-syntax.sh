#!/usr/bin/env bash
# Read-only developer syntax/deprecation checks, separate from the Rust gate.
set -euo pipefail
cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../.."
scratch=$(mktemp -d)
trap 'rm -rf -- "$scratch"' EXIT
python_bin=${PYTHON:-python3}
for tool in "$python_bin" node pwsh; do
    command -v "$tool" >/dev/null || { echo "Missing syntax-check runtime: $tool" >&2; exit 1; }
done

[[ $(node -p 'process.versions.node.split(".")[0]') == 22 ]] || {
    echo 'Script syntax checks require Node 22 for runtime compatibility.' >&2
    exit 1
}

# CI uses the independently published stable release asset SHA-256 digests.
# Local developers can use the same tools already on PATH, with no download.
if [[ ${1:-} == bootstrap && $# == 1 ]]; then
    [[ $(uname -s) == Linux && $(uname -m) == x86_64 ]] || {
        echo 'Bootstrap supports Linux x86-64; install the listed tools locally on other platforms.' >&2
        exit 1
    }
    mkdir "$scratch/bin" "$scratch/PSScriptAnalyzer"
    fetch() {
        local url=$1 hash=$2 archive=$3
        curl --proto '=https' --tlsv1.2 --fail --silent --show-error --location \
            --retry 2 --max-time 120 --output "$archive" "$url"
        printf '%s  %s\n' "$hash" "$archive" | sha256sum --check
    }
    unpack_tool() {
        local url=$1 hash=$2 member=$3 name=$4
        local archive="$scratch/$name.archive"
        fetch "$url" "$hash" "$archive"
        tar -xOf "$archive" "$member" > "$scratch/bin/$name"
        chmod 755 "$scratch/bin/$name"
    }
    unpack_tool https://github.com/astral-sh/ruff/releases/download/0.17.8/ruff-x86_64-unknown-linux-gnu.tar.gz \
        eb8f0373b712c82e328f85665d1db98ca3442c7e3a7bf6ba64bc9cbaaf94d5d5 \
        ruff-x86_64-unknown-linux-gnu/ruff ruff
    unpack_tool https://github.com/oxc-project/oxc/releases/download/oxlint_v1.99.0/oxlint-x86_64-unknown-linux-gnu.tar.gz \
        32fd71a9a1e134f194f773cb6fd7c606325aa949d99348a81c152ce0673c057b \
        oxlint-x86_64-unknown-linux-gnu oxlint
    unpack_tool https://github.com/koalaman/shellcheck/releases/download/v0.12.0/shellcheck-v0.12.0.linux.x86_64.tar.xz \
        28827970d4166f58329182a0593f506ea54b40e34f18414ff43392baff9dc754 \
        shellcheck-v0.12.0/shellcheck shellcheck
    unpack_tool https://github.com/rhysd/actionlint/releases/download/v1.7.12/actionlint_1.7.12_linux_amd64.tar.gz \
        8aca8db96f1b94770f1b0d72b6dddcb1ebb8123cb3712530b08cc387b349a3d8 \
        actionlint actionlint
    fetch https://github.com/PowerShell/PSScriptAnalyzer/releases/download/1.25.0/PSScriptAnalyzer.1.25.0.nupkg \
        14e634c828eb98efb9f40b2918ba90f139ed5eccdf663a2a747736d996995d60 \
        "$scratch/PSScriptAnalyzer.nupkg"
    unzip -q "$scratch/PSScriptAnalyzer.nupkg" -d "$scratch/PSScriptAnalyzer"
    export PATH="$scratch/bin:$PATH"
    export W2G_PSSA_MODULE="$scratch/PSScriptAnalyzer/PSScriptAnalyzer.psd1"
elif [[ $# != 0 ]]; then
    echo 'Usage: check-modern-syntax.sh [bootstrap]' >&2
    exit 2
fi

for tool in ruff oxlint shellcheck actionlint; do
    command -v "$tool" >/dev/null || { echo "Missing syntax-check tool: $tool" >&2; exit 1; }
done

# Explicit tracked lists include hidden CI/plugin paths. Never follow script symlinks.
tracked_files() {
    local name=$1 file
    shift
    git ls-files -z -- "$@" > "$scratch/files"
    mapfile -d '' -t "$name" < "$scratch/files"
    local -n sources="$name"
    (( ${#sources[@]} > 0 )) || { echo "No tracked sources: $name" >&2; exit 1; }
    for file in "${sources[@]}"; do
        [[ -f $file && ! -L $file ]] || { echo "Not a regular tracked source: $file" >&2; exit 1; }
    done
}
tracked_files python_files '*.py'
tracked_files js_files '*.js' '*.mjs' '*.cjs'
tracked_files shell_files '*.sh' '.githooks/pre-commit' '.githooks/commit-msg'
tracked_files ps_files '*.ps1'
tracked_files workflows '.github/workflows/*.yml' '.github/workflows/*.yaml'

ruff check --no-cache --config .ruff.toml -- "${python_files[@]}"
oxlint --config .oxlintrc.json --no-ignore --deny-warnings -- "${js_files[@]}"
for file in "${js_files[@]}"; do node --check -- "$file"; done
for file in "${shell_files[@]}"; do
    read -r shebang < "$file"
    case "$shebang" in
        '#!/bin/sh'|'#!/usr/bin/env sh')
            sh -n -- "$file"
            shellcheck --norc --shell sh --severity=warning -- "$file"
            ;;
        '#!/bin/bash'|'#!/usr/bin/env bash') bash -n -- "$file" ;;
        *) echo "Unsupported shell dialect: $file" >&2; exit 1 ;;
    esac
done
# Restrict ShellCheck to legacy substitutions, expr and test -a/-o.
shellcheck --norc --severity=style --include=SC2003,SC2006,SC2166 -- "${shell_files[@]}"
actionlint -pyflakes= -- "${workflows[@]}"

python_flags=(-I -B -W error::DeprecationWarning -W error::SyntaxWarning)
mkdir "$scratch/embedded"
"$python_bin" "${python_flags[@]}" .github/scripts/check-modern-python.py "$scratch/embedded" "${python_files[@]}"
pwsh -NoProfile -NonInteractive -File .github/scripts/check-modern-powershell.ps1 -EmbeddedDir "$scratch/embedded"

# Owned unit/stand-in entrypoints only; no native application or desktop input.
for test in test-modern-python.py test-benchmark-studio-native.py test-dev-check.py test-linux-ort.py test-linux-menu-action.py test-windows-desktop-guard.py test-windows-studio-guard.py test-windows-first-sync.py test-linux-active-vacuum-close.py test-windows-active-vacuum-close.py test-wayland-fractional-typography.py; do
    "$python_bin" "${python_flags[@]}" ".github/scripts/$test"
done
"$python_bin" "${python_flags[@]}" .github/scripts/smoke-windows-studio-minimized.py --self-test
bash .github/scripts/test-modern-linters.sh
echo 'Modern script syntax checks passed.'
