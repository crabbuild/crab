# Stage Crab Actions on Kubernetes

Use a dedicated staging namespace and storage root. The chart defaults to
Actions off. This profile routes jobs to [private runner peers](../../../CELLAR.md#private-actions-runners)
and keeps Docker and host volumes off the API pods. Independent host loss
and cleanup under load still require qualification.

## Before rollout

1. Follow the [team deployment](README.md) with chart-managed configuration.
   Use a trusted AMD64 or ARM64 API image pinned by digest. Verify its full source
   revision against the signed runner build, and verify the offline media
   with the independent installer and catalog public keys.
2. Provision the private runner with matching architecture, release, storage
   root, durability, peer mTLS trust, slot count, issuer, executor key and
   signed `crab-steps-v7` approvals. Drain earlier fleets before upgrading.
   Reserve four Docker CPUs, 12 GiB RAM and 64 GiB writable disk per slot
   plus [runner headroom](../../../CELLAR.md#concurrent-jobs).
   Allow private routes in both directions between the
   runner and each advertised pod IP. The chart exposes no management Service.
   Use only individual runner source IPs visible to the CNI, each with
   `/32` or `/128`. Do not allow a shared NAT address.
3. Use a dedicated Secret for the two signed catalog files and the executor
   key. Keep the installer, release and approval private keys offline.
   The approval ConfigMap directory must contain only signed public
   `NAME.json` and binary `NAME.sig` pairs. To create these objects once
   in the staging context, set `media` to the verified unpacked media,
   `executor` to the PKCS#8 DER file and `approvals` to that directory.

   ```sh
   kubectl -n crab create secret generic crab-actions-release \
     --from-file="$media/catalog.json" --from-file="$media/catalog.sig" \
     --from-file=executor.der="$executor"
   kubectl -n crab create configmap crab-actions-plans --from-file="$approvals"
   ```

4. Copy [the overlay](actions-values.example.yaml) to
   `/secure/crab-actions-values.yaml`. Replace the placeholders and runner
   IP. Use the verified receipt's `release_key` and the approval issuer's
   public key. Review each [workflow plan](../../../CELLAR.md#actions-executor-enrollment)
   before signing. Never include private key bytes in Helm values.

## Roll out and check

**The chart recreates the API pods.** Drain existing work first and allow
a maintenance window. Start the matching runner before the API rollout.
From the repository root with the staging context selected, run

```sh
helm upgrade --install crab-server crates/crab-server/deploy/helm/crab-server \
  --namespace crab --values /secure/crab-provider-values.yaml \
  --values /secure/crab-team-values.yaml --values /secure/crab-actions-values.yaml \
  --wait --timeout 15m
helm test crab-server --namespace crab --logs --timeout 3m
kubectl -n crab exec deployment/crab-server -- \
  crab-server --config /etc/crab/http-server/server.toml cells capacity --json
```

Expect zero local Actions slots on each API pod and one or two on the
runner. The Helm test checks storage. To prove execution, use the
[smoke workflow](../../../examples/actions/README.md#set-up-an-existing-crab-server)
on a prepared test repository. Verify push, manual dispatch, rerun and
same-repository PR test merge. Confirm logs, ZIP contents and an empty
`executor_jobs` after each run. Test cancellation and runner interruption
before increasing traffic. Each API peer tracks its own slots, so concurrent
requests from different pods can exhaust shared capacity.

For rotation, drain first and use a new Secret name for new media or
executor keys. Coordinate all peers. The mounted approvals directory
refreshes independently and revocation can cancel running jobs. To disable,
drain claims, set `actions.enabled=false` on the same release and check that
management ingress from runner IPs is gone. Retain old media until cleanup
finishes.
