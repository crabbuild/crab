use super::*;
use serde_json::json;

struct Counter;

struct State<'a>(&'a mut u32);

#[derive(Debug)]
enum Failure {
    Overflow,
    Wire(serde_json::Error),
}

impl From<serde_json::Error> for Failure {
    fn from(source: serde_json::Error) -> Self {
        Self::Wire(source)
    }
}

impl<const WRITE: bool> Registered<WRITE> for Counter {
    type Context<'a> = State<'a>;
    type Error = Failure;
    const NAME: &'static str = "repository.test.counter";
}

impl Read for Counter {
    const CLASS: &'static str = crab_server_cell_protocol::bindings::REPOSITORY_CLASS;
    type Input = ();
    type Output = u32;

    fn execute(state: &mut State<'_>, (): ()) -> Result<u32, Failure> {
        Ok(*state.0)
    }
}

impl Mutation for Counter {
    const CLASS: &'static str = <Self as Read>::CLASS;
    type Input = u32;
    type Output = u32;

    fn execute(state: &mut State<'_>, expected: u32) -> Result<MutationResult<u32>, Failure> {
        if *state.0 != expected {
            return Ok(MutationResult::Rejected(*state.0));
        }
        *state.0 = expected.checked_add(1).ok_or(Failure::Overflow)?;
        Ok(MutationResult::Success(*state.0))
    }
}

#[test]
fn read_and_mutation_share_a_name_but_dispatch_separately() {
    assert_eq!(<Counter as OperationId<false>>::ID, 0xb236_1cf3);
    assert_eq!(<Counter as OperationId<true>>::ID, 0xb236_1cf3);
    let mut value = 0;
    let mut state = State(&mut value);
    assert!(
        matches!(invoke_mutation::<Counter>(&mut state,json!(0)), Ok(MutationResult::Success(v)) if v == 1)
    );
    assert!(
        matches!(invoke_mutation::<Counter>(&mut state,json!(0)), Ok(MutationResult::Rejected(v)) if v == 1)
    );
    assert_eq!(invoke_read::<Counter>(&mut state, json!(null)).unwrap(), 1);
}

#[test]
fn domain_and_deserialization_failures_remain_distinct() {
    let mut value = u32::MAX;
    let mut state = State(&mut value);
    assert!(matches!(
        invoke_mutation::<Counter>(&mut state, json!(u32::MAX)),
        Err(Failure::Overflow)
    ));
    assert!(
        matches!(invoke_mutation::<Counter>(&mut state,json!("1")), Err(Failure::Wire(source)) if source.is_data())
    );
    assert_eq!(value, u32::MAX);
}
