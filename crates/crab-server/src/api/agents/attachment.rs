//! Selected context is bound to one repository, tip and authorized source.
//! The provider cannot choose a review thread or log page.
use super::*;
use crate::cells::agents::LogRange;
use crate::{
    api::{actions, reactions, read_admission},
    cells::repository::{
        GetPull, GetPullReviewThread, PullReviewThreadKey, PullState, collaboration::Target,
    },
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Preview {
    profile: String,
    branch: String,
    expected_head: String,
    selection: Selection,
}

impl AgentProfile {
    pub(super) fn check_selection(&self, selection: &Selection) -> Result<()> {
        if matches!(
            selection,
            Selection::Review { .. } | Selection::Comparison { .. } | Selection::Failure { .. }
        ) && !self.execution.as_ref().is_some_and(|e| e.review_context)
        {
            return Err(Error::NotFound);
        }
        Ok(())
    }
}

pub(super) async fn preview(
    State(server): State<Arc<Server>>,
    Extension(principal): Extension<Principal>,
    Path((owner, name)): Path<(String, String)>,
    Json(input): Json<Preview>,
) -> Result<Response> {
    let writer = Writer::open(&server, &principal, owner, name).await?;
    let repo = &writer.repo;
    let profile = profile::available(&server, repo)
        .find(|p| p.id == input.profile && p.execution.is_some())
        .ok_or(Error::NotFound)?;
    profile.check_selection(&input.selection)?;
    if !Source::valid_tip(&input.branch, &input.expected_head)
        || !input.selection.valid()
        || matches!(input.selection, Selection::Answer { .. })
    {
        return Err(Error::Invalid("Invalid source selection"));
    }
    if settings::load_lifecycle(&server, repo).await?.archived {
        return Err(Error::Archived);
    }
    let Ok(admission) = read_admission::acquire_bulk(&server) else {
        return Ok(read_admission::busy());
    };
    if repo.ref_oid(&input.branch).await?.as_ref() != Some(&input.expected_head) {
        return Err(Error::Conflict);
    }
    // Before admission even Develop has no retained root. Resolve only a
    // visible branch and never pass browser-provided text to the worker.
    let source = Source {
        capture: None,
        execute: true,
        login: writer.login,
        profile_digest: profile.digest()?,
        branch: input.branch,
        head: input.expected_head,
        issue: None,
        selection: None,
    };
    writer.require_profile(&source.profile_digest).await?;
    let page = match &input.selection {
        Selection::File(file) => {
            tools::read(&writer, &source, tools::Tool::ReadFile(file.clone()), None).await?
        }
        selection => {
            let now = cells::unix_now_ms().map_err(Error::Cell)?;
            writer
                .feedback(
                    &source,
                    selection,
                    now.saturating_add(i64::from(profile.session_minutes()) * 60_000),
                )
                .await?
        }
    };
    // A merge-base walk can outlive the PR or its base tip even if the
    // selected head has not moved. Check both refs in the same view.
    if let Some((pull, base)) = input.selection.comparison() {
        writer.verify_pull(&source, pull, base).await?;
    } else if repo.ref_oid(&source.branch).await?.as_ref() != Some(&source.head) {
        return Err(Error::Conflict);
    }
    writer.authorize(writer.login).await?;
    writer.require_profile(&source.profile_digest).await?;
    Ok(read_admission::retain(
        (
            [(axum::http::header::CACHE_CONTROL, "no-store")],
            Json(page),
        )
            .into_response(),
        admission,
    ))
}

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
                range,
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
                let mut page = failed_step(&log, deadline, *range)?;
                if let Some(pair) = comparison {
                    page["comparison"] = json!(pair);
                }
                let mut label = format!("Failed job {job} · attempt {attempt}");
                let job = tools::segment(job);
                let mut url = format!(
                    "{root}/actions/runs/{run}?attempt={attempt}&job={job}&cursor={cursor}"
                );
                if let Some(LogRange { start, end }) = range {
                    label.push_str(&format!(" · lines {start}–{end}"));
                    url.push_str(&format!("#L{start}"));
                }
                page["label"] = json!(label);
                page["url"] = json!(url);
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

fn failed_step(log: &Value, deadline: i64, range: Option<LogRange>) -> Result<Value> {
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
    let partial = step["partial"] == true || log["eof"] != true || log["cursor"] != 0;
    if let Some(range) = range {
        // Screen the entire rendered page above. Annotations refer to the
        // page, so none can be attributed to a particular selected line.
        let (lines, truncated) = log_lines(step, range)?;
        return Ok(
            json!({"step":step["index"],"exit":exit,"range":range,"lines":lines,
            "annotations":[],"truncated":partial || truncated}),
        );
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
       "truncated":truncated || partial}),
    )
}

fn log_lines(step: &Value, range: LogRange) -> Result<(String, bool)> {
    if !range.valid() {
        return Err(Error::Invalid("Select 1 to 100 log lines"));
    }
    // Match linesOf in the Actions viewer. Stable sorting keeps stdout
    // before stderr on ties, including server-inserted and redacted lines.
    let mut lines = Vec::new();
    for stream in ["stdout", "stderr"] {
        let output = &step[stream];
        let values = output["lines"].as_array().ok_or(Error::NotFound)?;
        let times = output["times_ms"].as_array().ok_or(Error::NotFound)?;
        if times.len() != values.len() {
            return Err(Error::NotFound);
        }
        for (time, line) in times.iter().zip(values) {
            lines.push((
                time.as_u64().ok_or(Error::NotFound)?,
                line.as_str().ok_or(Error::NotFound)?,
            ));
        }
    }
    lines.sort_by_key(|&(time, _)| time);
    let ordered: Vec<_> = lines.into_iter().map(|(_, line)| line).collect();
    if !disclosure::text(&ordered.join("\n")) {
        return Err(Error::NotFound);
    }
    let selected = ordered
        .get(range.start - 1..range.end)
        .ok_or(Error::Invalid("Selected lines are outside this log page"))?;
    let text = selected.join("\n");
    if text.len() > 4096 {
        return Err(Error::Invalid("Selected log lines exceed 4 KiB"));
    }
    Ok((text, selected.len() != ordered.len()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_complete_unexpired_rendered_failure_pages_can_be_attached() {
        let mut page = json!({"complete":true,"expires_ms":5000,"cursor":0,"eof":true,"annotations":{"selected":0,"other":1},
           "step":{"index":1,"exit":1,"stdout":{"lines":["[redacted]"]},"stderr":{"lines":["failure"]}}});
        let selected = failed_step(&page, 4000, None).unwrap();
        assert_eq!(selected["lines"], "failure\n[redacted]");
        assert_eq!(selected["annotations"], json!(["selected"]));
        assert!(failed_step(&page, 5001, None).is_err());
        page["step"]["exit"] = json!(0);
        assert!(failed_step(&page, 4000, None).is_err());
        page["step"]["exit"] = json!(1);
        page["step"]["stdout"]["lines"] = json!(["password=fixture-only"]);
        assert!(failed_step(&page, 4000, None).is_err());
    }

    #[test]
    fn selected_lines_follow_actions_numbering_and_exclude_page_annotations() {
        let mut page = json!({"complete":true,"expires_ms":5000,"cursor":0,"eof":true,
            "annotations":{"other output":0},"step":{"index":1,"exit":7,
            "stdout":{"lines":["first","[redacted]","last"],"times_ms":[1,3,4]},
            "stderr":{"lines":["error","detail"],"times_ms":[2,3]}}});
        let range = Some(LogRange { start: 2, end: 4 });
        let selected = failed_step(&page, 4000, range).unwrap();
        assert_eq!(
            selected,
            json!({"step":1,"exit":7,"range":{"start":2,"end":4},
            "lines":"error\n[redacted]\ndetail","annotations":[],"truncated":true})
        );
        assert!(failed_step(&page, 5001, range).is_err());
        page["step"]["stdout"]["lines"][0] = json!("password=fixture-only");
        assert!(failed_step(&page, 4000, range).is_err());
    }

    #[test]
    fn only_omitting_a_log_range_selects_the_page() {
        let mut input =
            json!({"kind":"failure","run":Uuid::now_v7(),"attempt":1,"job":"test","cursor":0});
        let page: Selection = serde_json::from_value(input.clone()).unwrap();
        assert_eq!(serde_json::to_value(page).unwrap(), input);
        input["range"] = json!({"start":101,"end":200});
        let selected: Selection = serde_json::from_value(input.clone()).unwrap();
        assert!(selected.valid());
        assert_eq!(serde_json::to_value(selected).unwrap(), input);
        for range in [
            Value::Null,
            json!({"start":1}),
            json!({"start":2,"end":2,"lines":"other"}),
        ] {
            input["range"] = range;
            assert!(serde_json::from_value::<Selection>(input.clone()).is_err());
        }
    }

    #[test]
    fn out_of_page_or_oversized_log_ranges_never_return_partial_output() {
        let step = json!({"stdout":{"lines":["a".repeat(4096),"é".repeat(2049)],"times_ms":[0,1]},
            "stderr":{"lines":[],"times_ms":[]}});
        for (start, end) in [
            (0, 1),
            (2, 1),
            (1, 101),
            (2, 3),
            (2, 2),
            (usize::MAX, usize::MAX),
        ] {
            assert!(log_lines(&step, LogRange { start, end }).is_err());
        }
        assert_eq!(
            log_lines(&step, LogRange { start: 1, end: 1 })
                .unwrap()
                .0
                .len(),
            4096
        );
    }
}
