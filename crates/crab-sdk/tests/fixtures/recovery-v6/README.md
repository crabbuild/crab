# Tagged SDK recovery version 6

The [decoder tests](../../../src/mutation_tests.rs) use two synthetic
tokens. Neither contains credentials or a real account.

| Input | Test case |
| --- | --- |
| [direct-native.json](direct-native.json) | Direct storage recovery |
| [managed-native.json](managed-native.json) | Managed service recovery |

## What must survive a read

```text
Version 6 token → read-only reconciliation → same nonce and plan
                                         → same request digest
```

Keep the original UUIDv7 nonce, request digest and plan ID. A legacy
hash-only binding cannot identify a specific Git pointer. The decoder
must never infer that identity, retag the token or authorize resumption.

## Capture provenance

The version-6 codec at `ea56146fd17864f0303d2829d71c2fc6fbd2b0ea` captured
both files before the version-7 change. The capture test verified exact
decode and re-encode equality with the original production decoder.

The token shape, canonical digest and nonce-bound plan ID match
`v2.0.0-alpha.1`. In `mutation.rs` the feature name changed from `managed`
to `service`. The tagged source blob is
`0eb77fecf6d35ed147c601dfcb0ab47fb8dc0552`.

The native hashes and sizes test the codec. They have no corresponding
payloads for reconstruction.
