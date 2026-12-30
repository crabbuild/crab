# Managed Lance snapshots

This preview attaches one exact Git-backed Lance revision and publishes
private appends over that parent. Use a disposable private repository.
Keep production rollout blocked on the [qualification gates](../../../crab/docs/architecture/lancedb-enterprise-plan.md#phase-1-prove-review-and-safe-publication).
Existing Git, LFS and Crab files remain available to repository readers.
An attachment cannot restrict access to their history.

## Inventory a trusted local table

1. Quiesce the source writer. Work in a read-only local copy under the
   source owner's control. Use the [qualification environment](../../../crab/docs/architecture/crab-datasets-lance.md#reproduce-the-measurements)
   with the pinned Lance client. Do not open untrusted tables in the
   operator process. The server opens its own copy in the isolated reader.
2. From the checkout root, set `ROOT` to the selected table directory
   and `REPOSITORY` to the destination UUID. Replace the version, key
   and actor labels with the reviewed inputs.

   ```sh
   python -B crates/crab-server/examples/lance_inventory.py "$ROOT" \
     --repository "$REPOSITORY" --version 3 --key id \
     --writer importer --reader reviewer
   ```

3. Retain the report privately. It includes sampled keys, source file
   names and operator-supplied ownership labels. Labels are declarations.
   They never grant access. Compare schema, exact row count, samples and
   SHA-256s with the original client. Run the same command with
   `--expect-manifest "$DIGEST"` to recheck the pin before cutover.
4. On `incomplete`, save stdout outside the source tree in a private
   file. Restore the named dependency from the same snapshot. Repeat
   step 2 with `--resume "$CHECKPOINT"` pointing to that file. The
   command rechecks the repository, version, key, single writer, readers
   and manifest. It hashes previously observed objects again so a restore
   cannot silently replace their contents. A changed pin or object needs
   fresh review.
5. Proceed only on `attachable`. Inventory stops at 1024 dependencies or
   1 GiB of local object bytes per version. A checkpoint is limited to
   1 MiB. The server independently checks the pin and supported format.
   Keep the old source read-only until both clients agree on sample keys
   and judged queries at the same pin. For rollback, stop new reservations,
   settle outstanding receipts and revoke new grants before restoring the
   original writer.

## Attach and append

Start at `/api/repos/{owner}/{name}/datasets/lance` as a repository
administrator. Use a browser session. Send the usual origin, CSRF and
`x-crab-repository-id` headers on writes. All paths below are relative
to this URL. See [the live fixture](../../../crab/scripts/e2e/managed_lance.py)
for the exact request sequence and [the handlers](../src/api/datasets/lance/managed/mod.rs)
for the authorization boundary.

1. Call `GET /commit?rev={sha}&config={config}&split={split}`. Keep the
   returned `scope` unchanged, including repository UUID, ownership epoch
   and placement generation. Verify the table version and manifest digest.
2. `POST /managed` with the fields below. Save the returned digest. Use
   a fresh request UUID for each distinct plan, including an append over
   a previously attached table. Repeat the exact plan to recover a lost
   reservation response.
3. For an append, `PUT /managed/{id}/parts/{index}` with raw bytes.
   Number parts from zero in bytewise ascending relative path order, then
   in file order. `GET /managed/{id}` returns `entry.uploaded` as a bit
   mask, least significant bit first. Resume missing positions only.
4. `POST /managed/{id}` with `{"action":"seal"}`. The worker checks the
   parent and replays exactly one append. Any unreferenced or missing
   dependency fails validation. A sealed upload is still private.
5. Send `{"action":"publish"}` to that same endpoint. The normal file
   command checks branch policy and the expected parent. Only a confirmed
   command can activate the receipt in the repository ledger. Git records
   a small review marker under `.crab/lance/`. Copying, deleting or
   replacing a marker cannot create, change or revoke a grant.
6. Read the receipt's exact commit with `POST /managed/{id}/rows` and
   `{"commit":"<sha>","offset":0,"length":10}`. Expect `commit`, `total`
   and `rows`. Decode large integers losslessly. Compare the parent
   attachment and the child after branch motion. To roll back, direct
   consumers back to the retained parent attachment and remove child grants.
7. For another append, keep the same table UUID, branch, scope and split.
   Use the prior receipt's commit as `parent`, the published Lance version
   as `version` and that manifest's SHA-256. Supply only new files. Crab
   resolves the chain through retained receipts in one ledger read.
   Intermediate manifests must fit in a single part of at most 1 MiB.
   A grant on a child permits its full logical contents, including inherited
   rows. It does not grant direct access to an earlier snapshot.

| Plan field | Contract |
| --- | --- |
| `scope` | Exact scope from step 1 |
| `request_id`, `table` | Distinct nonzero UUIDs for the operation and logical table |
| `parent`, `branch` | Full lowercase Git SHA-1 and `refs/heads/…` |
| `config`, `split` | Exact parent split names |
| `version`, `manifest_sha256` | Positive parent version as a number and lowercase SHA-256 of the manifest file |
| `files` | Empty object for read-only attachment. For an append, map each new relative path to an ordered array of `{"bytes":n,"sha256":"<hex>"}` parts. Each part is 4 MiB except the last in each file. |

## Table permissions

Administrators read `GET /managed/tables/{table_uuid}/grants` and PUT the
same document with a replacement `grants` array. Each element has an
`identity` with `issuer` and `subject` and a nonempty array of `rights`
drawn from `select`, `insert`, `update` and `delete`. Keep `scope`, `table`
and `revision` unchanged. A concurrent replacement returns 409. Read the
latest policy before retrying. Each accepted change records its actor
and revision in the Repository Cell.

A table grant covers all versions of that UUID. An empty list revokes
table rights. Separate snapshot grants still apply. Membership and token
ceilings always apply. Table grants do not authorize Git publication,
storage access or administration. Reissue grants after a move or transfer.

## Recovery and permissions

- Reader access requires repository read permission and an explicit
  snapshot grant, table select grant or current administrator access. The initiating admin
  replaces grants with `{"action":"readers","readers":[{"issuer":"…","subject":"…"}]}`.
  An empty list revokes all explicit readers. The preview exposes up to
  eight grants and 100 rows per request. It offers no raw object, export,
  compute or maintenance grant.
- On startup and each new ownership epoch or placement generation, the
  publication worker reconciles published and uncertain appends in parent
  order even when dataset preparation is disabled.
  The storage mover must first preserve the repository UUID, Cell, Git
  capsule receipts and private part keys. Install the destination in the
  catalog with a higher generation. Crab checks the copied receipt against
  the original prefix in the frozen command and verifies the exact ref
  transaction. It reads evidence only at the destination, without repairing
  Git records. It also checks the length and SHA-256 of every part before
  activating the receipt.
- Inspect `entry.scope` for the verified destination. `entry.plan.scope`
  and the intent digest remain unchanged. A scope change clears reader
  grants. A current admin can grant access again. Reattach Git-only pins
  with a new request ID. Start new uploads in the destination scope.
- A missing receipt or part leaves the original intent pinned. Restore
  the missing evidence and wait for a retry, or send `{"action":"recover"}`
  as a current administrator. An admin row request can also settle the
  chain before reading. Recovery never updates a Git ref. Only the
  original writer in the original scope can retry an uncertain publish.
  A same-parent contender still sealed after a 409 can be aborted.
- `{"action":"abort"}` is safe to repeat before publication starts.
  Uploads and seals expire after 24 hours. Wait another 24 hours after
  abort or expiry. Check `reclaimable` in the status response and verify
  the digest before deleting anything. `{"action":"reclaim","digest":"<digest>"}`
  removes only that intent's part keys. Retry the same cleanup after an
  interruption. Published, attached and uncertain entries cannot be swept.
- Administrators can page through `GET /managed?after=0`. Pass the returned
  `next` as `after` until null. Each page holds up to 32 request IDs in
  reservation order. IDs remain available for replay after reclaim.
- A repository can reserve or retain 256 MiB. Each plan admits up to 32
  parts and each overlay up to 32 ancestors. The first successful write
  converts the old single ledger into indexed records atomically. Drain
  old writers before upgrading. Restoring the pre-upgrade backup is
  required before running a version that reads only the single ledger.

## Storage budget

One new part costs one conditional PUT and up to one verification GET,
excluding retries. Confirmed replays check the request digest without
touching the object. A 64 MiB data file and two small metadata files
need 18 parts. A 100 MiB file and two small files need 27. Each scan
charges the entire part on a cache miss against the shared 16 MiB read
limit. It never lists the bucket. Parent reads and ordinary Git
publication add their existing costs. Reclaim uses at most one DELETE
per planned part per attempt.

Startup and scope changes page through 32 intents per Cell query. A failed
pass retries after 15 seconds. Each server polls one queue page per settled
repository every 15 seconds (5,760 Cell queries per day when idle). No
object GET or LIST is needed for an empty queue on an active Cell. At a new placement, each Git proof needs two
GETs for a terminal receipt and commit marker. A missing terminal receipt
adds one GET for the intent. A missing marker adds one GET for the
coordinator. Verification adds one GET per retained part, up to 256 MiB
per repository. A 64 MiB file with two small dependencies adds 18 GETs. Verified entries skip further part GETs. An uncertain publication stays in
the queue until its proof arrives, even on the original placement.

## Write private tables with Lance Namespace

Set the REST client's URI to
`/api/repos/{owner}/{name}/datasets/lance/{repository_uuid}/managed`
on the Crab Server origin. Pass a two-component table ID (configuration,
split). The [Python qualification](../../../crab/scripts/e2e/managed_namespace.py)
shows the headers and payloads. Commit-pinned Git catalogs stay read-only.

1. Use administrator browser headers for create. For later calls, a
   repository write token needs the matching table grant. A repository
   read token also needs select. The table UUID is the create request UUID,
   returned in `properties["crab.table"]`.
2. Set `x-crab-request-id` to a fresh UUID and `x-crab-expected-version` to
   0 for create or the current version for each mutation. Retry the exact
   operation with the same credentials and ID after a timeout. A changed
   command or stale version returns 409. Reopen the table before rebasing.
3. Send one Arrow IPC stream or file batch to create or append. The limit
   is 1 MiB of input and 16,384 rows across up to 64 fields. Use boolean,
   int32, int64, float32, float64, UTF-8 or fixed-length float32 vectors.
   Append requires the same field order and types.
4. Update or delete with one comparison, such as `id = 2`. Use an integer,
   boolean or single-quoted string without spaces. Update accepts up to
   16 distinct literal assignments. Complex expressions are unsupported.
5. Describe the head or an explicit version. Use `count_table_rows` only
   for the unfiltered head. The qualified client omits predicates and
   versions from its count requests. Read a complete bounded Arrow
   stream from `GET /v1/table/{config}%24{split}/rows?version={version}`.
   A table with no rows still returns the schema. Earlier versions remain
   readable with current select rights.

A head references up to eight immutable Lance segments totaling at most
1 MiB. Describe returns the count in `crab.segments`. Append writes a delta.
Append to a full segment list, update and delete materialize a fresh snapshot.
An empty version retains its IPC schema. The Repository Cell commits segment,
head and receipt together. Each new segment counts once toward the shared
256 MiB quota. These writes incur Cell replication and backup costs and
zero direct data-bucket operations. Private versions do not advance Git refs
or schedule preparation of a Git-backed index.

### Retain private versions

1. As a repository administrator, POST `{"keep": 2}` to
   `/api/repos/{owner}/{name}/datasets/lance/managed/tables/{table}/retention`.
   Supply the table UUID, CSRF and repository identity headers. Inspect
   `head`, the half-open range `first` to `until`, detached files and bytes.
   A pass considers at most 32 versions and protects the latest `keep`
   versions and snapshots superseded less than 24 hours ago.
2. **Deletion permanently removes historical reads.** To confirm a nonempty
   range, repeat the POST with the same `keep` and the entire preview object
   as `confirm`. A changed inventory or empty range returns 409. Preview
   again after a conflict.
3. Verify the returned inventory and read the retained versions. Shared
   segments stay until the last retained reference disappears. Replaying
   a write returns its receipt. It never restores retired data.

This operation cannot remove Git objects, published search roots or pending
Git uploads. Retain prepared objects referenced by live or rollback releases.
