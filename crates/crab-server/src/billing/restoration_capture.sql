WITH payload_rows AS (
    INSERT INTO crab_billing_payload_objects
        (baseline,capture_sequence,object_key,family,payload_bytes,encoded_bytes,provider_etag,
         provider_version,provider_last_modified_ms)
    SELECT $3,incoming.source_sequence,o.object_key,o.family,o.payload_bytes,o.encoded_bytes,o.provider_etag,
           o.provider_version,o.provider_last_modified_ms
    FROM crab_billing_payload_intervals i
    JOIN crab_billing_payload_objects o
      ON (i.baseline,i.opened_sequence,i.object_key)=(o.baseline,o.capture_sequence,o.object_key)
    JOIN crab_billing_payload_baselines incoming ON incoming.id=$3
    WHERE i.baseline=$1 AND i.closed_sequence IS NULL
    RETURNING baseline,object_key,capture_sequence
), payload_openings AS (
    INSERT INTO crab_billing_payload_intervals (baseline,object_key,opened_sequence)
    SELECT baseline,object_key,capture_sequence FROM payload_rows
), asset_rows AS (
    INSERT INTO crab_billing_asset_baseline_objects
        (baseline,object_key,sha256,encoded_bytes,provider_etag,provider_version,provider_last_modified_ms)
    SELECT $4,o.object_key,o.sha256,o.encoded_bytes,o.provider_etag,o.provider_version,o.provider_last_modified_ms
    FROM crab_billing_asset_projected_objects o
    WHERE o.baseline=$2 AND EXISTS (
        SELECT 1 FROM crab_billing_asset_intervals i
        WHERE (i.baseline,i.object_key)=(o.baseline,o.object_key) AND i.closed_sequence IS NULL
    )
    RETURNING baseline,object_key
)
INSERT INTO crab_billing_asset_baseline_references (baseline,reference,object_key)
SELECT a.baseline,i.reference,a.object_key
FROM crab_billing_asset_intervals i JOIN asset_rows a USING (object_key)
WHERE i.baseline=$2 AND i.closed_sequence IS NULL
