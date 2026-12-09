#!/usr/bin/env bash
# Resolve a nightly of the exact run-start main commit. Both scheduled and
# post-release runs compare application inputs; a manual run can force a rebuild.
# Requires REPO and GITHUB_OUTPUT, and the gh CLI's normal authentication.
# Usage: bash scripts/nightly-resolve.sh <ref> <sha> <automatic|manual>
set -euo pipefail

if [[ $# -ne 3 || ( "$3" != automatic && "$3" != manual ) ]]; then
  echo 'usage: nightly-resolve.sh <ref> <sha> <automatic|manual>' >&2
  exit 2
fi
ref=$1
sha=$2
mode=$3
script_dir=$(dirname "$0")

skip() {
  echo "::notice::No nightly, ${1#skip: }"
  echo 'skip=true' >> "$GITHUB_OUTPUT"
}

gh api "repos/$REPO/actions/workflows/build.yml/runs?head_sha=$sha&per_page=100" > runs.json
decision=$("$script_dir/nightly-gate.sh" "$ref" "$sha" < runs.json)
if [[ "$decision" != build ]]; then
  skip "$decision"
  exit 0
fi

tag="nightly-$(date -u +%Y%m%d)-${sha:0:7}"
gh api --paginate "repos/$REPO/releases?per_page=100" --jq '.[]' > releases.jsonl
if [[ "$mode" == automatic ]]; then
  decision=$(python3 "$script_dir/nightly-source-gate.py" "$sha" < releases.jsonl)
  if [[ "$decision" == skip:* ]]; then
    skip "$decision"
    exit 0
  elif [[ "$decision" != build ]]; then
    echo "::error::Unexpected nightly source decision: $decision"
    exit 1
  fi
fi

# Source comparison handles automatic deduplication. Reuse the release gate
# solely for immutable tag collisions, including draft/incomplete releases.
# shellcheck disable=SC2016
jq -r --arg suffix "-${sha:0:7}" \
  'select(.tag_name | startswith("nightly-") and endswith($suffix)) | .tag_name' \
  releases.jsonl > existing.txt
decision=$("$script_dir/nightly-release-gate.sh" workflow_dispatch "$tag" < existing.txt)
if [[ "$decision" != build ]]; then
  echo "::error::${decision#taken: }"
  exit 1
fi
echo 'skip=false' >> "$GITHUB_OUTPUT"
echo "tag=$tag" >> "$GITHUB_OUTPUT"
