# Tagged SDK recovery version 6

Synthetic native-content direct and managed tokens; no credentials or real
accounts. Captured before the version-7 writer/source edit by the existing
version-6 codec at ea56146fd17864f0303d2829d71c2fc6fbd2b0ea. Its token shape,
canonical request digest and nonce-bound plan ID match v2.0.0-alpha.1; the only
mutation.rs difference from the tag is feature cfg `managed` renamed `service`.
Tagged source blob: 0eb77fecf6d35ed147c601dfcb0ab47fb8dc0552.

The capture test ran against the unmodified version-6 production decoder and
proved exact decode/re-encode equality for both JSONs. Native hashes/artifact
sizes are codec fixtures, not actual reconstruction payloads. They preserve
legacy hash-only file bindings to verify that new code does not infer pointer
OID authority, retag tokens or silently authorize resumption. The fixed UUIDv7
nonce and original request digest/plan ID must survive read-only reconciliation.
