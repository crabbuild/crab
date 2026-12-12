ALTER TABLE crab_billing_accounts ADD COLUMN delivery_frozen_through bigint;

ALTER TABLE crab_billing_deliveries
    ADD COLUMN placement_generation bigint CHECK (placement_generation > 0),
    ADD COLUMN meter_revision integer CHECK (meter_revision > 0),
    ADD COLUMN surface text CHECK (surface IN ('git', 'lfs', 'browser', 'catalog_s3')),
    ADD CHECK ((meter_revision IS NULL) = (placement_generation IS NULL)
           AND (meter_revision IS NULL) = (surface IS NULL));

CREATE TABLE crab_billing_delivery_coverage (
    organization uuid NOT NULL REFERENCES crab_billing_accounts(organization),
    period_start bigint NOT NULL,
    period_end bigint NOT NULL,
    active_start bigint NOT NULL,
    active_end bigint NOT NULL,
    meter_revision integer NOT NULL CHECK (meter_revision > 0),
    audit_digest text NOT NULL CHECK (audit_digest ~ '^[0-9a-f]{64}$'),
    approved_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    frozen_at timestamptz,
    PRIMARY KEY (organization, period_start),
    CHECK (period_start <= active_start AND active_start < active_end AND active_end <= period_end)
);

CREATE INDEX crab_billing_delivery_coverage_attempts
    ON crab_billing_deliveries (organization, period_start, attempt) WHERE NOT export;

CREATE FUNCTION crab_billing_preserve_terminal_delivery() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE
    frozen_through bigint;
BEGIN
    IF TG_OP = 'INSERT' THEN
        IF NOT NEW.export THEN
            SELECT delivery_frozen_through INTO frozen_through FROM crab_billing_accounts
                WHERE organization = NEW.organization FOR SHARE;
            IF NEW.admitted_at < frozen_through THEN
                RAISE EXCEPTION 'Crab billing delivery period is frozen';
            END IF;
        END IF;
        RETURN NEW;
    END IF;
    IF OLD.terminal AND (TG_OP = 'DELETE' OR NEW IS DISTINCT FROM OLD) THEN
        RAISE EXCEPTION 'terminal Crab billing delivery evidence is immutable';
    END IF;
    IF TG_OP = 'DELETE' THEN
        RETURN OLD;
    END IF;
    RETURN NEW;
END;
$$;

CREATE TRIGGER crab_billing_terminal_delivery BEFORE INSERT OR UPDATE OR DELETE ON crab_billing_deliveries
    FOR EACH ROW EXECUTE FUNCTION crab_billing_preserve_terminal_delivery();
