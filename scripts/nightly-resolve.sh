#!/usr/bin/env bash
# Resolve a nightly of the exact run-start main commit. Scheduled and
# post-release (catch-up) runs are automatic: they compare application inputs
# and skip quietly when there is nothing to publish. A plain manual dispatch
# forces a rebuild and fails loudly when it cannot publish.
# Requires REPO and GITHUB_OUTPUT, and the gh CLI's normal authentication.
# Usage: bash scripts/nightly-resolve.sh <ref> <sha> <event> <catch_up>
set -euo pipefail

if [[ $# -ne 4 ]]; then
  echo 'usage: nightly-resolve.sh <ref> <sha> <event> <catch_up>' >&2
  exit 2
fi
ref=$1
sha=$2
case "$3:$4" in
  schedule:*) mode=automatic ;;
  workflow_dispatch:true) mode=automatic ;;
  workflow_dispatch:false | workflow_dispatch:) mode=manual ;;
  *)
    echo "nightly-resolve.sh: unexpected event '$3' with catch_up '$4'" >&2
    exit 2
    ;;
esac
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

# Release tags are immutable, so publishing today's tag again would fail after
# the build. An automatic run reaches this when today's nightly of this commit
# is incomplete or main went back to it; there is nothing it can publish today.
taken=$(jq -r --arg tag "$tag" 'select(.tag_name == $tag) | .tag_name' releases.jsonl)
if [[ -n "$taken" ]]; then
  if [[ "$mode" == automatic ]]; then
    skip "skip: $tag is already published"
    exit 0
  fi
  echo "::error::$tag is already published; delete that release to rebuild it today"
  exit 1
fi
echo 'skip=false' >> "$GITHUB_OUTPUT"
echo "tag=$tag" >> "$GITHUB_OUTPUT"
