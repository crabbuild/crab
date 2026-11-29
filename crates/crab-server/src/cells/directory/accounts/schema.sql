CREATE TABLE accounts (
    id BLOB PRIMARY KEY CHECK (length(id) = 16),
    created_at_ms INTEGER NOT NULL CHECK (created_at_ms >= 0)
) STRICT, WITHOUT ROWID;
CREATE TABLE account_origins (
    account_id BLOB PRIMARY KEY REFERENCES accounts(id) CHECK (length(account_id) = 16),
    issuer TEXT NOT NULL CHECK (length(issuer) BETWEEN 1 AND 4096),
    subject TEXT NOT NULL CHECK (length(subject) BETWEEN 1 AND 1024),
    UNIQUE (issuer, subject)
) STRICT, WITHOUT ROWID;
CREATE INDEX account_origins_by_issuer ON account_origins(issuer, account_id, subject);
