ALTER TABLE crab_billing_deliveries
    ADD COLUMN checkpointed_at timestamptz NOT NULL DEFAULT NOW(),
    ADD COLUMN incomplete boolean NOT NULL DEFAULT false,
    ADD CONSTRAINT crab_billing_delivery_state CHECK (NOT (terminal AND incomplete));

CREATE INDEX crab_billing_delivery_recovery
    ON crab_billing_deliveries (checkpointed_at, attempt) WHERE NOT terminal AND NOT incomplete;

ALTER TABLE crab_billing_periods
    ADD CONSTRAINT crab_billing_coverage_digest CHECK (
        coverage_digest IS NULL OR coverage_digest ~ '^[0-9a-f]{64}$'
    );

CREATE FUNCTION crab_billing_preserve_seal() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF OLD.coverage_digest IS NOT NULL AND
        (OLD.organization, OLD.period_start, OLD.period_end, OLD.active_start, OLD.active_end,
         OLD.stored_byte_seconds, OLD.downloaded_bytes, OLD.measured_through, OLD.coverage_digest)
        IS DISTINCT FROM
        (NEW.organization, NEW.period_start, NEW.period_end, NEW.active_start, NEW.active_end,
         NEW.stored_byte_seconds, NEW.downloaded_bytes, NEW.measured_through, NEW.coverage_digest) THEN
        RAISE EXCEPTION 'sealed Crab billing periods are immutable';
    END IF;
    RETURN NEW;
END;
$$;

CREATE TRIGGER crab_billing_period_seal BEFORE UPDATE ON crab_billing_periods
    FOR EACH ROW EXECUTE FUNCTION crab_billing_preserve_seal();
