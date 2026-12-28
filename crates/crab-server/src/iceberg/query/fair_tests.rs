use super::*;

fn candidate(id: u8, org: u128, weight: u8, inputs: u8) -> Job {
    Job {
        id: Uuid::now_v7(),
        org: Some(Uuid::from_u128(org)),
        account: [id; 32],
        share: Share {
            weight,
            inputs,
            submitted: 1,
        },
    }
}

#[test]
fn shares_follow_weight_within_an_organization_without_multiplying_its_budget() {
    let mut q = Queue::default();
    for job in [
        candidate(1, 1, 1, 1),
        candidate(2, 1, 3, 1),
        candidate(3, 2, 1, 1),
    ] {
        q.waiting.push(Waiter {
            job,
            send: oneshot::channel().0,
        });
    }
    let mut served = [0; 3];
    for _ in 0..80 {
        let i = q.next(100).unwrap();
        served[i] += 1;
        q.debit(q.waiting[i].job, 1000);
    }
    assert_eq!(served, [10, 30, 40]);
}

#[tokio::test(flavor = "multi_thread")]
async fn one_slot_prioritizes_cost_and_aging_and_refunds_failed_admission() {
    let scheduler = Scheduler::default();
    let slots = Arc::new(Semaphore::new(1));
    let now = crate::cells::unix_now_ms().unwrap();
    let mut large = candidate(1, 1, 1, 2);
    let mut small = candidate(2, 1, 1, 1);
    large.share.submitted = now - 500;
    small.share.submitted = now;
    let order = Mutex::new(Vec::new());
    let run = async |j: Job| {
        let turn = scheduler
            .acquire(&slots, j.org, j.account, j.id, j.share)
            .await
            .unwrap();
        order.lock().unwrap().push(j.account[0]);
        drop(turn);
    };
    tokio::join!(run(large), run(small));
    large.share.submitted = now - 61_000;
    tokio::join!(run(small), run(large));
    assert_eq!(*order.lock().unwrap(), vec![2, 1, 1, 2]);
    assert!(scheduler.0.lock().unwrap().spent.values().all(|v| v.0 == 0));
    assert_eq!(slots.available_permits(), 1);
}
