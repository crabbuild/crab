use std::{
    net::SocketAddr,
    time::{Duration, Instant},
};

use cellule::sdk::ShutdownMode;
use crab_metadata::capsule_protocol::XorbChunkEntry;
use tokio::{
    io::{AsyncBufReadExt as _, BufReader},
    process::Command,
};

use super::*;
use crate::cells::{Address, CellClient, MutationIdentity, runtime, unix_now_ms};

const ROOT: &str = "CRAB_TEST_XET_INDEX_COLD_ROOT";
const REPOSITORY: &str = "CRAB_TEST_XET_INDEX_COLD_REPOSITORY";
const OWNER_READY: &str = "Xet projection published";

fn identity() -> MutationIdentity {
    let now = unix_now_ms().unwrap();
    MutationIdentity {
        request_id: Uuid::now_v7(),
        issued_at_ms: now,
        expires_at_ms: now + 180_000,
    }
}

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

async fn port() -> SocketAddr {
    tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap()
        .local_addr()
        .unwrap()
}

async fn begin(
    client: &CellClient,
    repository: Uuid,
    position: Position,
) -> (Ticket, Option<Position>) {
    let Plan::Build { ticket, after } = client
        .command::<Begin>(directory(repository), identity(), position)
        .await
        .unwrap()
        .output
    else {
        panic!("expected a new projection");
    };
    (ticket, after)
}

async fn current(client: &CellClient, repository: Uuid, position: Position) -> Option<Ticket> {
    client
        .query::<Current>(directory(repository), None, position)
        .await
        .unwrap()
        .output
}

async fn publish(client: &CellClient, repository: Uuid, ticket: Ticket) -> bool {
    client
        .command::<Publish>(directory(repository), identity(), ticket)
        .await
        .unwrap()
        .output
}

async fn write(client: &CellClient, target: Address, ticket: Ticket, rows: Rows) -> bool {
    client
        .command::<Write>(target, identity(), WriteBatch { ticket, rows })
        .await
        .unwrap()
        .output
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

#[tokio::test(flavor = "multi_thread")]
async fn abandoned_incompatible_builds_cannot_publish_or_contribute_placements() {
    let local = tempfile::tempdir().unwrap();
    let running = runtime::test_node(local.path(), port().await).await;
    let client = &running.client;
    let repository = Uuid::now_v7();
    let stable = [0x93; 32];
    let abandoned = [0x94; 32];
    let replacement = [0x95; 32];
    let xorb = [0x15; 32];
    let target = address(repository, &stable);

    client.initialize(directory(repository)).await.unwrap();
    client.initialize(target).await.unwrap();
    let original = position(&['1']);
    let (first, from) = begin(client, repository, original.clone()).await;
    assert!(from.is_none());
    assert!(write(client, target, first, Rows::Chunks(vec![(stable, xorb)])).await);
    assert!(publish(client, repository, first).await);

    let append = position(&['1', '2']);
    let (unfinished, from) = begin(client, repository, append.clone()).await;
    assert_eq!(from, Some(original.clone()));
    assert_eq!(unfinished.epoch, first.epoch);
    assert!(
        write(
            client,
            target,
            unfinished,
            Rows::Chunks(vec![(abandoned, xorb)])
        )
        .await
    );
    assert_eq!(current(client, repository, original).await, Some(first));
    assert_eq!(current(client, repository, append).await, None);
    assert_eq!(
        client
            .query::<Chunk>(
                target,
                None,
                PlacementQuery {
                    ticket: first,
                    hash: abandoned
                }
            )
            .await
            .unwrap()
            .output,
        None
    );

    let next = position(&['1', '3']);
    let (fenced, from) = begin(client, repository, next.clone()).await;
    assert!(from.is_none());
    assert!(fenced.epoch > first.epoch);
    assert!(
        write(
            client,
            target,
            fenced,
            Rows::Chunks(vec![(stable, xorb), (replacement, xorb)])
        )
        .await
    );
    assert!(
        !write(
            client,
            target,
            unfinished,
            Rows::Chunks(vec![(abandoned, xorb)])
        )
        .await
    );
    assert!(!publish(client, repository, unfinished).await);
    assert!(publish(client, repository, fenced).await);
    assert_eq!(current(client, repository, next).await, Some(fenced));
    assert_eq!(
        client
            .query::<Chunk>(
                target,
                None,
                PlacementQuery {
                    ticket: fenced,
                    hash: abandoned
                }
            )
            .await
            .unwrap()
            .output,
        None
    );
    assert_eq!(
        client
            .query::<Chunk>(
                target,
                None,
                PlacementQuery {
                    ticket: fenced,
                    hash: stable
                }
            )
            .await
            .unwrap()
            .output,
        Some(xorb)
    );
    running.node.shutdown(ShutdownMode::Preserve).await.unwrap();
}

const CHUNK_KEY: Hash = [0x91; 32];
const XORB_KEY: Hash = [0x70; 32];
const VERIFIED_FILE: FileIdentity = FileIdentity {
    hash: [0x23; 32],
    sha256: [0x64; 32],
    size: 7,
};

fn descriptor() -> XorbCatalogEntry {
    use crab_xet::hash::MerkleHash;
    XorbCatalogEntry::new(
        123,
        "d".repeat(64),
        vec![XorbChunkEntry::new(
            MerkleHash::from(CHUNK_KEY).hex(),
            64 * 1024,
        )],
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "process helper for the Xet projection cold restart test"]
async fn durable_xet_projection_child() {
    let root = std::path::PathBuf::from(std::env::var_os(ROOT).unwrap());
    let repository = Uuid::try_parse(&std::env::var(REPOSITORY).unwrap()).unwrap();
    let running = runtime::test_node(&root, port().await).await;
    let client = &running.client;
    for target in [
        directory(repository),
        address(repository, &CHUNK_KEY),
        address(repository, &XORB_KEY),
        address(repository, &VERIFIED_FILE.hash),
    ] {
        client.initialize(target).await.unwrap();
    }
    let (ticket, _) = begin(client, repository, position(&['1'])).await;
    assert!(
        write(
            client,
            address(repository, &CHUNK_KEY),
            ticket,
            Rows::Chunks(vec![(CHUNK_KEY, XORB_KEY)])
        )
        .await
    );
    assert!(
        write(
            client,
            address(repository, &XORB_KEY),
            ticket,
            Rows::Xorb(XORB_KEY, descriptor())
        )
        .await
    );
    assert!(publish(client, repository, ticket).await);
    let target = address(repository, &VERIFIED_FILE.hash);
    client
        .command::<RecordFileIdentities>(target, identity(), vec![VERIFIED_FILE])
        .await
        .unwrap();
    let conflict = FileIdentity {
        sha256: [0x17; 32],
        ..VERIFIED_FILE
    };
    assert!(matches!(
        client
            .command::<RecordFileIdentities>(target, identity(), vec![conflict])
            .await,
        Err(Error::Invalid(_))
    ));
    let shared = Address::XetIndex(Partition::candidates(&CHUNK_KEY));
    client.initialize(shared).await.unwrap();
    client
        .command::<RecordCandidates>(shared, identity(), (repository, vec![CHUNK_KEY]))
        .await
        .unwrap();
    assert!(
        client
            .command::<PublishCandidates>(directory(repository), identity(), ticket)
            .await
            .unwrap()
            .output
    );
    let (next, _) = begin(client, repository, position(&['1', '2'])).await;
    assert!(publish(client, repository, next).await);
    let stale = client
        .command::<PublishCandidates>(directory(repository), identity(), ticket)
        .await
        .unwrap();
    assert!(!stale.output);
    // An abrupt exit can happen after publishing the source index but before
    // writing the candidate entries for its new catalog members.
    println!("{OWNER_READY}");
    std::future::pending::<()>().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cold_replacement_recovers_placements_and_resumes_shared_candidates() {
    let local = tempfile::tempdir().unwrap();
    let repository = Uuid::now_v7();
    let mut owner = Command::new(std::env::current_exe().unwrap())
        .args([
            "cells::xet_index::tests::durable_xet_projection_child",
            "--exact",
            "--ignored",
            "--nocapture",
        ])
        .env(ROOT, local.path())
        .env(REPOSITORY, repository.to_string())
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut log = BufReader::new(owner.stdout.take().unwrap()).lines();
    tokio::time::timeout(Duration::from_secs(60), async {
        while let Some(line) = log.next_line().await.unwrap() {
            if line == OWNER_READY {
                return;
            }
        }
        panic!("first owner exited before publishing its Xet index");
    })
    .await
    .unwrap();
    let started = Instant::now();
    owner.kill().await.unwrap();
    std::fs::remove_dir_all(local.path().join("node")).unwrap();

    let replacement = runtime::test_node(local.path(), port().await).await;
    let client = &replacement.client;
    let ticket = tokio::time::timeout(Duration::from_secs(75), async {
        loop {
            if let Ok(observed) = client
                .query::<Current>(directory(repository), None, position(&['1', '2']))
                .await
                && let Some(ticket) = observed.output
            {
                break ticket;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    })
    .await
    .unwrap();
    let target = address(repository, &CHUNK_KEY);
    let hash = client
        .query::<Chunk>(
            target,
            None,
            PlacementQuery {
                ticket,
                hash: CHUNK_KEY,
            },
        )
        .await
        .unwrap()
        .output
        .unwrap();
    assert_eq!(hash, XORB_KEY);
    let target = address(repository, &hash);
    assert_eq!(
        client
            .query::<Xorb>(target, None, PlacementQuery { ticket, hash })
            .await
            .unwrap()
            .output,
        Some(descriptor())
    );
    assert_eq!(
        client
            .query::<FileIdentities>(
                address(repository, &VERIFIED_FILE.hash),
                None,
                vec![VERIFIED_FILE.hash],
            )
            .await
            .unwrap()
            .output,
        vec![VERIFIED_FILE]
    );
    let directory = directory(repository);
    assert_eq!(
        client
            .query::<PlanCandidates>(directory, None, ticket)
            .await
            .unwrap()
            .output,
        CandidatePlan::Build {
            after: Some(position(&['1'])),
        }
    );
    let shared = Address::XetIndex(Partition::candidates(&CHUNK_KEY));
    assert_eq!(
        client
            .query::<Candidates>(shared, None, (CHUNK_KEY, Uuid::nil()))
            .await
            .unwrap()
            .output,
        vec![repository],
    );
    let appended = [0xbf; 32];
    let shared = Address::XetIndex(Partition::candidates(&appended));
    client.initialize(shared).await.unwrap();
    client
        .command::<RecordCandidates>(shared, identity(), (repository, vec![appended]))
        .await
        .unwrap();
    assert!(
        client
            .command::<PublishCandidates>(directory, identity(), ticket)
            .await
            .unwrap()
            .output
    );
    assert_eq!(
        client
            .query::<PlanCandidates>(directory, None, ticket)
            .await
            .unwrap()
            .output,
        CandidatePlan::Skip,
    );
    eprintln!(
        "cold Xet index recovered placements, file identity and candidate checkpoint in {}ms",
        started.elapsed().as_millis()
    );
    replacement
        .node
        .shutdown(ShutdownMode::Preserve)
        .await
        .unwrap();
}
