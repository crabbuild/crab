# Qualify a public CloudFront export

[Back to aws](README.md)

`public-export.yaml` uses a separate stack and creates a new S3 bucket.
CloudFront reads that bucket through distribution-scoped Origin Access
Control. The export bucket blocks public S3 access. The viewer function
allows anonymous HTTPS GETs only for exact repository-local Git and LFS keys.
Queries, writes, listing, mutable keys and bucket-global content are denied.

## Review the inventory

Review an inventory of the immutable bytes approved for public disclosure.
Each `path` is relative to the source repository prefix and each `sha256`
identifies the exact full object body. An LFS path also contains that SHA-256.
For example, this inventory approves a three-byte LFS object containing `abc`.

```json
{
  "schema": "crab.cdn-export.v1",
  "source_origin": "s3://source-models",
  "source_placement": {
    "resource": "accounts/123456789012/buckets/source-models",
    "location": "us-west-2"
  },
  "repository_prefix": "org/models",
  "objects": [
    {
      "path": "lfs/objects/ba/78/ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
      "size": 3,
      "sha256": "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    }
  ]
}
```

## Deploy and publish

1. Deploy a dedicated stack in the qualification account. Provide the
   source and prefix, the SHA-256 of the exact reviewed inventory file as
   `ApprovedInventorySha256`, and `ExportWriterRoleArn`. Leave
   `EnablePublicDelivery` at its default of false. Give the dedicated writer
   role `s3:GetObject`, `s3:PutObject`, and `s3:AbortMultipartUpload` access
   to the export families. The bucket policy requires that role, conditional
   creation, and a separate cleanup
   principal. [S3 conditional writes](https://docs.aws.amazon.com/AmazonS3/latest/userguide/conditional-writes-enforce.html)
2. Run the publisher with AWS CLI v2 and Python 3.11 or later. Give the
   operator profile read access to the stack and the export bucket's location.
   Use an independent source-reader profile with `s3:GetBucketLocation` and
   object read access, and use the dedicated export-writer profile.
   Specify private scratch space for one object plus one multipart part at
   a time. The publisher uses single PUTs through 5,000,000,000 bytes and
   multipart uploads through Crab's 50 TB S3 object limit. Use an AWS CLI v2
   build that supports the multipart completion options `--if-none-match`,
   `--checksum-type`, and `--mpu-object-size`.

   ```sh
   python3 crab/deploy/cdn/aws/publish_export.py approved.json \
     --stack crab-public-export --region us-east-1 \
     --operator-profile crab --source-profile export-source-reader \
     --writer-profile export-writer --scratch-directory /path/to/scratch \
     --receipt /path/to/publication.json
   ```

   The publisher uses create-only PUT or multipart completion. It supplies
   SHA-256 for each part and checks the digest of the uploaded bytes against
   the approved inventory before making the completed object visible. It
   aborts failed uploads, and S3 lifecycle cleans up uploads left incomplete
   after seven days. It reads back the body and representation of each
   destination, including an existing key on retry. It checks the disabled
   distribution and both bucket owners and regions before and after the copy.
   It uses the approved source region
   and expected owner for every source read. It writes the complete publication receipt
   to a new path and returns that file's SHA-256. The receipt binds the
   approved inventory digest, source, export, prefix, deployment, viewer
   hostname, and every verified object. The inventory and receipt each have
   an 8 MiB limit. Retain the exact receipt and printed digest for approval.
   A failed run can be retried while public delivery is disabled.
   [S3 checksums](https://docs.aws.amazon.com/AmazonS3/latest/userguide/checking-object-integrity-upload.html) · [Conditional multipart completion](https://docs.aws.amazon.com/AmazonS3/latest/API/API_CompleteMultipartUpload.html)
3. Confirm the export covers the Git and LFS objects named by the captured
   source view, then enable public delivery. Probe the warm distribution's
   own host, exact ranges and digests, and denial of mutable paths, adjacent
   prefixes, version and response-override queries, and anonymous direct
   S3 reads. Retain the deployed control-plane settings and cache evidence.
4. After qualification, configure Crab with the values from that stack.
   Keep the source repository native for control reads, writes and maintenance.
   The approved receipt determines which objects can use the edge.
   Newly published objects use native storage until a receipt includes them.

   ```toml
   [[cdn]]
   origin = "s3://source-models"
   export_origin = "s3://dedicated-export-from-stack-output"
   repo_prefix = "org/models"
   base_url = "https://example.cloudfront.net"
   access = "public"
   publication = { path = "/path/to/publication.json", sha256 = "<publisher-reported digest>" }
   ```

## Verify the template and publisher

Run the publisher tests and read-only template validation locally.

```sh
python3 crab/deploy/cdn/aws/test_publish_export.py
node crab/deploy/cdn/aws/check_fixture.mjs
aws cloudformation validate-template --profile crab --region us-east-1 \
  --template-body file://crab/deploy/cdn/aws/public-export.yaml
```
