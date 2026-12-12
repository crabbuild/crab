ALTER TABLE crab_billing_deliveries
    ADD COLUMN waiver_digest text CHECK (waiver_digest ~ '^[0-9a-f]{64}$'),
    ADD COLUMN waived_at timestamptz,
    ADD CHECK ((waiver_digest IS NULL) = (waived_at IS NULL)
           AND (waiver_digest IS NULL OR (terminal AND NOT export AND waived_at >= checkpointed_at)));

-- An incomplete writer is permanently fenced. The only remaining transition
-- is to accept the existing checkpoint unchanged under a recorded review.
CREATE FUNCTION crab_billing_review_fenced_delivery() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF TG_OP <> 'INSERT' AND OLD.incomplete THEN
        IF TG_OP = 'DELETE' OR NEW.waiver_digest IS NULL OR
            (to_jsonb(NEW) - ARRAY['terminal','incomplete','waiver_digest','waived_at']) IS DISTINCT FROM
            (to_jsonb(OLD) - ARRAY['terminal','incomplete','waiver_digest','waived_at']) THEN
            RAISE EXCEPTION 'fenced Crab billing delivery evidence is immutable';
        END IF;
    ELSIF TG_OP <> 'DELETE' AND NEW.waiver_digest IS NOT NULL
          AND (TG_OP = 'INSERT' OR NOT OLD.terminal) THEN
        RAISE EXCEPTION 'only a fenced Crab billing delivery can be waived';
    END IF;
    IF TG_OP = 'DELETE' THEN
        RETURN OLD;
    END IF;
    RETURN NEW;
END;
$$;

CREATE TRIGGER crab_billing_delivery_review BEFORE INSERT OR UPDATE OR DELETE ON crab_billing_deliveries
    FOR EACH ROW EXECUTE FUNCTION crab_billing_review_fenced_delivery();
