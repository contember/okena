#!/usr/bin/env bash
# Called from the default branch after a successful tag push Build workflow.
# GITHUB_TOKEN can explicitly trigger workflow_dispatch. A release branch never
# chooses the workflow or ref to execute; the target is always main.
set -euo pipefail

if [[ $# -ne 1 ]]; then
  echo 'usage: nightly-catch-up.sh <release tag>' >&2
  exit 2
fi
tag=$1
# Version branches and beta tags must not start catch-up checks. The release API
# remains authoritative, even for a stable-looking tag marked as a prerelease.
if [[ ! "$tag" =~ ^v[0-9]+\.[0-9]+\.[0-9]+(\+[0-9A-Za-z.-]+)?$ ]]; then
  echo '::notice::No nightly catch-up for a non-stable tag'
  exit 0
fi
gh api "repos/$REPO/releases/tags/$tag" > trigger-release.json
# shellcheck disable=SC2016
decision=$(jq -r --arg tag "$tag" '
  if type != "object" or .tag_name != $tag
     or (.draft | type) != "boolean" or (.prerelease | type) != "boolean"
  then error("not the expected release response")
  elif .draft or .prerelease then "skip"
  elif (.published_at | type) != "string" or .published_at == ""
  then error("release is not published")
  else "catch-up" end
' trigger-release.json)
if [[ "$decision" == skip ]]; then
  echo '::notice::No nightly catch-up for a draft or prerelease'
  exit 0
fi
gh workflow run nightly.yml --repo "$REPO" --ref main -f catch_up=true
