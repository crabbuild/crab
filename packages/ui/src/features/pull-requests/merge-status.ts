import type { Repository } from "@/lib/api";
import type { BranchPreview } from "./branch-update";
import type { PullRequest } from "./model";
import { behindBase } from "./merge-methods";
import { branch } from "./presentation";
import { checkFailed, waitingForChecks } from "./required-checks";

type NextStep = {
  hint: string;
  action: string;
  target?: "checks" | "files" | "threads" | "queue" | "pulls";
};

export type MergeStatus = NextStep & {
  label: string;
  tone:
    | "merged"
    | "closed"
    | "draft"
    | "pending"
    | "ready"
    | "blocked"
    | "muted";
};

// Use the same priority in the list preview and detail page. Navigation
// leaves writes and tip revalidation to the review and merge controls.
export function mergeStatusSummary(
  pull: PullRequest,
  repo: Pick<Repository, "archived">,
  comparison: BranchPreview,
): MergeStatus {
  const { conflict, parent, baseError, checkingBase, preview, stackParent } =
    comparison;
  const base = branch(pull.base_ref);
  if (pull.state === "merged")
    return {
      label: "Merged · Merge details",
      tone: "merged",
      hint: pull.merge
        ? `Merged into ${base}.`
        : `Merged on GitHub into ${base}.`,
      action: "Back to pulls",
      target: "pulls",
    };
  if (pull.state === "closed")
    return {
      label: "Closed · Merge status",
      tone: "closed",
      hint: "Reopen this pull request to resume review.",
      action: "Back to pulls",
      target: "pulls",
    };
  if (repo.archived && !pull.merge_pending)
    return {
      label: "Archived · Merge status",
      tone: "muted",
      hint: "This repository is read-only.",
      action: "View details",
    };
  if (pull.draft)
    return {
      label: "Draft · Merge requirements",
      tone: "draft",
      hint: "Mark ready for review before merging.",
      action: pull.can_manage ? "Draft options" : "View details",
    };
  if (pull.merge_pending)
    return {
      label: "Merge pending",
      tone: "pending",
      hint: "Check the outcome before retrying.",
      action: "View merge",
    };
  if (pull.merge_queued)
    return {
      label: "In merge queue",
      tone: "pending",
      hint: `The queue tests changes against the latest ${base}.`,
      action: "View queue",
      target: "queue",
    };
  if (!pull.branches_available)
    return {
      label: "Cannot merge",
      tone: "blocked",
      hint: "A source or target branch is missing.",
      action: "View details",
    };
  if (conflict === "conflict") {
    const files = preview.data?.conflicts;
    return {
      label: "Merge conflicts",
      tone: "blocked",
      hint: files?.length
        ? `Conflict in ${files[0].path}${files.length > 1 ? ` and ${files.length - 1} more` : ""}`
        : "Resolve conflicts in Git and push the updated branch.",
      action: "View conflicts",
    };
  }
  if (conflict === "changed" || conflict === "unknown")
    return {
      label: "Review comparison",
      tone: "muted",
      hint:
        conflict === "changed"
          ? "Branch tips changed. Refresh before merging."
          : "Could not check for conflicts. Refresh the comparison.",
      action: "View details",
    };
  if (conflict === "checking" || checkingBase)
    return {
      label: "Checking for conflicts",
      tone: "pending",
      hint: `Comparing changes with ${base}.`,
      action: "View details",
    };
  if (parent || baseError)
    return {
      label: "Review base branch",
      tone: "muted",
      hint: parent
        ? `#${parent.pull} merged into ${branch(parent.base_ref)}. This PR still targets ${base}.`
        : `Could not verify the parent of ${base}.`,
      action: "Review target",
    };
  const req = pull.merge_requirements;
  if (req.satisfied && pull.merge_queue_required)
    return {
      label: "Merge queue required",
      tone: "pending",
      hint: `Changes to ${base} must go through the queue.`,
      action: "Queue options",
    };
  if (pull.head_repository && !pull.can_update_branch && pull.can_merge)
    return {
      label: "Merge requirements met",
      tone: "muted",
      hint: "A writer on the fork can check and resolve conflicts.",
      action: "Review merge",
    };
  if (
    req.satisfied &&
    (!req.linear_history_required || pull.merge_methods.length > 0)
  ) {
    if (
      pull.merge_methods.length === 1 &&
      pull.merge_methods[0] === "fast_forward" &&
      behindBase(pull, comparison)
    )
      return {
        label: "Update required",
        tone: "blocked",
        hint: `Fast-forward requires the latest commit on ${base}.`,
        action: "View requirements",
      };
    if (stackParent)
      return {
        label: "Stacked change",
        tone: "muted",
        hint: `Review #${stackParent} first. Merging here only updates ${base}.`,
        action: "Review target",
      };
    return {
      label: "Ready to merge",
      tone: "ready",
      hint: `All requirements met for ${base}.`,
      action: pull.can_merge ? "Review merge" : "View details",
    };
  }
  return { label: "Merging blocked", tone: "blocked", ...blocker(pull, base) };
}

function blocker(pull: PullRequest, base: string): NextStep {
  const req = pull.merge_requirements;
  const failure = req.checks.find(checkFailed);
  if (failure)
    return {
      hint: `${failure.context} failed on this revision.`,
      action: "View checks",
      target: "checks",
    };
  if (req.unresolved_conversations)
    return {
      hint: "Resolve the outstanding review threads.",
      action: "View threads",
      target: "threads",
    };
  if (req.head_up_to_date === false)
    return {
      hint: `The source branch is behind ${base}.`,
      action: "View requirements",
    };
  if (req.changes_requested)
    return {
      hint: "A reviewer requested changes.",
      action: "View changes",
      target: "files",
    };
  const missing = req.required_approvals - req.approvals;
  if (missing > 0) {
    const review = pull.can_decide && pull.review_counts_for_merge !== false;
    return {
      hint: `${missing} approval${missing === 1 ? "" : "s"} still needed.`,
      action: review ? "Start review" : "View requirements",
      target: review ? "files" : undefined,
    };
  }
  if (waitingForChecks(req.checks))
    return {
      hint: "Waiting for required checks.",
      action: "View checks",
      target: "checks",
    };
  if (req.last_push_approval === "pending")
    return {
      hint: "The latest push needs an independent approval.",
      action: "View requirements",
    };
  if (req.last_push_approval === "pusher_unavailable")
    return {
      hint: "The latest push could not be attributed.",
      action: "View requirements",
    };
  if (req.updates_restricted)
    return {
      hint: `A ruleset restricts updates to ${base}.`,
      action: "View requirements",
    };
  return { hint: `Review the rules for ${base}.`, action: "View requirements" };
}
