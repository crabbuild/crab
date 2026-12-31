use super::*;
use crab_server_cell_protocol::Address;

fn position(members: &[char]) -> Position {
    Position {
        root: "a".repeat(64),
        members: members
            .iter()
            .map(|hex| hex.to_string().repeat(64))
            .collect(),
    }
}

fn directory(repository: Uuid) -> Address {
    Address::XetIndex(Partition::directory(repository))
}

fn address(repository: Uuid, key: &Hash) -> Address {
    Address::XetIndex(Partition::for_key(repository, key))
}

#[test]
fn routing_uses_the_high_hash_bits_and_repository_identity() {
    let repository = Uuid::now_v7();
    let chunk = [0x91; 32];
    let mut neighbor = chunk;
    neighbor[0] = 0x9f;
    assert_eq!(address(repository, &chunk), address(repository, &neighbor));
    neighbor[0] = 0xaf;
    assert_ne!(address(repository, &chunk), address(repository, &neighbor));
    assert_ne!(address(repository, &chunk), address(Uuid::now_v7(), &chunk));
    let target = address(repository, &chunk);
    assert_eq!(target, Address::parse(&target.path()).unwrap());
    let target = directory(repository);
    assert_eq!(target, Address::parse(&target.path()).unwrap());
}

use rusqlite::{Connection, OptionalExtension, params, params_from_iter, types::Value as Sql};
use serde::de::DeserializeOwned;

struct Database(Connection);

impl Database {
    fn new(connection: Connection, address: Partition) -> Self {
        connection
            .execute_batch("CREATE TABLE IF NOT EXISTS documents(key TEXT PRIMARY KEY, value BLOB)")
            .unwrap();
        let db = Self(connection);
        initialize(&db, address, true).unwrap();
        db
    }

    fn read<T: DeserializeOwned>(&self, key: &str) -> Result<Option<T>> {
        let data: Option<Vec<u8>> = self
            .0
            .query_row("SELECT value FROM documents WHERE key=?", [key], |row| {
                row.get(0)
            })
            .optional()
            .unwrap();
        Ok(data
            .map(|bytes| serde_json::from_slice(&bytes))
            .transpose()?)
    }

    fn put(&self, key: &str, value: impl Serialize) -> Result<()> {
        self.0
            .execute(
                "INSERT OR REPLACE INTO documents VALUES (?,?)",
                params![key, serde_json::to_vec(&value)?],
            )
            .unwrap();
        Ok(())
    }
}

impl Store for Database {
    fn query(&self, sql: &str, parameters: &[SqlValue]) -> Result<Vec<Vec<SqlValue>>> {
        let values = parameters.iter().map(|value| match value {
            SqlValue::Blob(v) => Sql::Blob(v.clone()),
            SqlValue::Integer(v) => Sql::Integer(*v),
            SqlValue::Text(v) => Sql::Text(v.clone()),
            _ => unreachable!(),
        });
        let mut stmt = self.0.prepare(sql).unwrap();
        let cols = stmt.column_count();
        let mut rows = stmt.query(params_from_iter(values)).unwrap();
        let mut result = Vec::new();
        while let Some(row) = rows.next().unwrap() {
            result.push(
                (0..cols)
                    .map(|i| match row.get::<_, Sql>(i).unwrap() {
                        Sql::Blob(v) => SqlValue::Blob(v),
                        Sql::Integer(v) => SqlValue::Integer(v),
                        Sql::Text(v) => SqlValue::Text(v),
                        _ => unreachable!(),
                    })
                    .collect(),
            );
        }
        Ok(result)
    }

    fn install_schema(&self, schema: &str) -> Result<()> {
        self.0.execute_batch(schema).unwrap();
        Ok(())
    }

    fn counter(&self, key: &str) -> Result<Option<u64>> {
        self.read(key)
    }

    fn put_counter(&self, key: &str, value: &u64) -> Result<()> {
        self.put(key, value)
    }

    fn partition(&self, key: &str) -> Result<Option<Partition>> {
        self.read(key)
    }

    fn put_partition(&self, key: &str, value: &Partition) -> Result<()> {
        self.put(key, value)
    }

    fn now_ms(&self) -> i64 {
        100
    }
}

#[test]
fn publication_fences_an_incompatible_build_and_resumes_candidates() {
    let mut db = Database::new(
        Connection::open_in_memory().unwrap(),
        Partition::directory(Uuid::now_v7()),
    );
    let begin = |db: &mut Database, p| {
        let MutationResult::Success(Plan::Build { ticket, .. }) = Begin::execute(db, p).unwrap()
        else {
            unreachable!()
        };
        ticket
    };
    let old = begin(&mut db, position(&['1']));
    let input = position(&['2']);
    let new = begin(&mut db, input.clone());
    assert!(new.epoch() > old.epoch());
    assert!(matches!(
        Publish::execute(&mut db, old).unwrap(),
        MutationResult::Rejected(false)
    ));
    assert!(matches!(
        Publish::execute(&mut db, new).unwrap(),
        MutationResult::Success(true)
    ));
    assert_eq!(Current::execute(&mut db, input).unwrap(), Some(new));
    assert_eq!(
        PlanCandidates::execute(&mut db, new).unwrap(),
        CandidatePlan::Build { after: None }
    );
    PublishCandidates::execute(&mut db, new).unwrap();
    assert_eq!(
        PlanCandidates::execute(&mut db, new).unwrap(),
        CandidatePlan::Skip
    );
}

#[test]
fn placements_survive_reopen_and_reject_old_epochs() {
    let file = tempfile::NamedTempFile::new().unwrap();
    let hash = [0x91; 32];
    let xorb = [0x42; 32];
    let target = Partition::for_key(Uuid::now_v7(), &hash);
    let open = || Database::new(Connection::open(file.path()).unwrap(), target);
    let mut db = open();
    let ticket = Ticket {
        epoch: 2,
        revision: 3,
    };
    let input = WriteBatch {
        ticket,
        rows: Rows::Chunks(vec![(hash, xorb)]),
    };
    assert!(matches!(
        dispatch_mutation(&mut db, Write::ID, serde_json::to_value(input).unwrap()).unwrap(),
        MutationResult::Success(_)
    ));
    drop(db);
    let mut db = open();
    let stale = WriteBatch {
        ticket: Ticket {
            epoch: 1,
            revision: 1,
        },
        rows: Rows::Chunks(vec![(hash, [3; 32])]),
    };
    assert!(matches!(
        Write::execute(&mut db, stale).unwrap(),
        MutationResult::Rejected(false)
    ));
    let query = serde_json::to_value(PlacementQuery { ticket, hash }).unwrap();
    assert_eq!(
        dispatch_read(&mut db, Chunk::ID, query).unwrap(),
        serde_json::to_value(xorb).unwrap()
    );
    assert_eq!(revision(&db).unwrap(), 1);
    assert_eq!(INDEX_BYTES, 5_000_000_000);
}
