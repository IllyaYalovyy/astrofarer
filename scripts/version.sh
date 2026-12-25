# Reads Astrofarer's version. Sourced by the scripts that check and set it.
# shellcheck shell=bash

fail() {
    echo "$*" >&2
    exit 1
}

# file PATH [REVISION]: prints a file of a revision, or of the working tree.
file() {
    if [[ -n "${2:-}" ]]; then git show "$2:$1"; else cat "$1"; fi
}

# manifest_version [REVISION]
manifest_version() {
    file Cargo.toml "${1:-}" |
        awk -F'"' '/^\[/ { in_package = $0 == "[package]" } in_package && /^version = / { print $2 }'
}

# locked_version [REVISION]
locked_version() {
    file Cargo.lock "${1:-}" |
        awk -F'"' 'found { print $2; found = 0 } $0 == "name = \"astrofarer\"" { found = 1 }'
}

require_version() {
    [[ "$1" =~ ^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)$ ]] ||
        fail "Expected a major.minor.patch version, got '$1'."
}

# increased_part OLD NEW: prints major, minor or patch, or nothing if NEW is not newer.
increased_part() {
    local -a before after
    IFS=. read -ra before <<<"$1"
    IFS=. read -ra after <<<"$2"
    local parts=(major minor patch) i
    for i in 0 1 2; do
        if ((after[i] > before[i])); then echo "${parts[i]}"; fi
        if ((after[i] != before[i])); then return; fi
    done
}
