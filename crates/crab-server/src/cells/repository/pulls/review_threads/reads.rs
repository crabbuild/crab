use super::*;

pub(crate) struct CountUnresolvedConversations;

impl Read for CountUnresolvedConversations {
    const CLASS: &'static str = crate::cells::repository::CLASS;
    const ID: u32 = 411;
    type Input = u64;
    type Output = u64;

    fn execute(context: &mut Transaction<'_>, pull: u64) -> crate::cells::Result<u64> {
        validate_number(pull)?;
        let sets = context.sql(&SqlBatch {
            statements: vec![statement(
                "SELECT COUNT(*) FROM repository_pull_review_threads WHERE pull_number = ? AND resolved = 0",
                vec![integer(pull)?],
            )],
        })?;
        result_u64(&sets, 0, 0)
    }
}

pub(crate) struct GetPullReviewThread;

impl Read for GetPullReviewThread {
    const CLASS: &'static str = crate::cells::repository::CLASS;
    const ID: u32 = 29;
    type Input = PullReviewThreadKey;
    type Output = Option<PullReviewThreadRecord>;

    fn execute(
        context: &mut Transaction<'_>,
        key: Self::Input,
    ) -> crate::cells::Result<Self::Output> {
        validate_thread_key(&key)?;
        load_thread_query(context, key)
    }
}

pub(crate) struct ListPullReviewThreads;

impl Read for ListPullReviewThreads {
    const CLASS: &'static str = crate::cells::repository::CLASS;
    const ID: u32 = 30;
    type Input = PullReviewThreadListInput;
    type Output = Option<PullReviewThreadPage>;

    fn execute(
        context: &mut Transaction<'_>,
        input: Self::Input,
    ) -> crate::cells::Result<Self::Output> {
        validate_thread_list(&input)?;
        if !pull_exists_query(context, input.pull)? {
            return Ok(None);
        }
        let rows = list_threads(context, &input)?;
        let items = rows
            .iter()
            .map(|row| thread_from_row(context, row))
            .collect::<crate::cells::Result<Vec<_>>>()?;
        let (items, next) = bounded_page(items, input.limit, |item| item.number)?;
        Ok(Some(PullReviewThreadPage { items, next }))
    }
}

pub(crate) struct GetPullReviewThreadSubmission;

impl Read for GetPullReviewThreadSubmission {
    const CLASS: &'static str = crate::cells::repository::CLASS;
    const ID: u32 = 31;
    type Input = PullReviewThreadSubmissionKey;
    type Output = Option<PullReviewThreadRecord>;

    fn execute(
        context: &mut Transaction<'_>,
        key: Self::Input,
    ) -> crate::cells::Result<Self::Output> {
        let pull = key.pull.ok_or(crate::cells::Error::Invalid(
            "repository pull review thread submission scope is invalid",
        ))?;
        validate_number(pull)?;
        let result = context.sql(&SqlBatch {
            statements: vec![statement(
                "SELECT thread_number FROM repository_pull_review_thread_submissions WHERE pull_number = ? AND request_id = ?",
                vec![integer(pull)?, SqlValue::Blob(key.submission_id.to_vec())],
            )],
        })?;
        result[0]
            .rows
            .first()
            .map(|row| result_u64_from_row(row, 0))
            .transpose()?
            .map(|number| load_thread_query(context, PullReviewThreadKey { pull, number }))
            .transpose()
            .map(Option::flatten)
    }
}

pub(crate) struct GetPullReviewReply;

impl Read for GetPullReviewReply {
    const CLASS: &'static str = crate::cells::repository::CLASS;
    const ID: u32 = 32;
    type Input = PullReviewReplyKey;
    type Output = Option<PullReviewReplyRecord>;

    fn execute(
        context: &mut Transaction<'_>,
        key: Self::Input,
    ) -> crate::cells::Result<Self::Output> {
        validate_reply_key(&key)?;
        load_reply_query(context, key)
    }
}

pub(crate) struct ListPullReviewReplies;

impl Read for ListPullReviewReplies {
    const CLASS: &'static str = crate::cells::repository::CLASS;
    const ID: u32 = 33;
    type Input = PullReviewReplyListInput;
    type Output = Option<PullReviewReplyPage>;

    fn execute(
        context: &mut Transaction<'_>,
        input: Self::Input,
    ) -> crate::cells::Result<Self::Output> {
        validate_reply_list(&input)?;
        if !thread_exists_query(context, input.pull, input.thread)? {
            return Ok(None);
        }
        let rows = list_replies(context, &input)?;
        let items = rows
            .iter()
            .map(|row| reply_from_row(context, row))
            .collect::<crate::cells::Result<Vec<_>>>()?;
        let (items, next) = bounded_page(items, input.limit, |item| item.number)?;
        Ok(Some(PullReviewReplyPage { items, next }))
    }
}

pub(crate) struct GetPullReviewReplySubmission;

impl Read for GetPullReviewReplySubmission {
    const CLASS: &'static str = crate::cells::repository::CLASS;
    const ID: u32 = 34;
    type Input = PullReviewReplySubmissionKey;
    type Output = Option<PullReviewReplyRecord>;

    fn execute(
        context: &mut Transaction<'_>,
        key: Self::Input,
    ) -> crate::cells::Result<Self::Output> {
        let pull = key.pull.ok_or(crate::cells::Error::Invalid(
            "repository pull review reply submission scope is invalid",
        ))?;
        let thread = key.thread.ok_or(crate::cells::Error::Invalid(
            "repository pull review reply submission scope is invalid",
        ))?;
        validate_number(pull)?;
        validate_number(thread)?;
        let result = context.sql(&SqlBatch {
            statements: vec![statement(
                "SELECT reply_number FROM repository_pull_review_reply_submissions WHERE pull_number = ? AND thread_number = ? AND request_id = ?",
                vec![
                    integer(pull)?,
                    integer(thread)?,
                    SqlValue::Blob(key.submission_id.to_vec()),
                ],
            )],
        })?;
        result[0]
            .rows
            .first()
            .map(|row| result_u64_from_row(row, 0))
            .transpose()?
            .map(|number| {
                load_reply_query(
                    context,
                    PullReviewReplyKey {
                        pull,
                        thread,
                        number,
                    },
                )
            })
            .transpose()
            .map(Option::flatten)
    }
}
