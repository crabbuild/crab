ALTER TABLE billing_invoices ADD COLUMN refresh_ms INTEGER NOT NULL DEFAULT 0;
CREATE INDEX billing_invoice_refresh ON billing_invoices(refresh_ms,invoice) WHERE invoice IS NOT NULL;
CREATE TABLE billing_credits (
    note TEXT PRIMARY KEY,
    invoice TEXT NOT NULL REFERENCES billing_invoices(invoice),
    amount INTEGER NOT NULL CHECK(amount>0),
    created INTEGER NOT NULL CHECK(created>0),
    voided INTEGER NOT NULL
) STRICT, WITHOUT ROWID;
CREATE INDEX billing_invoice_credits ON billing_credits(invoice);
CREATE TABLE billing_refunds (
    note TEXT NOT NULL REFERENCES billing_credits(note),
    refund TEXT NOT NULL,
    amount INTEGER NOT NULL CHECK(amount>0),
    PRIMARY KEY(note,refund)
) STRICT, WITHOUT ROWID;
CREATE INDEX billing_refund_links ON billing_refunds(refund);
CREATE TABLE billing_adjustments (
    adjustment TEXT PRIMARY KEY,
    invoice TEXT NOT NULL REFERENCES billing_invoices(invoice),
    payment TEXT NOT NULL,
    charge TEXT NOT NULL,
    kind TEXT NOT NULL CHECK(kind IN ('refund','dispute')),
    amount INTEGER NOT NULL CHECK(amount>0),
    created INTEGER NOT NULL CHECK(created>0),
    status TEXT NOT NULL,
    revision INTEGER NOT NULL DEFAULT 1
) STRICT, WITHOUT ROWID;
CREATE INDEX billing_invoice_adjustments ON billing_adjustments(invoice,kind);
CREATE TABLE billing_dispute_balances (
    id TEXT PRIMARY KEY,
    dispute TEXT NOT NULL REFERENCES billing_adjustments(adjustment),
    currency TEXT NOT NULL,
    amount INTEGER NOT NULL,
    fee INTEGER NOT NULL,
    net INTEGER NOT NULL
) STRICT, WITHOUT ROWID;

ALTER TABLE billing_import ADD COLUMN paused INTEGER NOT NULL DEFAULT 0;
ALTER TABLE billing_seals ADD COLUMN collect_ms INTEGER DEFAULT 0;
UPDATE billing_seals SET collect_ms=NULL WHERE (organization,period) IN (SELECT organization,period FROM billing_invoices);
CREATE INDEX billing_collect_due ON billing_seals(collect_ms,period,organization) WHERE collect_ms IS NOT NULL;
CREATE TABLE billing_collectors (
    resource TEXT PRIMARY KEY,
    owner BLOB NOT NULL UNIQUE,
    paused INTEGER NOT NULL,
    expires INTEGER NOT NULL
) STRICT, WITHOUT ROWID;
CREATE INDEX billing_collector_deadline ON billing_collectors(paused,expires);
