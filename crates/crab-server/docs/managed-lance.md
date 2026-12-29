# Managed Lance snapshots

This preview attaches one exact Git-backed Lance revision and can publish
one private append over that parent. Use a disposable private repository.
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

| Plan field | Contract |
| --- | --- |
| `scope` | Exact scope from step 1 |
| `request_id`, `table` | Distinct nonzero UUIDs for the operation and logical table |
| `parent`, `branch` | Full lowercase Git SHA-1 and `refs/heads/…` |
| `config`, `split` | Exact parent split names |
| `version`, `manifest_sha256` | Positive parent version as a number and lowercase SHA-256 of the manifest file |
| `files` | Empty object for read-only attachment. For an append, map each new relative path to an ordered array of `{"bytes":n,"sha256":"<hex>"}` parts. Each part is 4 MiB except the last in each file. |

## Recovery and permissions

- Reader access requires repository read permission and an explicit
  snapshot grant or current administrator access. The initiating admin
  replaces grants with `{"action":"readers","readers":[{"issuer":"…","subject":"…"}]}`.
  An empty list revokes all explicit readers. The preview exposes up to
  eight grants and 100 rows per request. It offers no raw object, export,
  compute or maintenance grant.
- For a lost publish response inspect the same ID. Retry `publish` with
  that ID to reconcile the frozen file command. Treat a 409 as a conflict.
  Never start a second publication while the first result is uncertain.
  After an ownership change, only current administrators may inspect
  receipts. Writes and row access from the old scope fail closed.
- `{"action":"abort"}` is safe to repeat before publication starts.
  Uploads and seals expire after 24 hours. Wait another 24 hours after
  abort or expiry. Check `reclaimable` in the status response and verify
  the digest before deleting anything. `{"action":"reclaim","digest":"<digest>"}`
  removes only that intent's part keys. Retry the same cleanup after an
  interruption. Published, attached and uncertain entries cannot be swept.
- Capacity is bounded at 32 entries including retained IDs, 120 KiB of
  ledger metadata and 256 MiB of reserved or retained parts per repository.
  Each plan admits at most 32 parts. These are preview ceilings. There
  is no automatic retention policy for receipts or abandoned publication
  attempts. Repeated appends over a private child and automatic transfer
  reconciliation remain unqualified.

## Storage budget

One new part costs one conditional PUT and up to one verification GET,
excluding retries. Confirmed replays check the request digest without
touching the object. A 64 MiB data file and two small metadata files
need 18 parts. A 100 MiB file and two small files need 27. Each scan
charges the entire part on a cache miss against the shared 16 MiB read
limit. It never lists the bucket. Parent reads and ordinary Git
publication add their existing costs. Reclaim uses at most one DELETE
per planned part per attempt. There is no idle polling. Measure actual
counts on the target provider before release.
