CREATE TABLE crab_billing_credit_note_refunds (
    stripe_credit_note text NOT NULL REFERENCES crab_billing_credit_notes(stripe_credit_note),
    stripe_refund text NOT NULL,
    amount_cents bigint NOT NULL CHECK (amount_cents > 0),
    PRIMARY KEY (stripe_credit_note, stripe_refund)
);
CREATE INDEX crab_billing_credit_note_refunds_refund
    ON crab_billing_credit_note_refunds (stripe_refund);

CREATE TABLE crab_billing_payment_adjustments (
    stripe_adjustment text PRIMARY KEY,
    stripe_invoice text NOT NULL REFERENCES crab_billing_periods(stripe_invoice),
    stripe_invoice_payment text NOT NULL,
    stripe_charge text NOT NULL,
    kind text NOT NULL CHECK (kind IN ('refund', 'dispute')),
    amount_cents bigint NOT NULL CHECK (amount_cents > 0),
    created_at bigint NOT NULL CHECK (created_at > 0),
    status text NOT NULL
);
CREATE INDEX crab_billing_adjustments_invoice
    ON crab_billing_payment_adjustments (stripe_invoice, kind, created_at DESC, stripe_adjustment);

CREATE TABLE crab_billing_dispute_balance_transactions (
    stripe_balance_transaction text PRIMARY KEY,
    stripe_dispute text NOT NULL REFERENCES crab_billing_payment_adjustments(stripe_adjustment),
    currency text NOT NULL,
    amount bigint NOT NULL,
    fee bigint NOT NULL,
    net bigint NOT NULL
);
