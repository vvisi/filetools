#!/usr/bin/env bash
set -Eeuo pipefail

usage() {
    echo 'Usage: bash ./package.sh [all|windows|linux|macos|nsis|portable]'
    echo 'The default target builds packages for the current operating system.'
}

if (( $# > 1 )); then
    usage >&2
    exit 2
fi

repo_root="$(cd -- "$(dirname -- "$0")" && pwd -P)"
target="all"
if (( $# == 1 )); then
    target="$1"
fi

run_windows_package() {
    local release_script="$repo_root/scripts/package-release.ps1"
    if [[ ! -f "$release_script" ]]; then
        echo "Windows release script not found: $release_script" >&2
        exit 1
    fi

    local release_script_argument
    case "$(uname -s)" in
        MINGW*|MSYS*|CYGWIN*)
            command -v cygpath >/dev/null 2>&1 || { echo 'cygpath is required for Git Bash or MSYS.' >&2; exit 1; }
            release_script_argument="$(cygpath -w "$release_script")"
            ;;
        Linux*)
            if [[ ! -r /proc/sys/kernel/osrelease ]] || ! grep -qi microsoft /proc/sys/kernel/osrelease; then
                echo 'Windows packaging is supported from Git Bash, MSYS, or WSL.' >&2
                exit 1
            fi
            command -v wslpath >/dev/null 2>&1 || { echo 'wslpath is required when packaging from WSL.' >&2; exit 1; }
            release_script_argument="$(wslpath -w "$release_script")"
            ;;
        *)
            echo 'Windows packaging is supported from Git Bash, MSYS, or WSL.' >&2
            exit 1
            ;;
    esac

    local powershell_command=""
    for candidate in powershell.exe pwsh.exe; do
        if command -v "$candidate" >/dev/null 2>&1; then
            powershell_command="$candidate"
            break
        fi
    done
    if [[ -z "$powershell_command" ]]; then
        echo 'Windows PowerShell was not found.' >&2
        exit 1
    fi

    local package_target="All"
    case "$target" in
        nsis) package_target="Nsis" ;;
        portable) package_target="Portable" ;;
    esac

    "$powershell_command" -NoLogo -NoProfile -ExecutionPolicy Bypass -File "$release_script_argument" -Target "$package_target"
}

case "$target" in
    -h|--help)
        usage
        exit 0
        ;;
    all)
        pnpm package:release
        ;;
    windows|nsis|portable)
        run_windows_package
        ;;
    linux)
        [[ "$(uname -s)" == "Linux" ]] || { echo 'Linux packages must be built on Linux.' >&2; exit 1; }
        pnpm package:release
        ;;
    macos)
        pnpm package:release --macos
        ;;
    *)
        echo "Unsupported target: $target" >&2
        usage >&2
        exit 2
        ;;
esac

echo "Packaging completed. Artifacts: $repo_root/artifacts/release"
