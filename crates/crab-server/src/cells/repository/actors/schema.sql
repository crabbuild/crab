CREATE TABLE repository_actor_authorities (
    address TEXT PRIMARY KEY,
    authority BLOB NOT NULL CHECK(length(authority) BETWEEN 1 AND 512),
    source BLOB NOT NULL CHECK(length(source) = 32),
    location TEXT UNIQUE CHECK(location IS NULL OR length(location) BETWEEN 1 AND 4096)
) STRICT, WITHOUT ROWID;
