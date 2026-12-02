#!/usr/bin/env bash
# Decides, once nightly-gate.sh said `build`, whether the run publishes <tag>.
#
#   nightly-release-gate.sh <event> <tag> < existing-tags
#
# existing-tags lists the nightly release tags of the same commit, one per line.
# Prints `build`; `skip: <reason>` when a scheduled run's commit already has a
# nightly; `taken: <reason>` when <tag> itself exists, so publishing would fail
# after the build. A dispatch rebuilds a commit with a nightly from another day.
# Exits non-zero only on bad arguments.
set -euo pipefail

if [[ $# -ne 2 ]]; then
  echo "usage: nightly-release-gate.sh <event> <tag> < existing-tags" >&2
  exit 2
fi
event=$1
tag=$2
existing=$(grep -v '^$' || true)

if [[ -n "$existing" && "$event" == schedule ]]; then
  echo "skip: the commit already has a nightly: $(paste -sd ' ' <<< "$existing")"
elif grep -qxF "$tag" <<< "$existing"; then
  echo "taken: $tag is already published; delete that release to rebuild it today"
else
  echo build
fi
