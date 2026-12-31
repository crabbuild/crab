use crate::{
    billing::{Billing, delivery::METER_REVISION, now, write},
    cells::billing::{
        checkout,
        inventory::{Change, Find, Header, Lookup, Origin},
        meter, service,
    },
};
use uuid::Uuid;

impl Billing {
    pub(crate) async fn fixture_service(
        &self,
        payer: Uuid,
        actor: Uuid,
        customer: Option<String>,
        active: Option<i64>,
        deadlines: Option<(i64, i64)>,
    ) {
        let mut setup = self
            .read::<checkout::ByPayer>(payer)
            .await
            .unwrap()
            .unwrap_or_else(|| checkout::Setup {
                organization: payer,
                actor,
                attempt: Uuid::now_v7(),
                created: active.unwrap_or_else(now),
                customer,
                session: None,
                ready: true,
            });
        setup.ready = true;
        let row = service::Legacy {
            payer,
            paid_ms: Some(setup.created * 1000),
            retry_ms: 0,
            activated: active,
            cancel: deadlines.map(|d| d.0),
            end: deadlines.map(|d| d.1),
        };
        write::<service::Fixture>(&self.cells, (setup, row))
            .await
            .unwrap();
    }

    pub(crate) async fn fixture_active(&self, payer: Uuid, active: i64) {
        self.fixture_service(payer, Uuid::now_v7(), None, Some(active), None)
            .await;
    }

    pub(crate) async fn fixture_deadlines(&self, payer: Uuid, cancel: i64, end: i64) {
        let active = self.account(payer).await.unwrap().unwrap().activated_at;
        self.fixture_service(payer, Uuid::now_v7(), None, active, Some((cancel, end)))
            .await;
    }

    pub(crate) async fn fixture_header(&self, find: Find) -> Header {
        self.read::<Lookup>(find).await.unwrap().unwrap()
    }

    pub(crate) async fn fixture_save(&self, h: Header) {
        assert!(self.inventory(Change::Fixture(Box::new(h))).await.unwrap());
    }

    pub(super) async fn date_inventory(&self, id: Uuid, at: i64) {
        let mut h = self.fixture_header(Find::Payload(id)).await;
        let ms = at * 1000;
        if matches!(h.origin, Origin::Empty(_)) {
            h.origin = Origin::Empty(ms)
        }
        h.git.as_mut().unwrap().completed = Some(ms);
        h.asset.as_mut().unwrap().completed = Some(ms);
        self.fixture_save(h).await;
    }

    pub(super) async fn fixture_attempts(&self, rows: Vec<meter::Attempt>) {
        write::<meter::Import>(&self.cells, meter::Page::Fixture(rows))
            .await
            .unwrap();
    }
}

pub(super) fn delivery(payer: Uuid, repo: Uuid, start: i64, bytes: i64) -> meter::Attempt {
    meter::Attempt {
        source: meter::Source {
            organization: payer,
            repository: repo,
            repository_name: None,
            ownership_epoch: 1,
            placement_generation: Some(1),
        },
        attempt: Uuid::now_v7(),
        surface: Some("browser".into()),
        meter_revision: Some(METER_REVISION),
        period_start: start,
        admitted_at: start,
        export: false,
        confirmed_bytes: bytes,
        checkpoint_us: now() * 1_000_000,
        terminal: true,
        incomplete: false,
        waiver_digest: None,
        waived_us: None,
    }
}
