//! Each coordinator owns one short-lived reservation, including during recovery.
use super::*;
use crate::cells::{
    Address,
    directory::sql_quota::{Action, Change, Reservation},
};

async fn change(
    server: &Server,
    ticket: Reservation,
    action: Action,
) -> Result<bool, CatalogError> {
    let cells = server.cells().ok_or_else(busy)?;
    let identity = app::mutation_identity().map_err(super::super::app_failure)?;
    let result = cells
        .command::<Change>(Address::Directory, identity, (ticket, action))
        .await;
    app::command_output(result).map_err(super::super::app_failure)
}

pub(super) async fn contend(
    server: &Server,
    ticket: Reservation,
    share: crate::cells::directory::sql_quota::Share,
) -> Option<tokio::sync::OwnedSemaphorePermit> {
    let slots = &server.iceberg.background;
    if slots.available_permits() == 0 || !change(server, ticket, Action::Offer(share)).await.ok()? {
        return None;
    }
    // Coalesce concurrent alarms across hosts before claiming the local slot.
    // A lost offer reply leaves no execution hold and expires in the Directory.
    tokio::time::sleep(Duration::from_millis(80)).await;
    if let Ok(Ok(permit)) =
        tokio::time::timeout(Duration::from_secs(2), slots.clone().acquire_owned()).await
    {
        return Some(permit);
    }
    let _ = change(server, ticket, Action::Withdraw).await;
    None
}

pub(super) async fn run<T>(
    server: &Server,
    ticket: Reservation,
    offered: bool,
    work: impl Future<Output = Result<T, CatalogError>>,
) -> Result<T, CatalogError> {
    // Start the safety interval before the command. A slow acknowledgement
    // cannot extend the time we may keep dispatching against this slot.
    let mut start = tokio::time::Instant::now();
    let reserve = change(
        server,
        ticket,
        if offered {
            Action::Promote
        } else {
            Action::Reserve
        },
    );
    if !tokio::time::timeout(Duration::from_secs(20), reserve)
        .await
        .map_err(|_| busy())??
    {
        return Err(CatalogError::QuotaExceeded);
    }
    let renew = async {
        loop {
            tokio::time::sleep_until(start + Duration::from_secs(30)).await;
            let deadline = start + Duration::from_secs(60);
            start = tokio::time::Instant::now();
            if start >= deadline
                || !matches!(
                    tokio::time::timeout_at(deadline, change(server, ticket, Action::Renew)).await,
                    Ok(Ok(true))
                )
                || tokio::time::Instant::now() >= deadline
            {
                break;
            }
        }
    };
    let result = tokio::select! {
        biased;
        () = renew => Err(busy()),
        output = work => output,
    };
    // Expiry covers coordinator death and ambiguous releases. A failed
    // cleanup cannot invalidate a result that already committed.
    if !matches!(
        tokio::time::timeout(
            Duration::from_secs(3),
            change(
                server,
                ticket,
                if offered {
                    Action::Settle {
                        ran: result.is_ok(),
                    }
                } else {
                    Action::Release
                }
            )
        )
        .await,
        Ok(Ok(true))
    ) {
        tracing::warn!(attempt=%ticket.attempt, "SQL quota release pending expiry");
    }
    result
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use axum::http::{Method, StatusCode};
    use serde_json::json;

    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "starts two native Cell hosts"]
    async fn fleet_weight_follows_the_account_across_coordinators_and_refunds_a_fence() {
        use crate::cells::directory::sql_quota::Share;
        crate::server::peer_e2e_tests::query_cluster(&[2 << 30], async |h, hosts| {
            let peer = hosts[0].server.as_ref().unwrap();
            let local = &h.server;
            let org = Some(Uuid::now_v7());
            let ticket = |id| Reservation {
                account: [id; 32],
                organization: org,
                attempt: Uuid::now_v7(),
            };
            let offer = |weight| {
                Action::Offer(Share {
                    weight,
                    inputs: 1,
                    submitted: crate::cells::unix_now_ms().unwrap(),
                })
            };
            let a = ticket(1);
            let b = ticket(2);
            assert!(change(local, a, offer(1)).await.unwrap());
            assert!(change(peer, b, offer(4)).await.unwrap());
            assert!(!change(local, a, Action::Promote).await.unwrap());
            assert!(change(peer, b, Action::Promote).await.unwrap());
            assert!(!change(local, b, Action::Promote).await.unwrap());
            assert!(change(peer, b, Action::Settle { ran: true }).await.unwrap());
            // Reverse hosts and equalize weights. Prior consumption follows
            // the account, even with a new delivery and coordinator.
            let c = ticket(2);
            let d = ticket(1);
            assert!(change(local, c, offer(1)).await.unwrap());
            assert!(change(peer, d, offer(1)).await.unwrap());
            assert!(!change(local, c, Action::Promote).await.unwrap());
            assert!(change(peer, d, Action::Promote).await.unwrap());
            assert!(
                change(local, d, Action::Settle { ran: false })
                    .await
                    .unwrap()
            );
            assert!(!change(peer, d, Action::Renew).await.unwrap());
            let e = ticket(2);
            let f = ticket(1);
            assert!(change(peer, e, offer(1)).await.unwrap());
            assert!(change(local, f, offer(1)).await.unwrap());
            assert!(!change(peer, e, Action::Promote).await.unwrap());
            assert!(change(local, f, Action::Promote).await.unwrap());
            assert!(
                change(local, f, Action::Settle { ran: true })
                    .await
                    .unwrap()
            );
            h.close().await;
        })
        .await;
    }

    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "starts two native Cell hosts"]
    async fn fleet_quota_blocks_another_coordinator_and_releases_both_scopes() {
        crate::server::peer_e2e_tests::query_cluster(&[2 << 30], async |h, hosts| {
            let peer = hosts[0].server.as_ref().unwrap();
            let alice = h.login().await;
            let issuer = h.server.auth.as_ref().unwrap().issuer();
            let account = *blake3::hash(&crate::iceberg::tree::canonical(&(issuer, "alice-id")).unwrap()).as_bytes();
            let org = Some(Uuid::now_v7());
            let ticket = |account| Reservation {account, organization: org, attempt: Uuid::now_v7()};
            let a = ticket(account);
            let b = ticket(account);
            let c = ticket([2;32]);
            let d = ticket([3;32]);
            for slot in [a, a, b, c] {
                assert!(change(peer,slot,Action::Reserve).await.unwrap());
            }
            assert!(!change(&h.server, d, Action::Reserve).await.unwrap());
            let response = h.write(Method::POST, "/api/repos/team/private/tables/query", &alice, json!({
                "request_id":Uuid::now_v7(),"rev":"dev","inputs":[{"alias":"t","namespace":["analytics"],"table":"first"}],"sql":"SELECT id FROM t"
            })).await;
            assert_eq!(response.status(),StatusCode::TOO_MANY_REQUESTS);
            assert_eq!(response.headers()["retry-after"], "1");
            assert_eq!(response.json::<serde_json::Value>().await.unwrap()["error"]["reason"], "QUOTA_EXCEEDED");
            assert!(change(&h.server,a,Action::Release).await.unwrap());
            assert!(change(&h.server,d,Action::Reserve).await.unwrap());
            assert!(!change(peer,a,Action::Renew).await.unwrap());
            assert!(change(peer,b,Action::Renew).await.unwrap());
            for slot in [b,c,d] {
                assert!(change(peer,slot,Action::Release).await.unwrap());
            }
            h.close().await;
        }).await;
    }
}
