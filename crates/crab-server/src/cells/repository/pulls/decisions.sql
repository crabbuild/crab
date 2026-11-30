CREATE TABLE IF NOT EXISTS repository_pull_actor_decisions (
    pull_number INTEGER NOT NULL CHECK (pull_number BETWEEN 1 AND 9007199254740991),
    authority_key BLOB NOT NULL CHECK (length(authority_key) = 32),
    authority BLOB NOT NULL,
    review_number INTEGER NOT NULL CHECK (review_number BETWEEN 1 AND 9007199254740991),
    active INTEGER NOT NULL CHECK (active IN (0, 1)),
    PRIMARY KEY (pull_number, authority_key),
    UNIQUE (pull_number, review_number)
);
