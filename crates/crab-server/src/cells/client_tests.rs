use super::*;
use crate::cells::repository::{GetIssue, actions::Lookup};
use http_body_util::{BodyExt, Full};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

struct Refusal {
    status: StatusCode,
    header: Option<&'static str>,
    closed: AtomicBool,
    calls: AtomicUsize,
}

impl Ingress for Refusal {
    fn close_admission(&self) {
        self.closed.store(true, Ordering::SeqCst);
    }

    fn is_closed(&self) -> bool {
        self.closed.load(Ordering::SeqCst)
    }

    fn call(&self, _: Request<Body>) -> Pin<Box<dyn Future<Output = IngressResponse> + Send>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let body = Full::new(bytes::Bytes::new())
            .map_err(|never| match never {})
            .boxed_unsync();
        let mut response = IngressResponse::new(body);
        *response.status_mut() = self.status;
        if let Some(header) = self.header {
            response.headers_mut().insert(header, "1".parse().unwrap());
        }
        Box::pin(std::future::ready(response))
    }
}

fn refusing(status: StatusCode, header: Option<&'static str>) -> (CellClient, Arc<Refusal>) {
    let ingress = Arc::new(Refusal {
        status,
        header,
        closed: AtomicBool::new(false),
        calls: AtomicUsize::new(0),
    });
    (
        CellClient {
            ingress: ingress.clone(),
            publications: Arc::default(),
            sent: Arc::default(),
            recent: Arc::default(),
            owner: application::LocalOwner::new(application::OwnerNode {
                name: "test".into(),
                advertise: "localhost".into(),
                generation: "1".into(),
            }),
        },
        ingress,
    )
}

#[tokio::test]
async fn snapshot_only_retries_one_unmarked_failure_of_its_cell() {
    for (status, header, attempts) in [
        (503, None, 2),
        (500, None, 2),
        (503, Some("x-cellar-overload"), 1),
        (503, Some("retry-after"), 1),
        (502, None, 1),
        (403, None, 1),
    ] {
        let (client, ingress) = refusing(StatusCode::from_u16(status).unwrap(), header);
        let result = client
            .query::<Lookup>(Uuid::now_v7(), None, Uuid::now_v7())
            .await;
        if status == 403 {
            assert!(matches!(result, Err(Error::AccessDenied)));
        } else {
            assert!(matches!(result, Err(Error::Unavailable)));
        }
        assert_eq!(
            ingress.calls.load(Ordering::SeqCst),
            attempts,
            "{status} {header:?}"
        );
    }
}

#[tokio::test]
async fn ordinary_read_keeps_native_routing_policy() {
    let (client, ingress) = refusing(StatusCode::SERVICE_UNAVAILABLE, None);
    let result = client.query::<GetIssue>(Uuid::now_v7(), None, 1).await;
    assert!(matches!(result, Err(Error::Unavailable)));
    assert_eq!(ingress.calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn closing_admission_during_backoff_prevents_replay() {
    let (client, ingress) = refusing(StatusCode::SERVICE_UNAVAILABLE, None);
    let query = client.query::<Lookup>(Uuid::now_v7(), None, Uuid::now_v7());
    let shutdown = async {
        tokio::task::yield_now().await;
        assert_eq!(ingress.calls.load(Ordering::SeqCst), 1);
        client.close_admission();
    };
    let (result, ()) = tokio::join!(query, shutdown);
    assert!(matches!(result, Err(Error::Unavailable)));
    assert_eq!(ingress.calls.load(Ordering::SeqCst), 1);
}
