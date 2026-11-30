# Preserve issue/PR drafts and exact uncertain writes

Priority P1; effort L; risk MED; depends on none. Planned at ea56146fd17864f0303d2829d71c2fc6fbd2b0ea, November 30, 2026.

## Drift

`git diff --stat ea56146fd17864f0303d2829d71c2fc6fbd2b0ea..HEAD -- packages/ui`
Expected empty before starting. Read root guidance, packages/ui README and nearest scoped files. Current UI build and all 142 unit tests pass at planned SHA; native baseline build completed. No other agent edits UI. Use existing isolated task worktree b26f; do not create another worktree (managed app creation is unresponsive).

## Why / current state

Creation submission.ts keeps Input+request_id in useState; lost reply followed by reload loses the exact idempotency identity, although backend durably remembers submissions. NewIssue and NewPull keep edited title/body/metadata/template answers/comparison/draft settings only in React state. Discussion mutations.tsx asynchronously resolves qualified cross-repository links and freezes normalized body only in a ref. Persisting raw input before that normalization is insufficient: retry after rename/access change may send a different digest under the same UUID. FinishIssueCreation separately applies issue type and project additions after issue creation; reload must not create a second issue or silently abandon those settings.

Canonical examples: lib/submission-journal.ts fail-closed sessionStorage, exact-record remove, unknown-format retention; features/organizations/teams/commands.tsx account/ref-bound recovery and global feedback; features/projects/draft-storage.ts exact draft checkpoint clearing. RequestIdentity context in lib/api.ts supplies account identity; app/index.tsx wraps authenticated shell and keys it by teamAccount. Root feedback belongs outside repository Result so access loss does not hide local records.

Repository create.tsx swallows sessionStorage.setItem failure then POSTs; imports/index.tsx remember() catches storage failure and still starts import/fork. Fix first-slice checkpoint gaps too; never persist Git/OIDC/CSRF access tokens. Import exact non-secret request identity+fields must survive reload; token must be manually re-entered when required.

## Scope

Only packages/ui source/tests and README. No server/Rust/API shapes, lockfiles/dependencies, baseline inventories, instructions, or unrelated UI changes. Prefer canonical shared persistence/mutation ownership; expand lib/submission-journal kinds only if this actually reduces concepts. No arbitrary configuration options, wrapper stacks, compatibility aliases, unchecked casts/any/suppressions. Existing root user instructions apply.

## Steps

1. Add failing browser regressions for both issue and PR: edited unsubmitted draft reload, reply lost AFTER backend effect then reload BEFORE retry, exact UUID+normalized payload replay, one effect. Reuse tests/browser/discussion-creation.e2e.ts fixtures; existing lost-reply tests only retry in same mounted form.
2. Implement account/repository UUID/kind-bound draft persistence, with visible status/errors, explicit discard/export recovery, exact captured-draft cleanup after acknowledgement, and conservative malformed/future-format preservation. Include title/body/metadata, issue form answers/template identity/grant, issue type/projects, PR draft and exact base/head/fork IDs+expected comparison SHAs. Restore captured source intent, not current defaults. Use sessionStorage consistent with existing product; do not claim browser-tab-close persistence.
3. Persist exact prepared submission bytes and request ID BEFORE fetch effects; freeze qualified-reference resolution at a canonical shared mutation seam. Do not re-resolve retry after reload. Match account and repository identity before replay; never apply previous account result to active account. Store no CSRF/provider/access credentials. Restore uncertain command as locked, manually retryable even if comparison/permission reads change; unknown 401/403/404 remain uncertain. Only X-Crab-Write-Outcome=rejected permits explicit review and fresh request ID. A server error alone never means no write.
4. Ensure root-level account-scoped local recovery/export remains accessible after route changes or repository access loss/replacement. A same-name different-UUID repository cannot receive replay. Retain exact record if storage removal fails after successful acknowledgement. Do not overwrite unresolved writer or malformed state; report actionable recovery. Storage failure blocks HTTP but leaves visible editable/copyable input.
5. Preserve successful issue creation plus pending issue-type/project completion through reload. Reuse durable project command receipts. Avoid duplicating secondary effects; if unavailable, expose created issue and retained incomplete settings for explicit review, never report all settings saved or repeat creation.
6. Fail closed on repo create/import/fork recovery checkpoint write failure. Preserve non-secret original intent/UUID on unknown outcomes; do not suppress storage errors or persist tokens. Tests must prove zero POSTs when checkpoint fails, not just a message.
7. Run targeted unit/browser regressions, affected existing discussion-creation and related persistence tests, typecheck and formatting for changed files. Parent handles live RustFS/Kubernetes and production embedded UI rebuild after review. Commit only scoped UI files on current task branch; do not push or stage advisor-plans/other files.

## Commands

From checkout root: npm test --prefix packages/ui; npm run typecheck --prefix packages/ui; npm run test:browser --prefix packages/ui -- tests/browser/discussion-creation.e2e.ts --workers=1. Scripts verified in package.json. Browser config owns Vite port5175: inspect before use, never kill another owner's process. Existing dependencies present; missing tool => npm install --prefix packages/ui once/retry. Format only touched files using existing prettier, then check. Avoid production build during import executor Rust compile until parent coordinates, since embedded dist must stay frozen.

## Done / STOP

All focused regressions/typecheck/format pass; tests assert exact payload/reload/account fencing/zero effects on checkpoint failure. No stale record clobbering, no automatic replay, no secrets persisted, scope clean. Send exact commands/results plus limits; no claims of live verification from mocked browser tests.

STOP and report if scope needs server command/API changes, cannot preserve exact prepared payload, runtime contract differs, future/malformed record requires destructive deletion, or test/tooling fails twice. No partial silent recovery or weakening assertions. Reviewer independently reads complete changed modules/callers/siblings and reruns done criteria. Parent keeps index, integrates and pushes after review.
