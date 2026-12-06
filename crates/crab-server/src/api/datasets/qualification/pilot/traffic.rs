use std::convert::Infallible;

use crab_git::fetch_wire::FetchResponse;
use crab_read::upload_pack_wire::{write_delimiter, write_flush, write_packet};
use tokio_util::sync::CancellationToken;

use super::*;

const PEER_READERS: usize = 4;

async fn sample(
    request: reqwest::RequestBuilder,
    check: impl FnOnce(&[u8]) -> bool,
) -> (u128, u16, bool) {
    let started = Instant::now();
    let (status, correct) = match request.timeout(Duration::from_secs(30)).send().await {
        Ok(response) => {
            let status = response.status();
            let bytes = response.bytes().await;
            (
                status.as_u16(),
                status.is_success() && bytes.is_ok_and(|body| check(&body)),
            )
        }
        Err(_) => (0, false),
    };
    (started.elapsed().as_nanos(), status, correct)
}

fn verified_pack(body: &[u8]) -> bool {
    let mut decoder = FetchResponse::new();
    let mut pack = Vec::new();
    let decoded = decoder.feed(body, &mut |chunk| {
        pack.extend_from_slice(chunk);
        Ok::<_, Infallible>(())
    });
    decoded.is_ok()
        && decoder.finish().is_ok()
        && pack.starts_with(b"PACK")
        && pack.len() > 32
        && pack[8..12].iter().any(|&byte| byte != 0)
}

fn summarize(samples: &[(u128, u16, bool)]) -> Value {
    let mut durations: Vec<_> = samples.iter().map(|sample| sample.0).collect();
    durations.sort_unstable();
    let mut statuses: BTreeMap<u16, usize> = BTreeMap::new();
    for &(_, status, _) in samples {
        *statuses.entry(status).or_default() += 1;
    }
    json!({
        "readers": samples.len(),
        "correct": samples.iter().filter(|sample| sample.2).count(),
        "statuses": statuses,
        "durations_ns": durations,
    })
}

async fn peers(h: &Harness, cookie: &str, token: &str, commit: &str) -> Value {
    // Frame the fetch using the endpoint's default SHA-1 object format.
    let cancel = CancellationToken::new();
    let mut fetch = Vec::new();
    write_packet(&mut fetch, b"command=fetch\n", None, &cancel)
        .await
        .unwrap();
    write_delimiter(&mut fetch, &cancel).await.unwrap();
    for argument in [
        "ofs-delta\n".to_owned(),
        format!("want {commit}\n"),
        "done\n".to_owned(),
    ] {
        write_packet(&mut fetch, argument.as_bytes(), None, &cancel)
            .await
            .unwrap();
    }
    write_flush(&mut fetch, &cancel).await.unwrap();
    let git = (0..PEER_READERS).map(|_| {
        sample(
            h.http
                .post(format!("{}/git/team/private.git/git-upload-pack", h.origin))
                .basic_auth("crab", Some(token))
                .header("git-protocol", "version=2")
                .header("content-type", "application/x-git-upload-pack-request")
                .body(fetch.clone()),
            verified_pack,
        )
    });
    let metadata = (0..PEER_READERS).map(|_| {
        sample(
            h.http
                .get(format!("{}/api/repos/team/private/refs", h.origin))
                .header("cookie", cookie),
            |body| {
                serde_json::from_slice::<Value>(body)
                    .is_ok_and(|refs| refs["head"]["oid"] == commit)
            },
        )
    });
    let (git, metadata) = tokio::join!(join_all(git), join_all(metadata));
    json!({ "git_fetch": summarize(&git), "repository_refs": summarize(&metadata) })
}

pub(super) async fn measure(
    h: &Harness,
    counter: &CountingObjectStore,
    cookie: &str,
    commit: &str,
    same: &Case,
    spread: &[Case],
) -> Value {
    assert_eq!(spread.len(), READERS);
    for readers in [1, 8, 16, READERS] {
        let cohorts = [
            ("same_key", vec![same; readers]),
            ("spread", spread.iter().step_by(READERS / readers).collect()),
        ];
        for (shape, cohort) in cohorts {
            evict_dataset_caches(h).await;
            for condition in ["cold", "warm"] {
                eprintln!("dataset-load-probe {condition} {shape} readers={readers}");
                let sample = measure_wave(h, counter, cookie, commit, cohort.iter().copied()).await;
                eprintln!("dataset-load-result {condition} {shape} {sample}");
            }
        }
    }

    let token = h
        .write(
            reqwest::Method::POST,
            "/api/git-token",
            cookie,
            json!({ "owner": "team", "repository": "private", "access": "read" }),
        )
        .await
        .error_for_status()
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    let token = token["token"].as_str().unwrap();
    counter.reset();
    let baseline = json!({
        "peers": peers(h, cookie, token, commit).await,
        "reads": measure_reads(counter),
    });
    eprintln!("dataset-peer-baseline {baseline}");

    evict_dataset_caches(h).await;
    let mut waves = serde_json::Map::new();
    for condition in ["cold", "warm"] {
        eprintln!("dataset-mixed-probe {condition}");
        let (dataset, peers) = tokio::join!(
            measure_wave(h, counter, cookie, commit, spread.iter()),
            peers(h, cookie, token, commit),
        );
        let mut dataset = dataset;
        // The wave may finish before its peers. Only the final counter covers
        // every participant in this run, so publish one aggregate.
        dataset.as_object_mut().unwrap().remove("reads");
        let evidence = json!({
            "dataset": dataset, "peers": peers, "reads": measure_reads(counter),
            "puts": counter.put_requests(),
        });
        eprintln!("dataset-mixed-result {condition} {evidence}");
        waves.insert(condition.to_owned(), evidence);
    }
    json!({"baseline": baseline, "waves": waves})
}
