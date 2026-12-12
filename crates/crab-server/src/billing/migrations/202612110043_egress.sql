CREATE TABLE crab_billing_egress (
    organization uuid PRIMARY KEY REFERENCES crab_billing_accounts(organization),
    bytes_per_second bigint NOT NULL CHECK (bytes_per_second > 0),
    epoch_second bigint NOT NULL DEFAULT 0,
    reserved_bytes bigint NOT NULL DEFAULT 0 CHECK (reserved_bytes >= 0)
);

-- Serialize only the allocation, never the response body or the wait for
-- the next window. Reconfiguring a payer must not replenish the same second.
CREATE FUNCTION crab_billing_reserve_egress(payer uuid, requested integer, segment_end bigint)
RETURNS TABLE (granted integer, valid_micros bigint) LANGUAGE plpgsql AS $$
DECLARE
    budget crab_billing_egress%ROWTYPE;
    sampled bigint;
    tick bigint;
BEGIN
    SELECT * INTO budget FROM crab_billing_egress WHERE organization = payer FOR UPDATE;
    sampled := (EXTRACT(epoch FROM clock_timestamp()) * 1000000)::bigint;
    tick := sampled / 1000000;
    -- An empty result seals this segment. A NULL grant means this test
    -- payer has no rate set, but the same clock still fences its output.
    IF tick >= segment_end THEN
        RETURN;
    END IF;
    valid_micros := 1000000 - sampled % 1000000;
    IF budget.organization IS NULL THEN
        RETURN NEXT;
        RETURN;
    END IF;
    IF tick > budget.epoch_second THEN
        budget.reserved_bytes := 0;
    END IF;
    granted := 0;
    IF tick >= budget.epoch_second AND budget.reserved_bytes < budget.bytes_per_second AND requested > 0 THEN
        granted := LEAST(requested, budget.bytes_per_second - budget.reserved_bytes);
        UPDATE crab_billing_egress SET epoch_second = tick,
            reserved_bytes = budget.reserved_bytes + granted WHERE organization = payer;
    END IF;
    RETURN NEXT;
END;
$$;
