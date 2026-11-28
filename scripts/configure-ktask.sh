#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
command -v jq >/dev/null

ktask_args=(--json --project "$PWD" --actor-kind ai --actor codex)
ktask "${ktask_args[@]}" init --check-command './scripts/check.sh' --check-timeout-ms 3600000 --check-before-task on
delivery_version=$(ktask "${ktask_args[@]}" delivery | jq -er '.data.delivery.version')
ktask "${ktask_args[@]}" delivery --mode direct --remote origin --base main --if-version "$delivery_version"
lens_version=$(ktask "${ktask_args[@]}" lens list | jq -r '.data.lenses[] | select(.name == "correctness") | .version')
lens_guard=()
if [[ -n "$lens_version" ]]; then
    lens_guard=(--if-version "$lens_version")
fi
ktask "${ktask_args[@]}" lens save correctness --scope project "${lens_guard[@]}" \
    --description 'Behavior, data safety, and reproducible evidence.' \
    --instructions 'Read CONTRIBUTING.md and the relevant TESTING.md cases. Independently inspect the final diff against the goal and criteria. Trace the real event and action target, state, persistence, and UI. Challenge evidence and report missing coverage without claiming unperformed tests passed. For file operations examine overwrite, cancellation, partial failure, metadata, symlinks, and source preservation as relevant. Report concrete defects with evidence; keep findings proportional to the change.'
current_lenses=$(ktask "${ktask_args[@]}" lens list | jq -er '.data.defaults | join(",")')
ktask "${ktask_args[@]}" lens defaults --set correctness simplicity --if-current "$current_lenses"
ktask "${ktask_args[@]}" profile effective
ktask "${ktask_args[@]}" checks
