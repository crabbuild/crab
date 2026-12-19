# Tagged Capsule v1 compatibility inputs

These inputs exercise reads and upgrades from the released v1 format.
**Keep the captured bytes unchanged.** New writers must never regenerate
these files to match a new encoding.

```text
root.bin                  empty repository
catalog.bin + run.bin     file metadata and one update
checkpoint.bin + objects/ checkpoint with catalog pages
repository/               full repository with a real Git commit
```

## What each fixture proves

- `root.bin`: unborn repository `1` repeated 64 times, HEAD `refs/heads/main`.
- `catalog.bin`: file `6` × 64, size 7, shard `5` × 64, xorb `2` × 64,
  one chunk `4` × 64. External bytes are synthetic; this fixture proves metadata.
- `run.bin`: one deterministic plan (`8` × 64) and the v1 catalog delta.
- `checkpoint.bin`, `objects/`: layered metadata checkpoint and its complete
  authenticated COW catalog pages. Its sample pack descriptor uses test bytes;
  this fixture does not qualify Git or Xet reconstruction.

## Repository upgrade

`repository/` is a complete small repository written by the same captured v1
metadata and native publisher before replacing the binaries: one real Git
commit (`4f384fafc62c74346d92d239c73bfcf74b8c041e`), tree, and README blob
(`legacy repository bytes` plus newline).

The deterministic native plan is
`8` × 64. It includes root, exact Git pack/sidecars/visibility, per-ref head,
activation and plan receipts. Remote lifecycle tests use it to prove a born
v1 upgrade retains real bytes and fences a late old-epoch head write.

## Capture provenance

Captured before changing format source, using the compiled `crab-metadata` at
`ea56146fd17864f0303d2829d71c2fc6fbd2b0ea`. All identities and content are synthetic.

`root.rs`, `pointer.rs`, `pointer/paged/mod.rs`, `pointer/object/mod.rs`, and `layered.rs`
are byte-identical to release tag `v2.0.0-alpha.1`
(`7e8aa458cc5356c1f9040e50b4feb075bbd33130`). Run catalog encoding has the same
body; the only difference from that tag is its generic `CapsuleSource` argument.

Fixture source blob IDs at the release tag:

| Source | Git blob |
| --- | --- |
| root.rs | fe8d3f7927e61d4de0dceb04ca29809e0d4c6ef7 |
| pointer.rs | 7d491f3d09058ac13625f318e2f93c2b94ca0cf2 |
| pointer/paged/mod.rs | 02533acdde2e45b1754f0fc90c1299feb563f379 |
| pointer/object/mod.rs | 34760ad7565296d03cfbc24ef67cc009fa8d5719 |
