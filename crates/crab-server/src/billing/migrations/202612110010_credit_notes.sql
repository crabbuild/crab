CREATE TABLE crab_billing_credit_notes (
    stripe_credit_note text PRIMARY KEY,
    stripe_invoice text NOT NULL REFERENCES crab_billing_periods(stripe_invoice),
    amount_cents bigint NOT NULL CHECK (amount_cents > 0),
    created_at bigint NOT NULL CHECK (created_at > 0),
    voided boolean NOT NULL
);

CREATE INDEX crab_billing_credit_notes_invoice ON crab_billing_credit_notes (stripe_invoice);
