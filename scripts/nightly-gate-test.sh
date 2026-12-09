#!/usr/bin/env bash
# Tests for nightly-gate.sh. Run: scripts/nightly-gate-test.sh
set -uo pipefail

gate="$(dirname "$0")/nightly-gate.sh"
sha=aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa
other=bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb
failures=0

# run <id> <sha> <branch> <event> <status> <conclusion>
run() {
  jq -n --argjson id "$1" --arg sha "$2" --arg branch "$3" --arg event "$4" \
    --arg status "$5" --arg conclusion "$6" \
    '{id: $id, head_sha: $sha, head_branch: $branch, event: $event, status: $status,
      conclusion: (if $conclusion == "" then null else $conclusion end),
      html_url: "https://example.test/runs/\($id)"}'
}

runs() {
  jq -s '{total_count: length, workflow_runs: .}'
}

# expect <name> <ref> <expected prefix> < runs.json
expect() {
  local name=$1 ref=$2 want=$3 got status
  got=$("$gate" "$ref" "$sha")
  status=$?
  if [[ $status -eq 0 && "$got" == "$want"* ]]; then
    echo "ok   $name"
  else
    echo "FAIL $name: want '$want…' and exit 0, got '$got' and exit $status"
    failures=$((failures + 1))
  fi
}

main=refs/heads/main

runs < /dev/null | expect "no run" $main "skip: $sha has no Build run on main"

run 1 $sha main push completed success | runs | expect "green run" $main "build"

run 1 $sha main push in_progress "" | runs \
  | expect "running" $main "skip: Build run https://example.test/runs/1 of $sha is in_progress"

run 1 $sha main push queued "" | runs | expect "queued" $main "skip: Build run https://example.test/runs/1 of $sha is queued"

run 1 $sha main push completed failure | runs \
  | expect "red run" $main "skip: Build run https://example.test/runs/1 of $sha concluded failure"

run 1 $sha main push completed cancelled | runs | expect "cancelled" $main "skip: Build run https://example.test/runs/1 of $sha concluded cancelled"

{ run 1 $sha main push completed success; run 2 $sha main push completed failure; } | runs \
  | expect "newest run red" $main "skip: Build run https://example.test/runs/2"

{ run 2 $sha main push completed success; run 1 $sha main push completed failure; } | runs \
  | expect "newest run green, listed first" $main "build"

{ run 1 $sha main push completed success; run 2 $sha main push in_progress ""; } | runs \
  | expect "newest run still running" $main "skip: Build run https://example.test/runs/2 of $sha is in_progress"

run 1 $other main push completed success | runs | expect "green run of another commit" $main "skip: $sha has no Build run on main"

run 1 $sha feature push completed success | runs | expect "green on another branch" $main "skip: $sha has no Build run on main"

run 1 $sha main pull_request completed success | runs | expect "green pull_request run" $main "skip: $sha has no Build run on main"

run 1 $sha main workflow_dispatch completed success | runs | expect "green dispatch run" $main "skip: $sha has no Build run on main"

run 1 $sha main push completed success | runs \
  | expect "dispatched on a branch" refs/heads/feature "skip: the run started on refs/heads/feature, nightlies build main only"

# Malformed input must fail the step, not read as a skip.
for input in '{}' '{"message":"Bad credentials"}' 'not json'; do
  if printf '%s' "$input" | "$gate" $main $sha > /dev/null 2>&1; then
    echo "FAIL malformed input accepted: $input"
    failures=$((failures + 1))
  else
    echo "ok   malformed input rejected: $input"
  fi
done

if "$gate" $main < /dev/null > /dev/null 2>&1; then
  echo "FAIL missing sha accepted"
  failures=$((failures + 1))
else
  echo "ok   missing sha rejected"
fi

# nightly-release-gate.sh <event> <tag> < existing tags of the same commit
release_gate="$(dirname "$0")/nightly-release-gate.sh"
today=nightly-20261130-aaaaaaa
earlier=nightly-20261129-aaaaaaa

# release <name> <event> <existing tags> <expected prefix>
release() {
  local name=$1 event=$2 tags=$3 want=$4 got status
  got=$(printf '%s' "$tags" | "$release_gate" "$event" "$today")
  status=$?
  if [[ $status -eq 0 && "$got" == "$want"* ]]; then
    echo "ok   $name"
  else
    echo "FAIL $name: want '$want…' and exit 0, got '$got' and exit $status"
    failures=$((failures + 1))
  fi
}

release "schedule, no nightly yet" schedule "" "build"
release "schedule, nightly from an earlier day" schedule "$earlier" "skip: the commit already has a nightly: $earlier"
release "schedule, nightly from today" schedule "$today" "skip: the commit already has a nightly: $today"
release "dispatch, no nightly yet" workflow_dispatch "" "build"
release "dispatch, nightly from an earlier day" workflow_dispatch "$earlier" "build"
release "dispatch, today's tag taken" workflow_dispatch "$earlier"$'\n'"$today" "taken: $today is already published"

if "$release_gate" schedule < /dev/null > /dev/null 2>&1; then
  echo "FAIL release gate without a tag accepted"
  failures=$((failures + 1))
else
  echo "ok   release gate without a tag rejected"
fi

# Exercise the real resolver with the GitHub API and source-comparison command
# replaced at their process boundaries. Source comparisons have separate real-Git
# CLI tests; these cases verify that the entry point uses their decisions safely.
resolver="$(cd "$(dirname "$0")" && pwd)/nightly-resolve.sh"
catch_up_script="$(dirname "$resolver")/nightly-catch-up.sh"
scratch=$(mktemp -d)
trap 'rm -rf -- "$scratch"' EXIT
mkdir "$scratch/bin"
cat > "$scratch/bin/gh" <<'MOCK'
#!/usr/bin/env bash
case "$*" in
  *'/runs?'*) cat "$TEST_RUNS" ;;
  *'/releases?'*) cat "$TEST_RELEASES" ;;
  *'/releases/tags/'*) cat "$TEST_RELEASE_INFO"; exit "${TEST_RELEASE_API_STATUS:-0}" ;;
  'workflow run '*) printf '%s\n' "$*" >> "$TEST_DISPATCH_CALLS"; exit "${TEST_DISPATCH_STATUS:-0}" ;;
  *) echo "unexpected gh invocation: $*" >&2; exit 1 ;;
esac
MOCK
cat > "$scratch/bin/python3" <<'MOCK'
#!/usr/bin/env bash
printf '%s\n' "$*" >> "$TEST_SOURCE_CALLS"
echo "${TEST_SOURCE_DECISION:-build}"
exit "${TEST_SOURCE_STATUS:-0}"
MOCK
cat > "$scratch/bin/date" <<'MOCK'
#!/usr/bin/env bash
printf '%s\n' "$TEST_DATE"
MOCK
chmod +x "$scratch/bin/gh" "$scratch/bin/python3" "$scratch/bin/date"
export TEST_DATE=20261209
export TEST_RUNS="$scratch/gh-runs.json" TEST_RELEASES="$scratch/gh-releases.jsonl"
export TEST_SOURCE_CALLS="$scratch/source-calls.txt"
export TEST_SOURCE_DECISION=build TEST_SOURCE_STATUS=0
export REPO=example/okena GITHUB_OUTPUT="$scratch/output"
run 1 "$sha" main push completed success | runs > "$TEST_RUNS"
printf '' > "$TEST_RELEASES"

resolve() {
  local name=$1 mode=$2 want_status=$3 want_output=$4 want_calls=$5 status got calls
  : > "$GITHUB_OUTPUT"
  : > "$TEST_SOURCE_CALLS"
  (cd "$scratch" && PATH="$scratch/bin:$PATH" bash "$resolver" "$main" "$sha" "$mode") > "$scratch/log" 2>&1
  status=$?
  got=$(cat "$GITHUB_OUTPUT")
  if [[ "$want_output" == skip=false ]]; then
    want_output="skip=false"$'\n'"tag=nightly-${TEST_DATE}-${sha:0:7}"
  fi
  calls=$(wc -l < "$TEST_SOURCE_CALLS")
  if [[ "$status" -eq "$want_status" && "$got" == "$want_output" && "$calls" -eq "$want_calls" ]]; then
    echo "ok   $name"
  else
    echo "FAIL $name: status=$status output='$got' source_calls=$calls"
    cat "$scratch/log"
    failures=$((failures + 1))
  fi
}
resolve 'catch-up, changed main builds' automatic 0 'skip=false' 1
resolve 'manual force bypasses source gate' manual 0 'skip=false' 0
TEST_SOURCE_DECISION='skip: main has no application changes since latest nightly'
resolve 'automatic unchanged main skips' automatic 0 'skip=true' 1
resolve 'manual unchanged main still builds' manual 0 'skip=false' 0
TEST_SOURCE_STATUS=1
resolve 'source error fails instead of skipping' automatic 1 '' 1
TEST_SOURCE_STATUS=0
TEST_SOURCE_DECISION=unexpected
resolve 'unknown source result fails' automatic 1 '' 1
TEST_SOURCE_DECISION=build
printf '{"tag_name":"nightly-%s-aaaaaaa"}\n' "$TEST_DATE" > "$TEST_RELEASES"
resolve 'same-day collision fails before packaging' automatic 1 '' 1
resolve 'manual same-day collision also fails' manual 1 '' 0
printf '' > "$TEST_RELEASES"
run 2 "$sha" main push in_progress '' | runs > "$TEST_RUNS"
resolve 'catch-up waits for green exact main' automatic 0 'skip=true' 0
run 2 "$sha" main push completed failure | runs > "$TEST_RUNS"
resolve 'catch-up never builds failed main' automatic 0 'skip=true' 0
run 2 "$other" main push completed success | runs > "$TEST_RUNS"
resolve 'green release or older main cannot authorize another SHA' automatic 0 'skip=true' 0

# The release hook runs from default-branch code, including for a tag whose
# older Build workflow does not contain any catch-up implementation.
export TEST_RELEASE_INFO="$scratch/trigger-info.json" TEST_DISPATCH_CALLS="$scratch/dispatches"
export TEST_RELEASE_API_STATUS=0 TEST_DISPATCH_STATUS=0
check_catch_up() {
  local name=$1 tag=$2 want_status=$3 want_dispatch=$4 status got
  : > "$TEST_DISPATCH_CALLS"
  (cd "$scratch" && PATH="$scratch/bin:$PATH" bash "$catch_up_script" "$tag") > "$scratch/log" 2>&1
  status=$?
  got=$(cat "$TEST_DISPATCH_CALLS")
  if [[ ( "$status" -eq "$want_status" || ( "$want_status" -eq -1 && "$status" -ne 0 ) ) && "$got" == "$want_dispatch" ]]; then
    echo "ok   $name"
  else
    echo "FAIL $name: status=$status dispatch='$got'"
    cat "$scratch/log"
    failures=$((failures + 1))
  fi
}
printf '%s\n' '{"tag_name":"v0.47.2","draft":false,"prerelease":false,"published_at":"2026-12-09T12:00:00Z"}' > "$TEST_RELEASE_INFO"
check_catch_up 'stable release from any branch dispatches main, never tag' v0.47.2 0 'workflow run nightly.yml --repo example/okena --ref main -f catch_up=true'
check_catch_up 'version branch does not dispatch' v0.47 0 ''
check_catch_up 'beta tag does not dispatch' v0.47.2-beta.1 0 ''
printf '%s\n' '{"tag_name":"v0.47.2","draft":true,"prerelease":false}' > "$TEST_RELEASE_INFO"
check_catch_up 'draft does not dispatch' v0.47.2 0 ''
printf '%s\n' '{"tag_name":"v0.47.2","draft":false,"prerelease":true}' > "$TEST_RELEASE_INFO"
check_catch_up 'stable-looking prerelease does not dispatch' v0.47.2 0 ''
printf '%s\n' '{"tag_name":"v0.47.2","draft":false,"prerelease":false}' > "$TEST_RELEASE_INFO"
check_catch_up 'unpublished release fails' v0.47.2 -1 ''
printf '%s\n' '{}' > "$TEST_RELEASE_INFO"
check_catch_up 'malformed release response fails' v0.47.2 -1 ''
TEST_RELEASE_API_STATUS=1
check_catch_up 'failed release lookup cannot dispatch' v0.47.2 1 ''
TEST_RELEASE_API_STATUS=0
printf '%s\n' '{"tag_name":"v0.47.2","draft":false,"prerelease":false,"published_at":"2026-12-09T12:00:00Z"}' > "$TEST_RELEASE_INFO"
TEST_DISPATCH_STATUS=1
check_catch_up 'dispatch failure is visible for daily fallback' v0.47.2 1 'workflow run nightly.yml --repo example/okena --ref main -f catch_up=true'

if [[ $failures -ne 0 ]]; then
  echo "$failures failed"
  exit 1
fi
echo "all passed"
