#!/bin/bash
# Runs the Linux-only Actions tests one at a time. Arguments: binary, label, test names (default: all).
set -u
binary=$1; label=$2; shift 2
out=$HOME/results/$label; mkdir -p "$out"
export RUST_MIN_STACK=8388608 RUST_BACKTRACE=1
tests=("$@")
if [ ${#tests[@]} -eq 0 ]; then
  a=api::actions::tests::
  tests=(
    ${a}signed_http_dispatch_checks_out_the_pushed_commit_and_runs_node
    ${a}signed_http_dispatch_streams_a_large_checkout
    ${a}push_runs_without_dispatch_and_recovers_after_a_lost_notification
    ${a}push_filters_use_net_changes_even_after_an_intermediate_edit
    ${a}trusted_branch_runs_two_commits_but_refuses_workflow_changes
    ${a}pull_open_runs_only_the_approved_two_parent_merge
    ${a}base_push_runs_its_own_plan_and_refreshes_the_open_pull_request
    ${a}artifact_moves_between_isolated_jobs_and_downloads_as_an_authorized_zip
    ${a}artifact_context_uses_the_admitted_attempt_and_fresh_runner_temp
    ${a}signed_rerun_checks_out_retained_commit_and_keeps_attempt_artifacts_separate
    ${a}cache_saves_after_success_and_restores_across_jobs_and_attempts
    ${a}merge_group_runs_exact_candidates_and_rebuilds_after_removal
    ${a}priority_change_cancels_a_live_group_and_tests_the_promoted_commit
  )
  tests+=($("$binary" --list --ignored 2>/dev/null | sed -n 's/^\(cells::watchdog.*host_stops_sandbox.*\): test$/\1/p'))
fi
: > "$out/summary"
for t in "${tests[@]}"; do
  start=$(date +%s)
  timeout 900 "$binary" --ignored --exact "$t" --nocapture --test-threads=1 > "$out/${t##*::}.log" 2>&1
  code=$?
  grep -q "test result: ok. 1 passed" "$out/${t##*::}.log" || [ $code -ne 0 ] || code=not-run
  left=$(docker ps -aq | wc -l)
  echo "$(date +%T) exit=$code seconds=$(( $(date +%s) - start )) containers_left=$left ${t##*::}" | tee -a "$out/summary"
done
echo finished >> "$out/summary"
