use super::*;
use crate::tests::server as fixtures;

const PATH: &str = ".github/workflows/ci.yml";

pub(in crate::cells::repository) struct Exercise;

impl Mutation for Exercise {
    const CLASS: &'static str = CLASS;
    const ID: u32 = 65_525;
    type Input = ();
    type Output = Vec<Skip>;

    fn execute(ctx: &mut Transaction<'_>, (): ()) -> Result<MutationResult<Self::Output>> {
        let record = |epoch, at, pull, reason| {
            let skip = Skip {
                event: Uuid::now_v7(),
                epoch,
                trigger: "push".into(),
                reference: "refs/heads/main".into(),
                commit: "a".repeat(40),
                pull,
                at,
                reasons: [(PATH.into(), reason)].into(),
            };
            skip.record(ctx)
        };
        // A new owner cannot read what the previous one left behind.
        record(1, 52, None, Reason::Archived)?;
        for at in 1..=51 {
            record(2, at, None, Reason::Filtered)?;
        }
        for number in 1..=60 {
            record(2, 100 + number as i64, Some(number), Reason::Definition)?;
        }
        let issue = Diagnostic {
            path: "\u{1}".repeat(100_000),
            line: Some(3),
            reason: "unavailable workflow file".into(),
            remediation: "Restore it.".into(),
        };
        record(2, 200, Some(30), issue.into())?;
        Ok(MutationResult::Success(List::execute(ctx, 2)?))
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn skips_keep_recent_pushes_and_the_latest_reason_for_each_pull_request() {
    let server = fixtures::fixture().await;
    let repo = server.repositories.values()[0].id;
    let result = server
        .cells()
        .unwrap()
        .command::<Exercise>(repo, crate::app::mutation_identity().unwrap(), ())
        .await;
    fixtures::close(&server).await;
    let skips = result.unwrap().output;
    let latest = &skips[0];
    assert!(matches!(&latest.reasons[PATH], Reason::Unsupported(issue) if issue.path.len() == 255));
    let pulls: Vec<_> = skips.iter().filter_map(|skip| skip.pull).collect();
    let expected: Vec<_> = [30]
        .into_iter()
        .chain((31..=60).rev())
        .chain((11..30).rev())
        .collect();
    assert_eq!(pulls, expected);
    let pushes: Vec<_> = skips
        .iter()
        .filter(|s| s.pull.is_none())
        .map(|s| s.at)
        .collect();
    assert_eq!(pushes, (3..=51).rev().collect::<Vec<_>>());
}
