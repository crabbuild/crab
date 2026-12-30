# Recover drafts and uncertain submissions

Keep the browser tab open. Saved work belongs to the original account and
target in that tab. Export anything you need before closing it. **Discarding
local data cannot cancel a server write.**

## When the reply never arrives

Suppose the server creates an issue just as the connection drops. The browser
cannot tell whether the write succeeded. Retrying with a fresh request ID
could create a second issue.

```mermaid
sequenceDiagram
    participant UI as Issue form
    participant Tab as Tab storage
    participant API as Crab Server
    UI->>Tab: Save request ID and exact body
    UI->>API: Create issue
    API--xUI: Reply lost
    UI->>Tab: Restore after reload
    Tab-->>UI: Original request, locked
    Note over UI: Wait for manual retry
    UI->>API: Same ID and body
    API-->>UI: Confirm original issue
    UI->>Tab: Clear matching submission
```

If the initial save fails, keep the input available and block the send.
A later permission error leaves the outcome uncertain. See the
[interrupted submission tests](../tests/browser/issue-modal-recovery.e2e.ts).
Credential issuance has [separate rules](#credentials).

## Request identity

- Bind repository state to the catalog UUID. Pass the repository to
  `useMutation` and `null` for account or organization commands.
- Raw file, branch, upload, settings and release writers set
  `X-Crab-Repository-Id` directly. Keep the original UUID on `repository_changed`.
- Key the repository subtree by UUID. A reused owner/name must never inherit
  an editor, queued command or draft.
- Check the current sign-in, target and editor before accepting a response.
  Ignore stale navigation, session refresh and secret display. Ignoring a
  response cannot undo a server effect.

## Actions

After closing a tab, open **Actions** with the same account and browser
profile. **Check submission** uses the saved ID to find the accepted run.
Only the original tab keeps the inputs for **Retry submission**.
For a lost rerun reply, check the latest attempt. If it has not advanced,
retry in the original tab with the same option. **Re-run jobs** and
**Re-run failed jobs** use separate submission IDs.
See [manual workflows](../../../server/docs/checks.md#browse-native-runs).

## Crab Agent conversations

Repository admins can open [Agent profiles](../../../crates/crab-server/docs/repository-apis.md#restrict-agent-profiles)
from the conversation list. Removing a profile closes its sessions
permanently. After a lost reply, choose **Check saved profiles** to read
the latest selection. If another admin changed it, review the checkboxes
again before saving.

Return to **Agents** with the same account. Opening a conversation or
returning to its tab checks access again. If the live stream skips an event,
cuts off mid-message or closes without data, Crab tries twice to read from
the last complete event. Keep-alives during quiet commands preserve the
retry budget. If the server is busy, the same two retries respect the delay
it requests, up to a minute. **Reconnect** loads the saved history
again. Neither action resends a prompt or an answer.

If status or history is temporarily unavailable, choose **Reconnect**
when service resumes. Crab resets the Agent panel, clears unsent drafts
and checks access again before showing private history. The repository
page stays open. If access stays unavailable after an upgrade,
ask an operator whether the agent profile changed. Even with the same
profile name, Crab cannot continue a turn with different tools.

**Starting conversation** means Crab accepted the request and is delivering
it to the session. **Queued for a worker** means the session has saved
the turn. You can choose **Stop** in either state. Stopping ends access
to the conversation, including earlier turns.

For a file you attached, expand **Saved attachment** to see the text
Crab supplied at the start of the conversation. **Show escaped text**
reveals whitespace and control characters. The citation links to the
original commit. Opening the saved text makes no new file or model request.
Starting a new conversation after the branch moves leaves this file behind.

In Develop, expand a directory in **Tool activity** to see the paths Crab
returned at that workspace revision. **More available** means the agent
can request another page, even if this one has no eligible paths.
Opening a saved page does not use a tool attempt. After edits, the agent
must restart the listing to see the new revision.

On a phone, open **Conversations** to check other sessions. Press Escape,
close the list or select the current session to keep your unsent draft
and return to the same view. Opening **All conversations** or a different
session discards unsent text. Crab keeps that text only in the open tab.

If Crab asks you to shorten a prompt, edit the draft in place. Long runs
of quotes, backslashes or line breaks take extra space when sent. The
composer checks both the text and its encoded size before sending.

If a submission is unconfirmed, choose **Check submission** in the original
tab. If the server is busy, wait for the buttons to become available.
Crab never resends a prompt when that wait ends. A new conversation
opens only when the receipt matches your saved submission ID. For a
follow-up or answer, look for the saved message. Use **Retry original
request** only to send the same input with the same ID. A new request
can incur another charge.

**Limits** reports the cost of saved model responses. If a turn stops,
check which step failed before starting another conversation.

| What you see | What to do |
| --- | --- |
| An amount may be held | Crab stopped before sending this request. Ask an operator to check the budget hold. |
| An unconfirmed amount | The provider may have received the request. The amount is the most it could cost. Ask an operator to check the provider record. Deleting the conversation cannot refund the reservation. |
| Crab saved the response but could not confirm the budget update | Choose **Resume from checkpoint** when available. Crab retries the budget update and reuses the saved response. Later model requests can incur new charges. |

From an issue, choose **Ask Crab Agent** or **Implement with Agent**.
Review **Issue text the model can read** before sending. Comments and
issue attachments are excluded. To add guidance from the repository,
[attach one file](../../../crates/crab-server/docs/repository-apis.md#attach-a-source)
and review both excerpts. If the issue changed, check any unconfirmed
submission first. Then reopen the issue to start a conversation with
its current text. An edit after approval leaves **Check publication**
available for the original proposal.

Open **Limits** to see how long the conversation lasts. The default is
ten minutes. After submission the tab shows the exact expiry in local
time. Waiting for you, reviewing changes and resuming all use the same
deadline. If a turn times out in the worker queue, choose **Resume from
checkpoint** when available. This uses the remaining budget.

At expiry the tab hides the conversation, private changes
and title. Stopping or deleting a session prompts other open tabs in the
same browser to recheck access. Other browsers learn about revocation on
their next authorized read.

## Crab Agent publication

Expand a file under **Tool activity** to check the exact text Pi read
at that revision. **Show escaped text** makes line endings visible.
An excerpt shows byte positions starting at one. Saved reads stay tied
to their original revision when later edits change the same file.
Use **Changes** for the complete current proposal.

If **Changes** fails to load, choose **Retry**. Large edits can arrive
in two responses. The browser discards incomplete or mismatched versions
and keeps preview and approval unavailable until the full review loads.
Use **Exact contents** to check both versions, including line endings.

For a multi-file review, open **Jump to…** and choose a file or the draft
pull request. Use the arrow keys and Enter to move keyboard focus there.
The menu uses the loaded review. It neither approves the changes nor
fetches the files again.

For a large change, the review may show the full text in separate
**Before** and **After** boxes. Focus a box to scroll with the keyboard.
Check the byte counts and **Exact contents** for blank lines or whitespace.
An empty file has zero bytes. **File absent** means that version has no
file at that path.

For a larger source file, tell Develop which line to read and which unique
passage to replace. It can change only passages it read at the current
revision. The browser checks the complete compressed contents before
enabling approval. Files up to 64 KiB must also fit the
[encoded review limits](../../../crates/crab-server/docs/repository-apis.md#edit-a-passage).

Before publishing, you can ask Develop to undo one or more edits in a
follow-up. Restored files disappear from the diff. If all edits are
undone, the review closes and the conversation stays open for follow-ups.
The earlier approval checkbox no longer applies.

Check **Offline commands** for results from the reviewed revision. An
earlier pass becomes outdated after an edit or import. **View last
outdated result** opens the original output in **Tool activity** without
running the command again. On a phone, choose **Review changes** to
return to the diff. Your unsent follow-up stays in the composer.

If the base moved before approval or the proposed branch already exists,
choose **Start a new Develop conversation**. The empty composer refreshes
the original branch. Check the commit before sending. If the branch was
deleted, select another one. Attach any issue or source again and review
the new diff. The original conversation and branches stay unchanged.

Keep the original tab and reopen the Develop session. Before publishing,
the browser saves the approval ID for this account, repository, session
and revision. It stores no diff, prompt or PR text. Once the server shows
the approved request, the conversation owns recovery across tabs.

1. Choose **Check publication** to look up existing receipts. Reloading
   never approves, publishes or retries.
2. Open the published commit and draft if available. If either result is
   still unconfirmed, check again before retrying. A retry can start missing
   work and trigger workflows or notifications. If the destination exists,
   check for a receipt before starting over. The original request can
   still finish even if the first check finds nothing.
3. With the original base, review the proposal and explicitly retry the
   missing step. If the base moved, check for the original draft first.
   Use **Review current branch comparison** to inspect a new comparison
   before opening a separate PR.

See [review private changes](../../../crates/crab-server/docs/repository-apis.md#review-private-text-changes)
for receipt states and terminal rejections.

## Issues and pull requests

Open **Saved discussion drafts and submissions** above repository content,
including after access loss. Export unreadable records before explicit discard.

| State | What to do |
| --- | --- |
| Editable draft | Review restored template answers, milestone and metadata. Review changed PR commits explicitly. Fork drafts retain the original fork. |
| Interrupted preparation without saved bytes | Resume editing. HTTP could not have started. |
| Prepared request with no reply | Recover the locked body and request ID manually. Only confirmed rejection permits review and a new submission. |
| Issue created with unfinished settings | Check the current type and project membership. Retry only missing settings against the created issue. |
| Transferred issue | Export or discard remaining selections. Recovery cannot apply them to a moved target. |

Every comparison link has a pull request draft of its own, named after the
branches in the link. Opening one never shows the branches or text of another.
A draft starts with the first edit, not with the template that the page fills
in or with branches picked only to compare. Reload and Back keep picked
branches. **Open saved draft** returns to the link.

The header modal and full form share the account and repository record.
**Create more** waits for confirmed creation and completion or explicit
discard of remaining settings. Reload asks for review before retrying.

For comments and state changes, **Retry original action** preserves the first
intent across metadata refreshes and pull request tabs. Newer text stays
unsent. State changes require an explicit rejection marker before release.
Archiving keeps drafts available. Hidden responses cannot move the conversation.

### Attachments

Creation pages and the issue modal save the manifest with its Markdown
placeholder. Restored uploads require the original file and a manual retry.
Expired or collected IDs stay retired. Comment, edit and review drafts stay in memory.

1. Keep the same in-memory owner through hashing, typing and acknowledgements.
   Rotate it only after a successful durable reset, even when copying text.
2. Replace a placeholder only on Ready for the current manifest and only
   while that placeholder still exists.
3. Wait for owned uploads before preparing a new command. Never change an
   existing uncertain command.

## Repository creation, imports and forks

Save the destination, request ID and original fields before sending.
Import tokens stay out of storage and exports. Re-enter them when needed.
Changing the organization or job URL cannot redirect a saved request.

| Import status | Available action |
| --- | --- |
| Unknown, timed out or denied | Keep the original. A missing status cannot authorize a different import. |
| Queued, running, interrupted or failed, with a current ref map | Cancel to abandon the job and clean up server artifacts. |
| Legacy digest only | Export the request and keep its status link for [offline inspection](../../../server/docs/repository-apis.md#legacy-imports-and-offline-unpublished-retirement). A Git upgrade cannot reconstruct the ref map. |
| Server confirms `abandoned` | **Review a new import** archives the original locally. Submitting the new form allocates a fresh UUID. |

### Import storage

- Format 2 holds one current and one abandoned request within 288 KiB total.
  Before another archive, export or discard the existing local copy.
- Read format 1 without rewriting it. Explicit save or archive wraps the
  unchanged body, account, organization and source UUID. Malformed or
  unknown data blocks writes and remains exportable.
- Clear only the matching current UUID on acknowledgement. Preserve newer
  requests and the archive. Local removal leaves the server job, root and payloads intact.
- Organization links open import status. Personal archives link to authenticated JSON.

### Fork branch copy and update

**Saved fork submission** allows retry or export after reload, changed refs or
access loss. The Copy dialog links there. Failed cleanup keeps recovery available.

- Save destination and upstream UUIDs, branch, tips and request ID before HTTP.
  The server checks the captured upstream even after reparenting.
- Reuse the ID for retry. Give a later update a new ID even when a branch
  reset produces identical tips. Save no credentials.
- Export unreadable records and discard only if the raw bytes still match.
  A prior attempt might have committed.

## Team, project and access changes

**Saved team drafts** and **Saved project drafts** remain above route content
after access loss. Export each record independently. Discard only matching
bytes. Resume through the original UUID and revision. Drafts grant no access.

| Change | Preserve on conflict or missing confirmation |
| --- | --- |
| Branch protection | Repository UUID, exact rules and expected version. Refresh shows current rules separately. Export or explicitly discard the locked proposal. |
| Team access | Original organization, catalog revision and grants. Reload for comparison. Discard before starting a new edit. |
| Member or OIDC group access | Account, repository and catalog revision. Inspect current membership or export after access loss. |
| Projects | Keep the command provider above route loading. Retain the original account, target, version and payload through retry or cancellation. |

### Identity groups

Choose between syncing existing members and managed enrollment. Save consent
separately from team name changes under the account, organization and team.

- Freeze the ID, version, consent or unlink generation and request bytes.
  Offer manual retry and export. Only a matching permanent `applied` or
  `no_effect` response settles the change. There is no cancellation.
- Keep the applied binding, revision and time visible during diagnostic
  outages. Owners can inspect desired revisions, pending work and failures.
  Unavailable diagnostics leave completion unknown.
- **Retry saved projection** keeps the original group, generation and projection
  revision. A superseded result settles only that attempt. Keep consent and
  the original target unchanged.

## Releases

**Saved release work** allows recovery above repository routes after access
loss. A server receipt cannot rediscover a discarded local ID.

| Action | Recovery |
| --- | --- |
| **Save draft** or **Publish release** | Keep the ref and captured commit. Choose explicitly if the ref moved. Retry only the original ID and bytes. |
| Edit a numbered release | Restore editable text only at the saved version. Keep the original version and exact conditional PATCH for comparison or export. |
| **Compare current release** | Read current values without sending PATCH. Matching values cannot prove which earlier request succeeded. |

Clear only matching records on success. Autosave checks the original bytes
to protect newer edits. If saving fails, export the in-memory proposal before
reload or close. Discard cannot stop a late PATCH.

### Release assets

1. Before HTTP, save each UUID, expected version, name, effective type,
   size and SHA-256 in order. File bytes stay in memory.
2. After reload, reselect the original files and retry explicitly. A mismatch
   sends nothing. Keep the original positive version even if the release changed.
3. After native preparation, writer details list unfinished IDs, names and
   versions even without local storage. Cancel or remove using those exact
   IDs and freshly reviewed negative versions, including before POST arrives.

### Upload workers

Repository files, attachments and release assets share a same-origin
[hashing worker](../src/lib/file-identity.worker.ts). It reads one stream
at a time and computes SHA-256 incrementally with `@noble/hashes`.
Cancellation terminates the worker. Ignore late results. Manifests and
exports exclude binary data, credentials, CSRF tokens and grant URLs.

For [folder uploads](browsing.md#upload-files-and-folders), reselect the
original files or folders in **Saved file command**. The browser checks
paths, sizes, hashes and the exact commit request before retrying.
Interrupted LFS uploads restart from the beginning.

Release assets retain their separate 512 MiB limit. Verify peak memory,
cancellation and Content Security Policy with a 512 MiB release asset
and the paired production build.

## Credentials

**Saved credential request** keeps one unresolved personal token request and
one S3 key request per account in this tab. Save the public input, UUID and
original sign-in before HTTP. Never replay issuance or retrieve a lost secret.

- Copy the secret before leaving the form or changing sign-in. It exists
  only in memory. The checkpoint remains until **Done** or explicit discard.
- After signing in again to the same account, inspect or cancel/revoke using
  the original request. Missing status cannot stop a delayed POST. Cancellation can.
- Inventory lists unfinished IDs separately from active credentials. Use
  **Cancel or revoke** on the exact ID even without a local record. Activation
  can race the displayed state. No secret or original request needs reconstruction.
- Missing inventory means uninitialized. Disabling the S3 listener blocks
  new key issuance while preserving inspection, cancellation and revocation.

You can export unreadable records outside profile settings. **Local discard
does not revoke a credential.**

[Back to the UI README](../README.md)
