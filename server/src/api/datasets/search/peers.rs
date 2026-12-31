//! Stateless CPU workers. Only the coordinator opens repository data. Workers
//! receive vectors, never paths, credentials, projected columns or row keys.
use super::*;
use crate::peer::tls::PeerTlsIdentity;
use axum::{body::to_bytes, extract::ConnectInfo};
use bytes::{Buf, BufMut, Bytes};
use tokio::time::timeout;

const PATH: &str = "/internal/lance/score";
const TARGET: &str = "x-crab-worker-generation";
const LIMIT: usize = MAX_FILE as usize + 4096 * 4 + 5;
const WAIT: Duration = Duration::from_secs(2);

pub(crate) fn scoring_router(server: Arc<Server>) -> Router {
    Router::new().route(PATH, post(receive)).with_state(server)
}

async fn receive(
    State(server): State<Arc<Server>>,
    ConnectInfo(_peer): ConnectInfo<PeerTlsIdentity>,
    request: axum::extract::Request,
) -> Result<Bytes, StatusCode> {
    let busy = StatusCode::SERVICE_UNAVAILABLE;
    let fleet = server.iceberg.fleet.as_ref().ok_or(busy)?;
    if server.billing.is_some()
        || !server.accepts_new_cells()
        || request.headers().get(TARGET).and_then(|v| v.to_str().ok())
            != Some(fleet.node.generation.as_str())
    {
        return Err(busy);
    }
    let _permit = server.dataset_requests.try_acquire().map_err(|_| busy)?;
    let data = timeout(WAIT, to_bytes(request.into_body(), LIMIT))
        .await
        .map_err(|_| busy)?
        .map_err(|_| StatusCode::BAD_REQUEST)?;
    tokio::task::spawn_blocking(move || score(data))
        .await
        .map_err(|_| busy)?
        .ok_or(StatusCode::BAD_REQUEST)
}

fn score(mut packet: Bytes) -> Option<Bytes> {
    if packet.len() < 5 {
        return None;
    }
    let mut reply = blake3::hash(&packet).as_bytes().to_vec();
    let metric = match packet.get_u8() {
        0 => "l2",
        1 => "dot",
        2 => "cosine",
        _ => return None,
    };
    let dim = packet.get_u32_le() as usize;
    if !(1..=4096).contains(&dim)
        || !packet.len().is_multiple_of(dim * 4)
        || !(2..=MAX_ROWS + 1).contains(&(packet.len() / (dim * 4)))
    {
        return None;
    }
    let read = |data: &mut Bytes| (0..dim).map(|_| data.get_f32_le()).collect::<Vec<_>>();
    let query = read(&mut packet);
    let mut values = vec![0.0; dim];
    while packet.has_remaining() {
        for value in &mut values {
            *value = packet.get_f32_le();
        }
        let d = distance(metric, &query, &values);
        if !d.is_finite() {
            return None;
        }
        reply.put_f64_le(d);
    }
    Some(reply.into())
}

fn packet(metric: u8, query: &[f32], batch: &RecordBatch) -> Option<Bytes> {
    let size = (batch.num_rows() + 1) * query.len() * 4 + 5;
    if size > LIMIT {
        return None;
    }
    let mut bytes = Vec::with_capacity(size);
    bytes.push(metric);
    bytes.put_u32_le(query.len() as u32);
    for value in query {
        bytes.put_f32_le(*value)
    }
    for i in 0..batch.num_rows() {
        for value in vector(batch, i).ok()? {
            bytes.put_f32_le(*value)
        }
    }
    Some(bytes.into())
}

fn decode(data: &[u8], id: blake3::Hash, rows: usize) -> Option<Vec<f64>> {
    if data.len() != 32 + 8 * rows || !data.starts_with(id.as_bytes()) {
        return None;
    }
    let mut body = &data[32..];
    (0..rows)
        .map(|_| {
            let d = body.get_f64_le();
            d.is_finite().then_some(d)
        })
        .collect()
}

pub(super) async fn dispatch(
    server: &Server,
    selected: &Candidates,
    metric: &str,
) -> Vec<Option<Vec<f64>>> {
    let Some(fleet) = &server.iceberg.fleet else {
        return vec![];
    };
    if server.billing.is_some() || selected.batches.len() < 2 {
        return vec![];
    }
    let peers = fleet.peers().await;
    if peers.is_empty() {
        return vec![];
    }
    let metric = match metric {
        "l2" => 0,
        "dot" => 1,
        "cosine" => 2,
        _ => return vec![],
    };
    // Rotate the first worker by query, then stripe adjacent leaves. Repeated
    // vectors in a large split should not send all scoring to the same peer.
    let mut hash = blake3::Hasher::new();
    for value in &selected.query {
        hash.update(&value.to_le_bytes());
    }
    let first = (&hash.finalize().as_bytes()[..]).get_u64_le() as usize % peers.len();
    let tasks = stream::iter(0..selected.batches.len())
        .map(|i| {
            let batch = selected.batches[i].clone();
            let rows = batch.num_rows();
            let query = selected.query.clone();
            let peers = &peers;
            async move {
                let (data, id) = tokio::task::spawn_blocking(move || {
                    let data = packet(metric, &query, &batch)?;
                    let id = blake3::hash(&data);
                    Some((data, id))
                })
                .await
                .ok()??;
                let peer = &peers[(first + i) % peers.len()];
                let authority = peer.address.parse::<axum::http::uri::Authority>().ok()?;
                let mut reply = fleet
                    .client
                    .post(format!("http://{authority}{PATH}"))
                    .header(TARGET, &peer.generation)
                    .body(data)
                    .send()
                    .await
                    .ok()?
                    .error_for_status()
                    .ok()?;
                let mut result = Vec::new();
                while let Some(chunk) = reply.chunk().await.ok()? {
                    if chunk.len() + result.len() > 32 + 8 * rows {
                        return None;
                    }
                    result.extend_from_slice(&chunk);
                }
                decode(&result, id, rows)
            }
        })
        .buffered(4)
        .collect::<Vec<_>>();
    // A single deadline bounds the entire wave even if every peer is lost.
    timeout(WAIT, tasks).await.unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(flavor = "multi_thread")]
    async fn peer_loss_recomputes_the_missing_leaf_without_changing_the_ranking() {
        use crate::server::peer_e2e_tests::query_cluster;
        use arrow_array::types::Float32Type;
        use std::sync::atomic::Ordering;

        query_cluster(&[2 << 30], async |h, hosts| {
            let search: SearchSpec=serde_json::from_value(json!({
                "field":"vector","dimension":1,"metric":"l2","model":"survey","revision":"1","columns":[]
            })).unwrap();
            let candidates = || Candidates {
                query: vec![4.0],
                selection: rows::Selection::Rows,
                total: 3,
                ordinals: vec![0, 1, 2],
                batches: [2.0, 5.0, 3.0]
                    .into_iter()
                    .map(|x| {
                        let list = FixedSizeListArray::from_iter_primitive::<Float32Type, _, _>(
                            [Some([Some(x)])],
                            1,
                        );
                        RecordBatch::try_from_iter([(
                            "vector",
                            Arc::new(list) as arrow_array::ArrayRef,
                        )])
                        .unwrap()
                    })
                    .collect(),
                records: vec![json!({}); 3],
                scores: vec![],
                lexical: Default::default(),
                lists_read: 3,
            };
            let ranked = |c| {
                let request = serde_json::from_value(json!({
                    "rev":"a".repeat(40),"config":"default","split":"train","spec":"b".repeat(64),
                    "query":{"vector":[4.0],"model":"survey","revision":"1"},"k":2
                }))
                .unwrap();
                rank(uuid::Uuid::nil(), request, search.clone(), c, None).unwrap()
            };
            let local = ranked(candidates());
            for lose in [false, true] {
                hosts[0].lose_partial.store(lose, Ordering::Release);
                let mut c = candidates();
                c.scores = dispatch(&h.server, &c, "l2").await;
                assert_eq!(c.scores.iter().flatten().count(), 3 - usize::from(lose));
                assert_eq!(ranked(c), local);
            }
            h.close().await;
        })
        .await;
    }

    #[test]
    fn scores_are_bound_to_one_complete_leaf_and_query() {
        let mut data = vec![0];
        data.put_u32_le(1);
        for v in [4., 2., 5.] {
            data.put_f32_le(v)
        }
        let id = blake3::hash(&data);
        let reply = score(data.into()).unwrap();
        assert_eq!(decode(&reply, id, 2).unwrap(), [4., 1.]);
        assert!(decode(&reply[..40], id, 2).is_none());
        assert!(decode(&reply, blake3::hash(b"other"), 2).is_none());
    }
}
