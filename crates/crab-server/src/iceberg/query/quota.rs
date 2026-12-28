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

pub(super) async fn run<T>(
    server: &Server,
    ticket: Reservation,
    work: impl Future<Output = Result<T, CatalogError>>,
) -> Result<T, CatalogError> {
    // Start the safety interval before the command. A slow acknowledgement
    // cannot extend the time we may keep dispatching against this slot.
    let mut start = tokio::time::Instant::now();
    let reserve = change(server, ticket, Action::Reserve);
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
            change(server, ticket, Action::Release)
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
