//! Selected context is bound to one repository, tip and authorized source.
//! The provider cannot choose a review thread or log page.
use super::*;
use crate::{
    api::{actions, reactions},
    cells::repository::{
        GetPull, GetPullReviewThread, PullReviewThreadKey, PullState, collaboration::Target,
    },
};

impl Writer<'_> {
    // Resolve a single immutable event under the original delegation. The
    // browser supplies neither the answer text nor any tool observations.
    pub(super) async fn selected_answer(
        &self,
        session: Uuid,
        seq: usize,
        branch: &str,
        head: &str,
        profile_digest: &str,
    ) -> Result<String> {
        use cells::agents::{Part, Record};

        if self.active(session).await? != queue::Progress::Queued {
            return Err(Error::NotFound);
        }
        let source = self.source(session).await?;
        if source.capture.is_some()
            || source.branch != branch
            || source.head != head
            || source.profile_digest != profile_digest
        {
            return Err(Error::Conflict);
        }
        let log = self.conversation(session, &source).await?;
        if log.status() != "completed" || seq == 0 || seq >= log.revision() {
            return Err(Error::Conflict);
        }
        let mut events = self.records_after(session, &source, log, seq - 1).await?;
        match events.next() {
            Some(Record::Decision {
                part: Part::Text { text },
                ..
            }) if disclosure::text(&text) => Ok(text),
            _ => Err(Error::Conflict),
        }
    }

    // A pinned Develop checkout can outlive either visible branch. Require
    // the current PR pair even when replaying a saved comparison.
    pub(super) async fn verify_pull(&self, source: &Source, pull: u64, base: &str) -> Result<()> {
        let repo = &self.repo;
        let number = app::number(pull)?;
        let pr = app::query_output(
            self.cell
                .client
                .query::<GetPull>(repo.id, None, number)
                .await,
        )?
        .filter(|p| {
            p.head_repository.is_none() && p.state == PullState::Open && p.head_ref == source.branch
        })
        .ok_or(Error::NotFound)?;
        let names = [pr.base_ref.clone(), pr.head_ref.clone()].into();
        let refs = repo.ref_view_for_refs(&names).await?;
        if refs.refs().get(&pr.base_ref).map(String::as_str) != Some(base)
            || refs.refs().get(&pr.head_ref) != Some(&source.head)
        {
            return Err(Error::Conflict);
        }
        Ok(())
    }

    pub(super) async fn feedback(
        &self,
        source: &Source,
        selection: &Selection,
        deadline: i64,
    ) -> Result<Value> {
        let repo = &self.repo;
        let cell = &self.cell;
        let root = format!(
            "/{}/{}",
            tools::segment(&repo.config.owner),
            tools::segment(&repo.config.name)
        );
        let mut page = match selection {
            Selection::File(_) => return Err(Error::Invalid("Expected feedback")),
            Selection::Answer { session, seq } => {
                // Like a pasted excerpt, an explicitly copied answer belongs
                // to the new session once checkpointed. Keep private session
                // identifiers and the rest of the original history out of Pi.
                let answer = self
                    .selected_answer(
                        *session,
                        *seq,
                        &source.branch,
                        &source.head,
                        &source.profile_digest,
                    )
                    .await?;
                return Ok(json!({"ask_answer":answer}));
            }
            Selection::Comparison { pull, base } => {
                self.verify_pull(source, *pull, base).await?;
                let tool = tools::Tool::Comparison { base: base.clone() };
                let mut comparison = tools::read(self, source, tool, None).await?;
                if comparison["changes"].as_array().is_none_or(Vec::is_empty) {
                    return Err(Error::NotFound);
                }
                comparison["label"] = json!(format!("PR #{pull} · changed files"));
                comparison["url"] = json!(format!("{root}/pull/{pull}/files"));
                comparison
            }
            Selection::Review {
                pull,
                base,
                thread,
                version,
            } => {
                let number = app::number(*pull)?;
                let key = PullReviewThreadKey {
                    pull: number,
                    number: app::number(*thread)?,
                };
                self.verify_pull(source, *pull, base).await?;
                let comment = app::query_output(
                    cell.client
                        .query::<GetPullReviewThread>(repo.id, None, key)
                        .await,
                )?
                .filter(|t| {
                    t.version == *version
                        && t.head_oid == source.head
                        && t.base_oid == *base
                        && !t.resolved
                })
                .ok_or(Error::Conflict)?;
                let target = Target::PullThread {
                    pull: number,
                    number: *thread,
                };
                if reactions::one(self.server, repo, None, target)
                    .await?
                    .minimization
                    .is_some_and(|m| m.reason.is_some())
                {
                    return Err(Error::Conflict);
                }
                let path = std::str::from_utf8(&comment.path).map_err(|_| Error::NotFound)?;
                if !disclosure::file(path) || !disclosure::text(&comment.body) {
                    return Err(Error::NotFound);
                }
                let (body, _, truncated) = tools::excerpt(&comment.body, 1, 100);
                json!({"label":format!("PR #{pull} · thread #{thread}"),"url":format!("{root}/pull/{pull}/files?thread={thread}"),
                    "base":base,"file":path,"start":comment.start_line,"end":comment.end_line,"side":comment.side,"body":body,
                    "truncated":truncated || comment.suggested_text.is_some()})
            }
            Selection::Failure {
                run,
                attempt,
                job,
                cursor,
                comparison,
            } => {
                let entry = actions::load_attempt(cell, repo, *run, Some(*attempt)).await?;
                if entry.phase() != "failure"
                    || entry.pending
                    || entry.run.enrollment.is_none()
                    || entry.run.key.run != *run
                    || entry.run.key.attempt != *attempt
                {
                    return Err(Error::NotFound);
                }
                // Actions tests a private merge. Give the agent the public
                // head only, and never treat a queue candidate as a PR run.
                match (&entry.run.pull, comparison) {
                    (None, None)
                        if entry.run.reference == source.branch
                            && entry.run.commit == source.head => {}
                    (Some(origin), Some(pair))
                        if origin.group().is_none()
                            && origin.number == pair.pull
                            && origin.base_oid == pair.base
                            && origin.head_ref == source.branch
                            && origin.head_oid == source.head
                            && entry.run.commit == pair.tested =>
                    {
                        self.verify_pull(source, pair.pull, &pair.base).await?;
                    }
                    _ => return Err(Error::NotFound),
                }
                let log = actions::log_page(cell, repo, entry.run, job.clone(), *cursor).await?;
                let mut page = failed_step(&log, deadline)?;
                if let Some(pair) = comparison {
                    page["comparison"] = json!(pair);
                }
                page["label"] = json!(format!("Failed job {job} · attempt {attempt}"));
                let job = tools::segment(job);
                page["url"] = json!(format!(
                    "{root}/actions/runs/{run}?attempt={attempt}&job={job}&cursor={cursor}"
                ));
                page
            }
        };
        page["commit"] = json!(source.head);
        if page.to_string().len() > 12 * 1024 {
            return Err(Error::NotFound);
        }
        Ok(page)
    }
}

fn failed_step(log: &Value, deadline: i64) -> Result<Value> {
    // A private checkpoint must never extend Actions log retention. Use only
    // rendered lines from the checked log reader, never the stored chunk.
    if log["complete"] != true
        || log["expired"] == true
        || log["expires_ms"].as_i64().is_none_or(|e| e < deadline)
    {
        return Err(Error::NotFound);
    }
    let step = &log["step"];
    let exit = step["exit"]
        .as_i64()
        .filter(|n| *n != 0)
        .ok_or(Error::NotFound)?;
    let mut text = String::new();
    for stream in ["stderr", "stdout"] {
        for line in step[stream]["lines"].as_array().ok_or(Error::NotFound)? {
            text.push_str(line.as_str().ok_or(Error::NotFound)?);
            text.push('\n');
        }
    }
    if !disclosure::text(&text) {
        return Err(Error::NotFound);
    }
    let (text, _, truncated) = tools::excerpt(&text, 1, 100);
    let annotations: Vec<_> = log["annotations"]
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(key, cursor)| {
            **cursor == log["cursor"] && key.len() <= 512 && disclosure::text(key)
        })
        .take(4)
        .map(|(key, _)| key)
        .collect();
    Ok(
        json!({"step":step["index"],"exit":exit,"lines":text,"annotations":annotations,
       "truncated":truncated || step["partial"]==true || log["eof"]!=true || log["cursor"]!=0}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_complete_unexpired_rendered_failure_pages_can_be_attached() {
        let mut page = json!({"complete":true,"expires_ms":5000,"cursor":0,"eof":true,"annotations":{"selected":0,"other":1},
           "step":{"index":1,"exit":1,"stdout":{"lines":["[redacted]"]},"stderr":{"lines":["failure"]}}});
        let selected = failed_step(&page, 4000).unwrap();
        assert_eq!(selected["lines"], "failure\n[redacted]");
        assert_eq!(selected["annotations"], json!(["selected"]));
        assert!(failed_step(&page, 5001).is_err());
        page["step"]["exit"] = json!(0);
        assert!(failed_step(&page, 4000).is_err());
        page["step"]["exit"] = json!(1);
        page["step"]["stdout"]["lines"] = json!(["password=fixture-only"]);
        assert!(failed_step(&page, 4000).is_err());
    }
}
