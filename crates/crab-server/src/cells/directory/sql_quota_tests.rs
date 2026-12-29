use super::*;

fn candidate(id: u8, org: u128, weight: u8, inputs: u8) -> Job {
    Job {
        at: 1,
        ticket: Reservation {
            attempt: Uuid::now_v7(),
            organization: Some(Uuid::from_u128(org)),
            account: [id; 32],
        },
        share: Share {
            weight,
            inputs,
            submitted: 1,
        },
    }
}

#[test]
fn shares_follow_weight_within_an_organization_without_multiplying_its_budget() {
    let mut q = Board::default();
    for job in [
        candidate(1, 1, 1, 1),
        candidate(2, 1, 3, 1),
        candidate(3, 2, 1, 1),
    ] {
        q.waiting.push(job);
    }
    let mut served = [0; 3];
    for _ in 0..80 {
        let i = q.next(100).unwrap();
        served[i] += 1;
        q.debit(q.waiting[i], 1000, 100);
    }
    assert_eq!(served, [10, 30, 40]);
}

#[test]
fn priority_ages_and_failed_promotions_refund_the_estimate() {
    let mut board = Board::default();
    let large = candidate(1, 1, 1, 2);
    let small = candidate(2, 1, 1, 1);
    board.waiting.extend([large, small]);
    assert_eq!(board.next(10), Some(1));
    board.waiting[1].share.submitted = 60_000;
    assert_eq!(board.next(61_000), Some(0));
    board.debit(large, large.estimate(), 100);
    board.finish(large, 200, false);
    assert!(board.spent.values().all(|v| v.0 == 0));
}

#[test]
fn lost_offers_expire_and_lost_releases_charge_once_across_reload() {
    let mut board = Board::default();
    let job = candidate(1, 1, 1, 1);
    assert!(board.offer(job.ticket, job.share, 1));
    assert!(!board.offer(job.ticket, job.share, 1));
    board.active.push(candidate(2, 2, 1, 1));
    board.debit(board.active[0], 1000, 1);
    let mut loaded: Board = serde_json::from_slice(&serde_json::to_vec(&board).unwrap()).unwrap();
    loaded.prune(3001);
    assert!(loaded.waiting.is_empty());
    loaded.prune(60_001);
    loaded.prune(60_002);
    assert!(loaded.active.is_empty());
    assert_eq!(loaded.spent.len(), 2);
    assert!(loaded.spent.values().all(|v| v.0 == 480_000));
    loaded.prune(180_001);
    assert!(loaded.spent.is_empty());
}

#[test]
fn full_service_board_fits_a_directory_document() {
    let mut board = Board::default();
    for i in 0..ACTIVE + OFFERS {
        let mut job = candidate(i as u8, i as u128, 8, 2);
        job.at = i64::MAX;
        job.share.submitted = i64::MAX;
        if i < ACTIVE {
            board.active.push(job);
        } else {
            assert!(board.offer(job.ticket, job.share, i64::MAX));
        }
    }
    for i in 0..SCORES {
        board
            .spent
            .insert(format!("{i:064x}"), (i64::MAX, i64::MAX));
    }
    assert!(
        serde_json::to_vec(&board).unwrap().len() < crate::cells::application::MAX_DOCUMENT_BYTES
    );
}
