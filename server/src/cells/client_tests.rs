use super::*;
use crate::cells::organization::{rulesets::Applicable, tenant::GetBinding};
use crate::cells::repository::{GetIssue, actions::Lookup};
use axum::http::Response;
use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use std::sync::{
    Mutex,
    atomic::{AtomicBool, Ordering},
};
use tokio::time::Instant;

#[derive(Default)]
struct Script {
    replies: Mutex<std::collections::VecDeque<IngressResponse>>,
    bodies: Arc<Mutex<Vec<Bytes>>>,
    closed: AtomicBool,
}

impl Ingress for Script {
    fn close_admission(&self) {
        self.closed.store(true, Ordering::Release);
    }

    fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }

    fn call(
        &self,
        request: Request<Body>,
    ) -> Pin<Box<dyn Future<Output = IngressResponse> + Send>> {
        let bodies = self.bodies.clone();
        let response = self.replies.lock().unwrap().pop_front().unwrap();
        Box::pin(async move {
            let body = request.into_body().collect().await.unwrap().to_bytes();
            bodies.lock().unwrap().push(body);
            response
        })
    }
}

fn reply(status: StatusCode, marker: Option<&str>) -> IngressResponse {
    let mut response = Response::builder().status(status);
    if let Some(marker) = marker {
        response = response
            .header("x-cellule-overload", marker)
            .header("retry-after", "1");
    }
    let body = Bytes::from_static(br#"{"revision":1,"rejected":false,"output":null}"#);
    response
        .body(
            Full::new(body)
                .map_err(|never| match never {})
                .boxed_unsync(),
        )
        .unwrap()
}

fn fixture(replies: Vec<IngressResponse>) -> (CellClient, Arc<Script>) {
    let script = Arc::new(Script::default());
    *script.replies.lock().unwrap() = replies.into();
    let client = CellClient {
        durability: crate::CellDurabilityMode::Bucket,
        queries: None,
        ingress: script.clone(),
        publications: Arc::default(),
        owner: application::LocalOwner::new(application::OwnerNode {
            name: "one".into(),
            advertise: "localhost".into(),
            generation: "one".into(),
        }),
        recent: Arc::default(),
        registry_reads: Arc::default(),
        sent: Arc::default(),
        held: Default::default(),
    };
    (client, script)
}

fn refused() -> IngressResponse {
    reply(StatusCode::SERVICE_UNAVAILABLE, Some("cell"))
}

#[tokio::test]
async fn agent_alarm_can_reach_the_live_server_without_keeping_it_alive() {
    let (client, _) = fixture(vec![]);
    let server = crate::tests::server::fixture_without_cells().await;
    let _wakes = client.agent_wakes(&server);
    let upgrade = client.owner.agent_server.get().unwrap();
    assert!(Arc::ptr_eq(&server, &upgrade().unwrap()));
    drop(server);
    assert!(upgrade().is_none());
}

#[tokio::test]
async fn failed_quorum_read_does_not_fall_through_to_ingress() {
    struct Failed;

    #[async_trait::async_trait]
    impl QuorumRead for Failed {
        async fn read(
            &self,
            _: Address,
            _: &[u8],
            _: Duration,
        ) -> Result<Option<application::Reply>> {
            Err(Error::Unavailable)
        }
    }

    let (mut client, _) = fixture(vec![]);
    client.durability = crate::CellDurabilityMode::Quorum;
    client.queries = Some(Arc::new(Failed));
    let result = client
        .call(
            Address::Organization(Uuid::now_v7()),
            GetBinding::ID,
            Delivery::Once,
            (),
            None,
            REQUEST_BUDGET,
        )
        .await;
    assert!(matches!(result, Err(Error::Unavailable)));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn catalog_readers_share_only_the_next_undispatched_view() {
    use crate::cells::catalog::Partition;
    let (client, script) = fixture((0..6).map(|_| reply(StatusCode::OK, None)).collect());
    let partition = Partition::Rows(1);
    let target = Address::Catalog(partition);
    let read = |target, minimum| {
        client.call(
            target,
            ReadView::ID,
            Delivery::Once,
            (),
            minimum,
            REQUEST_BUDGET,
        )
    };
    client.hold(Some(ReadView::ID));
    let mut active = Box::pin(read(target, None));
    assert!(futures_util::poll!(&mut active).is_pending());

    let mut batch = Box::pin(futures_util::future::join_all(
        (0..64).map(|_| read(target, None)),
    ));
    assert!(futures_util::poll!(&mut batch).is_pending());
    assert!(script.bodies.lock().unwrap().is_empty());
    client.hold(None);
    read(Address::Catalog(Partition::Rows(2)), None)
        .await
        .unwrap();
    read(target, Some(1)).await.unwrap();
    let push = crate::cells::recent::authorize(read(target, None)).await;
    push.unwrap().0.unwrap();
    assert_eq!(script.bodies.lock().unwrap().len(), 3);

    drop(active);
    for result in batch.await {
        assert_eq!(result.unwrap().0.revision, 1);
    }
    assert_eq!(script.bodies.lock().unwrap().len(), 4);
    read(target, None).await.unwrap();
    let identity = MutationIdentity {
        request_id: Uuid::now_v7(),
        issued_at_ms: 1,
        expires_at_ms: 60_001,
    };
    client
        .call(
            target,
            ReadView::ID,
            Delivery::Mutation(identity),
            (),
            None,
            REQUEST_BUDGET,
        )
        .await
        .unwrap();
    assert_eq!(script.bodies.lock().unwrap().len(), 6);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn quorum_policy_and_owner_reads_only_join_identical_waiting_requests() {
    for (target, operation) in [
        (Address::Organization(Uuid::now_v7()), Applicable::ID),
        (Address::Organization(Uuid::now_v7()), GetBinding::ID),
        (
            Address::Repository(Uuid::now_v7()),
            application::REPOSITORY_OWNER,
        ),
    ] {
        let (mut client, script) = fixture((0..4).map(|_| reply(StatusCode::OK, None)).collect());
        client.durability = crate::CellDurabilityMode::Quorum;
        let read = |input| {
            client.call(
                target,
                operation,
                Delivery::Once,
                input,
                None,
                REQUEST_BUDGET,
            )
        };
        client.hold(Some(operation));
        let mut first = Box::pin(read(1));
        assert!(futures_util::poll!(&mut first).is_pending());
        let mut batch = Box::pin(futures_util::future::join_all((0..12).map(|_| read(1))));
        assert!(futures_util::poll!(&mut batch).is_pending());
        assert_eq!(client.sent().len(), 1);
        client.hold(None);
        read(2).await.unwrap();
        first.await.unwrap();
        assert!(batch.await.into_iter().all(|result| result.is_ok()));
        read(1).await.unwrap();
        assert_eq!(script.bodies.lock().unwrap().len(), 4);
    }
}

#[tokio::test(start_paused = true)]
async fn a_catalog_reader_that_times_out_in_queue_sends_nothing() {
    let (client, script) = fixture(vec![reply(StatusCode::OK, None)]);
    let partition = crate::cells::catalog::Partition::Rows(1);
    let read = || {
        client.call(
            Address::Catalog(partition),
            ReadView::ID,
            Delivery::Once,
            (),
            None,
            REQUEST_BUDGET,
        )
    };
    client.hold(Some(ReadView::ID));
    let mut active = Box::pin(read());
    assert!(futures_util::poll!(&mut active).is_pending());
    assert!(matches!(read().await, Err(Error::Runtime { .. })));
    assert_eq!(client.sent().len(), 1);
    drop(active);
    client.hold(None);
    read().await.unwrap();
    assert_eq!(script.bodies.lock().unwrap().len(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_busy_registry_does_not_block_other_registries_or_send_expired_reads() {
    let (client, script) = fixture(vec![
        reply(StatusCode::OK, None),
        reply(StatusCode::OK, None),
        reply(StatusCode::OK, None),
    ]);
    let target = Address::PackageRegistry(Uuid::from_u128(1));
    let held = client
        .registry_reads
        .queue(target)
        .unwrap()
        .lock_owned()
        .await;
    let read = |address| {
        client.call(
            address,
            crate::cells::package_registry::GetRegistry::ID,
            Delivery::Once,
            (),
            None,
            REQUEST_BUDGET,
        )
    };
    read(Address::PackageRegistry(Uuid::from_u128(2)))
        .await
        .unwrap();
    // A shared UUID suffix must not tie unrelated registries together.
    let collision = Address::PackageRegistry(Uuid::from_u128(257));
    read(collision).await.unwrap();
    assert!(matches!(read(target).await, Err(Error::Runtime { .. })));
    assert_eq!(script.bodies.lock().unwrap().len(), 2);
    drop(held);
    read(target).await.unwrap();
    assert_eq!(script.bodies.lock().unwrap().len(), 3);
    assert_eq!(client.registry_reads.registries.lock().unwrap().len(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_cell_refusal_delays_one_identical_retry() {
    for mutation in [false, true] {
        let (client, script) = fixture(vec![refused(), reply(StatusCode::OK, None)]);
        let start = Instant::now();
        let request = Bytes::from_static(b"same submission");
        client
            .send(
                Address::Repository(Uuid::now_v7()),
                request.clone(),
                mutation,
                false,
                1,
                REQUEST_BUDGET,
            )
            .await
            .unwrap();
        assert_eq!(start.elapsed(), Duration::from_secs(1));
        assert_eq!(*script.bodies.lock().unwrap(), [request.clone(), request]);
    }
}

#[tokio::test(start_paused = true)]
async fn registry_overload_counts_only_dispatched_retries() {
    let (client, _) = fixture(vec![refused(), reply(StatusCode::OK, None)]);
    client
        .send(
            Address::PackageRegistryCatalog,
            Bytes::new(),
            false,
            false,
            1,
            REQUEST_BUDGET,
        )
        .await
        .unwrap();
    assert_eq!(client.registry_retries(), 1);
}

#[tokio::test(start_paused = true)]
async fn only_cell_overload_retries_a_read() {
    for marker in [None, Some("application")] {
        let (client, _) = fixture(vec![reply(StatusCode::SERVICE_UNAVAILABLE, marker)]);
        let result = client
            .send(
                Address::Directory,
                Bytes::new(),
                false,
                false,
                1,
                REQUEST_BUDGET,
            )
            .await;
        assert!(matches!(result, Err(Error::Unavailable)));
    }
}

#[tokio::test(start_paused = true)]
async fn a_second_refusal_leaves_a_mutation_pending() {
    let (client, _) = fixture(vec![refused(), refused()]);
    let result = client
        .send(
            Address::Directory,
            Bytes::new(),
            true,
            false,
            1,
            REQUEST_BUDGET,
        )
        .await;
    assert!(matches!(result, Err(Error::Pending { .. })));
}

#[tokio::test(start_paused = true)]
async fn a_refusal_does_not_extend_the_deadline_or_reopen_admission() {
    let (client, _) = fixture(vec![refused()]);
    let budget = Duration::from_millis(100);
    let result = client
        .send(Address::Directory, Bytes::new(), false, false, 1, budget)
        .await;
    assert!(matches!(result, Err(Error::Runtime { .. })));
    let (client, _) = fixture(vec![refused()]);
    let close = async {
        tokio::time::sleep(budget).await;
        client.close_admission();
    };
    let send = client.send(
        Address::Directory,
        Bytes::new(),
        false,
        false,
        1,
        REQUEST_BUDGET,
    );
    let (result, ()) = tokio::join!(send, close);
    assert!(matches!(result, Err(Error::Unavailable)));
}

#[tokio::test(start_paused = true)]
async fn snapshot_only_retries_one_unmarked_failure_of_its_cell() {
    for (status, header, attempts) in [
        (503, None, 2),
        (500, None, 2),
        (503, Some("x-cellule-overload"), 1),
        (503, Some("retry-after"), 1),
        (502, None, 1),
        (403, None, 1),
    ] {
        let responses = (0..2).map(|_| {
            let mut response = reply(StatusCode::from_u16(status).unwrap(), None);
            if let Some(header) = header {
                response.headers_mut().insert(header, "1".parse().unwrap());
            }
            response
        });
        let (client, ingress) = fixture(responses.collect());
        let result = client
            .query::<Lookup>(Uuid::now_v7(), None, Uuid::now_v7())
            .await;
        if status == 403 {
            assert!(matches!(result, Err(Error::AccessDenied)));
        } else {
            assert!(matches!(result, Err(Error::Unavailable)));
        }
        assert_eq!(
            ingress.bodies.lock().unwrap().len(),
            attempts,
            "{status} {header:?}"
        );
    }
}

#[tokio::test(start_paused = true)]
async fn ordinary_read_keeps_native_routing_policy() {
    let (client, ingress) = fixture(vec![reply(StatusCode::SERVICE_UNAVAILABLE, None)]);
    let result = client.query::<GetIssue>(Uuid::now_v7(), None, 1).await;
    assert!(matches!(result, Err(Error::Unavailable)));
    assert_eq!(ingress.bodies.lock().unwrap().len(), 1);
}

#[tokio::test(start_paused = true)]
async fn closing_admission_during_backoff_prevents_replay() {
    let (client, ingress) = fixture(vec![reply(StatusCode::SERVICE_UNAVAILABLE, None)]);
    let query = client.query::<Lookup>(Uuid::now_v7(), None, Uuid::now_v7());
    let shutdown = async {
        tokio::task::yield_now().await;
        assert_eq!(ingress.bodies.lock().unwrap().len(), 1);
        client.close_admission();
    };
    let (result, ()) = tokio::join!(query, shutdown);
    assert!(matches!(result, Err(Error::Unavailable)));
    assert_eq!(ingress.bodies.lock().unwrap().len(), 1);
}

#[tokio::test(start_paused = true)]
async fn actions_snapshot_propagates_cell_refusal_without_replay() {
    let (client, _) = fixture(vec![refused()]);
    let result = client
        .query::<Lookup>(Uuid::now_v7(), None, Uuid::now_v7())
        .await;
    assert!(matches!(result, Err(Error::Unavailable)));
}
