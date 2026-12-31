//! Bounded conditions for planning. Runtime values stay unknown until their owner
//! completes. Parsing both sides prevents a short-circuit from hiding a bad name.
use super::{Check, Fields, Value, identifier};
use github_actions_expressions::{
    Expr, SpannedExpr, call::Function, context, literal::Literal, op::BinOp,
};
use std::collections::BTreeSet;

/// Evaluates every expression in a definition that must be known before the
/// run, such as a matrix.
pub(super) fn known(value: &Value, scope: &Context<'_>) -> Check<Value> {
    Ok(match value {
        Value::Array(items) => {
            let items = items.iter().map(|item| known(item, scope));
            items.collect::<Check<Vec<_>>>()?.into()
        }
        Value::Object(map) => {
            let entries = map.iter();
            let entries = entries.map(|(key, value)| Ok((key.clone(), known(value, scope)?)));
            entries.collect::<Check<Fields>>()?.into()
        }
        _ => scope
            .template(value)?
            .ok_or("expected a known planning value")?,
    })
}

const LIMIT: usize = 16 * 1024;

pub(super) struct Context<'a> {
    pub inputs: &'a Fields,
    pub github: &'a Fields,
    pub needs: &'a [&'a str],
    pub settled: &'a [Need<'a>],
    pub runtime: Option<&'a super::Observation>,
    pub matrix: Option<&'a Fields>,
    pub strategy: Option<&'a Fields>,
    pub step: Option<&'a BTreeSet<String>>,
}

/// A dependency that ended, as did every job before it.
pub(super) struct Need<'a> {
    pub name: &'a str,
    pub result: &'static str,
    /// The result of this job and of every job before it.
    pub chain: BTreeSet<&'static str>,
    pub outputs: Fields,
}

type Operand = Option<Value>;

/// Where an event keeps the inputs of a manual run, in lowercase.
pub(super) const EVENT_INPUTS: &str = "event.inputs.";

/// The parts of a payload that only events have for which Crab starts no run.
const OTHER_EVENTS: [&str; 12] = [
    "check_run",
    "check_suite",
    "client_payload",
    "comment",
    "deployment",
    "deployment_status",
    "discussion",
    "issue",
    "release",
    "review",
    "schedule",
    "workflow_run",
];

/// Example values for the `github` properties that only an admitted run has.
/// Planning cannot know them. It checks a definition against these instead, so
/// that a wrong type is refused before anyone approves the workflow.
pub(super) fn samples(event: &str) -> Fields {
    let (sha, other) = ("0".repeat(40), "1".repeat(40));
    let mut values = vec![
        ("repository", "owner/name".into()),
        ("repository_owner", "owner".into()),
        ("event.repository.full_name", "owner/name".into()),
        ("event.repository.name", "name".into()),
        ("event.repository.owner.login", "owner".into()),
        ("sha", sha.as_str().into()),
        ("workspace", super::runtime::WORKSPACE.into()),
        ("run_id", "1".into()),
        ("run_attempt", "1".into()),
    ];
    match event {
        "push" => values.extend([
            ("event.ref", "refs/heads/main".into()),
            ("event.before", other.as_str().into()),
            ("event.after", sha.as_str().into()),
        ]),
        "workflow_dispatch" => values.push(("event.ref", "refs/heads/main".into())),
        "schedule" => values.push(("event.schedule", "0 0 * * *".into())),
        "pull_request" => values.extend([
            ("ref", "refs/pull/1/merge".into()),
            ("ref_name", "1/merge".into()),
            ("head_ref", "feature".into()),
            ("event.action", "opened".into()),
            ("event.number", 1.into()),
            ("event.pull_request.number", 1.into()),
            ("event.pull_request.head.ref", "feature".into()),
            ("event.pull_request.head.sha", other.as_str().into()),
            ("event.pull_request.base.ref", "main".into()),
            ("event.pull_request.base.sha", other.as_str().into()),
            (
                "event.pull_request.base.repo.full_name",
                "owner/name".into(),
            ),
            (
                "event.pull_request.head.repo.full_name",
                "owner/name".into(),
            ),
            ("event.pull_request.head.repo.fork", false.into()),
        ]),
        "merge_group" => values.extend([
            ("ref", "refs/crab/merge-queue/1".into()),
            ("ref_name", "crab/merge-queue/1".into()),
            ("event.action", "checks_requested".into()),
            (
                "event.merge_group.head_ref",
                "refs/crab/merge-queue/1".into(),
            ),
            ("event.merge_group.head_sha", sha.as_str().into()),
            ("event.merge_group.base_sha", other.as_str().into()),
        ]),
        _ => {}
    }
    let named = |(name, value): (&str, Value)| (name.to_owned(), value);
    values.into_iter().map(named).collect()
}

/// The secrets, variables and token that a definition reads. Crab has none of
/// them, so they are empty.
pub(super) fn unset(value: &Value, names: &mut BTreeSet<String>) {
    fn visit(node: &SpannedExpr<'_>, names: &mut BTreeSet<String>) {
        match &node.inner {
            Expr::Index(key) => visit(key, names),
            Expr::Context(context) => {
                context.parts.iter().for_each(|part| visit(part, names));
                let name = context_name(context).unwrap_or_default();
                if name == "github.token"
                    || name.starts_with("secrets.")
                    || name.starts_with("vars.")
                {
                    names.insert(name);
                }
            }
            Expr::Call(call) => call.args.iter().for_each(|arg| visit(arg, names)),
            Expr::UnExpr { expr, .. } => visit(expr, names),
            Expr::BinExpr(binary) => {
                visit(&binary.lhs, names);
                visit(&binary.rhs, names);
            }
            _ => {}
        }
    }
    match value {
        Value::Object(map) => {
            for (key, value) in map {
                match value.as_str() {
                    Some(text) if key == "if" && !text.contains("${{") => {
                        if let Ok(expr) = parse(text.trim()) {
                            visit(&expr, names);
                        }
                    }
                    _ if key == "description" => {}
                    _ => unset(value, names),
                }
            }
        }
        Value::Array(items) => items.iter().for_each(|value| unset(value, names)),
        Value::String(text) => {
            let mut rest = text.as_str();
            while let Some((_, body)) = rest.split_once("${{") {
                let Ok((source, tail)) = template_expression(body) else {
                    return;
                };
                if let Ok(expr) = parse(source) {
                    visit(&expr, names);
                }
                rest = tail;
            }
        }
        _ => {}
    }
}

// None waits for the run. GitHub leaves the properties of other events empty,
// and also a secret or variable that nobody set.
fn github(values: &Fields, name: &str) -> Check<Operand> {
    if let Some(value) = values.get(name) {
        return Ok(Some(value.clone()));
    }
    if name == "token" {
        return Ok(Some("".into()));
    }
    let event = values.get("event_name").and_then(Value::as_str);
    if samples(event.unwrap_or_default()).contains_key(name) {
        return Ok(None);
    }
    let other = ["push", "pull_request", "merge_group", "schedule"]
        .iter()
        .any(|event| samples(event).contains_key(name));
    let input = name.strip_prefix(EVENT_INPUTS).is_some_and(identifier);
    let part = name
        .strip_prefix("event.")
        .and_then(|part| part.split('.').next());
    let other = other || part.is_some_and(|part| OTHER_EVENTS.contains(&part));
    if other || input || matches!(name, "base_ref" | "event.merge_group.base_ref") {
        return Ok(Some(Value::Null));
    }
    Err("unknown condition variable")
}

impl Context<'_> {
    /// Whether a value names the commit or the reference of the run itself.
    pub(super) fn is_run(&self, value: &Value) -> Check<bool> {
        let event = self.github.get("event_name").and_then(Value::as_str);
        let mut github = samples(event.unwrap_or_default());
        github.extend(self.github.clone());
        let sample = Context {
            github: &github,
            ..*self
        };
        let named = sample.template(value)?.map(|v| text(&v)).transpose()?;
        Ok(named.is_some_and(|name| {
            let own = |key| github.get(key).is_some_and(|v| *v == name);
            name.is_empty() || own("sha") || own("ref")
        }))
    }

    pub fn condition(&self, condition: Option<&Value>) -> Check<Option<bool>> {
        // Job conditions imply success() unless the expression contains a
        // status call. A quoted function name must not change that default.
        let evaluate = |value, saw_status: bool| {
            let unsuccessful = if self.step.is_some() {
                self.runtime.is_some_and(super::Observation::failing)
            } else {
                !self.succeeded()
            };
            if !saw_status && unsuccessful {
                Some(false)
            } else {
                value
            }
        };
        let Some(condition) = condition else {
            return Ok(evaluate(Some(true), false));
        };
        if let Some(enabled) = condition.as_bool() {
            return Ok(evaluate(Some(enabled), false));
        }
        let text = condition.as_str().ok_or("expected a condition")?.trim();
        if text.len() > 16 * 1024 {
            return Err("condition exceeds 16 KiB");
        }
        let rest = match text.strip_prefix("${{") {
            Some(inner) => inner.strip_suffix("}}").ok_or("unterminated condition")?,
            None => text,
        };
        let mut eval = Evaluation::new(self, true);
        let result = eval.expression(rest)?;
        Ok(evaluate(result.as_ref().map(truth), eval.saw_status))
    }

    // A lone expression preserves its type. Interpolation coerces primitives
    // to text. Validate every segment even if a prior one needs runtime data.
    pub(super) fn template(&self, value: &Value) -> Check<Operand> {
        if super::scalar(value) || value.is_null() {
            return Ok(Some(value.clone()));
        }
        let mut rest = value
            .as_str()
            .filter(|v| v.len() <= LIMIT && !v.contains('\0'))
            .ok_or("expected a bounded template")?;
        let mut eval = Evaluation::new(self, false);
        let mut out = String::new();
        let mut deferred = false;
        while let Some((literal, body)) = rest.split_once("${{") {
            let (source, tail) = template_expression(body)?;
            let result = eval.expression(source)?;
            rest = tail;
            if literal.is_empty() && eval.expressions == 1 && rest.is_empty() {
                if matches!(result, Some(Value::Object(_))) {
                    return Err("expected a primitive expression value");
                }
                return Ok(result);
            }
            out.push_str(literal);
            match result {
                Some(value) => out.push_str(&text(&value)?),
                None => deferred = true,
            }
            if out.len() > LIMIT {
                return Err("interpolation exceeds 16 KiB");
            }
        }
        out.push_str(rest);
        if out.len() > LIMIT {
            return Err("interpolation exceeds 16 KiB");
        }
        Ok((!deferred).then_some(Value::String(out)))
    }

    pub(super) fn resolve(&self, value: &Value) -> Check<Value> {
        self.template(value)?
            .filter(super::scalar)
            .ok_or("expected a known planning value")
    }

    pub(super) fn concurrency(&self, value: &Value) -> Check<super::Concurrency> {
        let (group, cancel) = if value.is_object() {
            let opts = super::fields(value, &["group", "cancel-in-progress", "queue"])?;
            if opts.get("queue").is_some_and(|q| q != "single") {
                return Err("only single pending workflow queues are supported");
            }
            (&value["group"], opts.get("cancel-in-progress"))
        } else {
            (value, None)
        };
        let name = self
            .template(group)?
            .ok_or("expected a known planning value")?;
        let name = text(&name)?;
        if name.trim().is_empty() {
            return Err("empty concurrency group");
        }
        if name.len() > 1024 || name.chars().any(char::is_control) {
            return Err(
                "expected up to 1,024 bytes without control characters in concurrency group",
            );
        }
        let cancel_in_progress = match cancel {
            None => false,
            Some(v) => self
                .resolve(v)?
                .as_bool()
                .ok_or("expected boolean cancel-in-progress")?,
        };
        Ok(super::Concurrency {
            group: name.to_lowercase(),
            cancel_in_progress,
        })
    }

    // A failed or skipped job also skips the end of a chain of jobs.
    fn succeeded(&self) -> bool {
        let mut results = self.settled.iter().flat_map(|need| &need.chain);
        results.all(|result| *result == "success")
    }

    fn lookup(&self, token: &str) -> Check<Operand> {
        // The local action around a step has inputs and a folder of its own.
        let call = self.runtime.and_then(|runtime| runtime.calls.last());
        if let Some(name) = token.strip_prefix("github.") {
            if name == "action_path"
                && let Some(call) = call
            {
                return Ok(Some(call.path.as_str().into()));
            }
            return github(self.github, name);
        }
        // Only toJSON can use a whole context.
        let whole = |fields: Option<&Fields>, missing| {
            let fields = fields.ok_or(missing)?;
            // Planning still waits for a mapping. It is the type of an input.
            if fields.values().any(Value::is_object) {
                return Ok(None);
            }
            // GitHub has no entry for an input of another trigger.
            let present = fields.iter().filter(|(_, value)| !value.is_null());
            let present = present.map(|(name, value)| (name.clone(), value.clone()));
            Ok(Some(present.collect::<Fields>().into()))
        };
        match token {
            "inputs" => return whole(Some(call.map_or(self.inputs, |call| &call.inputs)), ""),
            "matrix" => return whole(self.matrix, "matrix is unavailable before expansion"),
            "strategy" => return whole(self.strategy, "strategy unavailable before expansion"),
            "needs" => {
                let need = |need: &Need<'_>| {
                    let outputs = need.outputs.clone().into();
                    let result = Fields::from_iter([
                        ("outputs".into(), outputs),
                        ("result".into(), need.result.into()),
                    ]);
                    (need.name.to_owned(), result.into())
                };
                let ended = self.needs.len() == self.settled.len();
                return Ok(ended.then(|| self.settled.iter().map(need).collect::<Fields>().into()));
            }
            _ => {}
        }
        if token == "needs.*.result" {
            return Ok((self.needs.len() == self.settled.len()).then(|| {
                Value::Array(
                    self.settled
                        .iter()
                        .map(|need| Value::from(need.result))
                        .collect(),
                )
            }));
        }
        let mut parts = token.split('.');
        let scope = parts.next();
        let key = parts
            .next()
            .filter(|key| identifier(key))
            .ok_or("invalid condition variable")?;
        let field = parts.next();
        if let (Some(runtime), Some(scope @ ("steps" | "runner" | "job" | "env"))) =
            (self.runtime, scope)
        {
            return Ok(Some(runtime.property(scope, key, field, parts.next())));
        }
        let map = match (scope, field) {
            (Some("inputs"), None) => {
                // A mapping is the declared type of an input that waits for
                // the run.
                let inputs = call.map_or(self.inputs, |call| &call.inputs);
                return property(inputs, key).map(|v| (!v.is_object()).then(|| v.clone()));
            }
            (Some("matrix"), None) => {
                // GitHub lets a leg lack a value, as in matrix.extra || ''.
                let matrix = self
                    .matrix
                    .ok_or("matrix is unavailable before expansion")?;
                return Ok(Some(property(matrix, key).cloned().unwrap_or_default()));
            }
            (Some("strategy"), None) => self
                .strategy
                .ok_or("strategy unavailable before expansion")?,
            (Some("env"), None) if self.step.is_some() => return Ok(None),
            (Some("runner"), None)
                if self.step.is_some()
                    && matches!(
                        key,
                        "os" | "arch" | "name" | "temp" | "tool_cache" | "debug" | "environment"
                    ) =>
            {
                return Ok(None);
            }
            (Some("job"), None) if self.step.is_some() && key == "status" => return Ok(None),
            (Some("secrets" | "vars"), None) => return Ok(Some("".into())),
            (Some("needs"), Some("result"))
                if self.needs.iter().any(|v| v.eq_ignore_ascii_case(key))
                    && parts.next().is_none() =>
            {
                return Ok(self
                    .settled
                    .iter()
                    .find(|need| need.name.eq_ignore_ascii_case(key))
                    .map(|need| Value::from(need.result)));
            }
            (Some("steps"), Some("outcome" | "conclusion"))
                if self.step.is_some_and(|ids| ids.contains(key)) && parts.next().is_none() =>
            {
                return Ok(None);
            }
            (Some("needs" | "steps"), Some("outputs")) => {
                let known = if scope == Some("needs") {
                    self.needs.iter().any(|v| v.eq_ignore_ascii_case(key))
                } else {
                    self.step.is_some_and(|ids| ids.contains(key))
                };
                if known
                    && let Some(output) = parts.next().filter(|k| identifier(k))
                    && parts.next().is_none()
                {
                    if scope == Some("steps") {
                        return Ok(None);
                    }
                    return Ok(self
                        .settled
                        .iter()
                        .find(|need| need.name.eq_ignore_ascii_case(key))
                        .map(|need| {
                            need.outputs
                                .get(output)
                                .cloned()
                                .unwrap_or_else(|| Value::from(""))
                        }));
                }
                return Err("invalid output reference");
            }
            _ => return Err("unsupported condition or undeclared dependency"),
        };
        property(map, key).map(|v| Some(v.clone()))
    }
}

fn property<'a>(map: &'a Fields, key: &str) -> Check<&'a Value> {
    map.iter()
        .find(|(name, _)| name.eq_ignore_ascii_case(key))
        .map(|(_, v)| v)
        .ok_or("unknown condition variable")
}

fn truth(v: &Value) -> bool {
    match v {
        Value::Bool(b) => *b,
        Value::String(s) => !s.is_empty(),
        Value::Number(n) => n.as_f64() != Some(0.0),
        Value::Array(_) | Value::Object(_) => true,
        Value::Null => false,
    }
}

pub(super) fn text(value: &Value) -> Check<String> {
    match value {
        Value::String(s) => Ok(s.clone()),
        Value::Number(_) | Value::Bool(_) => Ok(value.to_string()),
        Value::Null => Ok(String::new()),
        _ => Err("expected a primitive expression value"),
    }
}

fn template_expression(body: &str) -> Check<(&str, &str)> {
    let mut quoted = false;
    let end = body
        .char_indices()
        .find_map(|(i, ch)| {
            if ch == '\'' {
                quoted = !quoted;
            }
            (!quoted && ch == '}' && body[i..].starts_with("}}")).then_some(i)
        })
        .ok_or("unterminated expression")?;
    Ok((&body[..end], &body[end + 2..]))
}

fn parse(source: &str) -> Check<SpannedExpr<'_>> {
    // The AST elides parentheses and can contain arbitrarily long
    // left-associative chains. Bound both before allocating the tree.
    let mut depth = 0usize;
    let mut operators = 0;
    let mut quoted = false;
    for ch in source.chars() {
        match ch {
            '\'' => quoted = !quoted,
            _ if quoted => continue,
            '(' | '[' => depth += 1,
            ')' | ']' => depth = depth.saturating_sub(1),
            '&' | '|' | '=' | '!' | '<' | '>' => operators += 1,
            _ => {}
        }
        if depth > 24 || operators > 512 {
            return Err("expression too complex");
        }
    }
    Expr::parse(source).map_err(|_| "invalid Actions expression or function arguments")
}

/// The literal path where a `hashFiles` pattern starts and the ending of
/// every path it selects.
pub(super) type Scope = (String, String);

// Only positive patterns add files. A scope selects a superset, never a
// substitute for ordered glob evaluation on the server. A computed pattern
// requires a full inventory.
pub(super) fn hash_scopes<'a>(
    values: impl IntoIterator<Item = &'a Value>,
) -> Option<BTreeSet<Scope>> {
    fn visit(node: &SpannedExpr<'_>, out: &mut BTreeSet<Scope>) -> Option<()> {
        match &node.inner {
            Expr::Call(call) if matches!(call.func, Function::HashFiles) => {
                for arg in &call.args {
                    let Expr::Literal(Literal::String(raw)) = &arg.inner else {
                        return None;
                    };
                    // Evaluation reports an unsupported pattern by itself.
                    if let Ok((pattern, _, true)) = super::runtime::hash_pattern(raw) {
                        out.insert(hash_scope(pattern));
                        if out.len() > 32 {
                            return None;
                        }
                    }
                }
            }
            Expr::Call(call) => {
                for arg in &call.args {
                    visit(arg, out)?;
                }
            }
            Expr::UnExpr { expr, .. } => visit(expr, out)?,
            Expr::BinExpr(binary) => {
                visit(&binary.lhs, out)?;
                visit(&binary.rhs, out)?;
            }
            Expr::Context(context) if !is_call(context) => {}
            Expr::Literal(_) => {}
            _ => return None,
        }
        Some(())
    }
    fn collect(value: &Value, out: &mut BTreeSet<Scope>) -> Option<()> {
        match value {
            Value::Object(map) => {
                for v in map.values() {
                    collect(v, out)?;
                }
            }
            Value::String(text) if text.to_ascii_lowercase().contains("hashfiles") => {
                if !text.contains("${{") {
                    visit(&parse(text.trim()).ok()?, out)?;
                }
                let mut rest = text.as_str();
                while let Some((_, body)) = rest.split_once("${{") {
                    let (source, tail) = template_expression(body).ok()?;
                    visit(&parse(source).ok()?, out)?;
                    rest = tail;
                }
            }
            _ => {}
        }
        Some(())
    }
    let mut out = BTreeSet::new();
    for value in values {
        collect(value, &mut out)?;
    }
    Some(out)
}

pub(super) fn hash_scope(pattern: &str) -> Scope {
    let Some((literal, _)) = pattern.split_once('*') else {
        return (pattern.into(), String::new());
    };
    // A leading **/ also matches the workspace root.
    let start = literal.rsplit_once('/').map_or("", |(start, _)| start);
    let suffix = pattern.rsplit(['*', '/']).next().unwrap_or_default();
    (start.into(), suffix.into())
}

struct Evaluation<'a> {
    context: &'a Context<'a>,
    remaining: usize,
    expressions: usize,
    allow_status: bool,
    saw_status: bool,
}

impl<'a> Evaluation<'a> {
    fn new(context: &'a Context<'a>, allow_status: bool) -> Self {
        Self {
            context,
            remaining: 256,
            expressions: 0,
            allow_status,
            saw_status: false,
        }
    }

    fn expression(&mut self, source: &str) -> Check<Operand> {
        self.expressions += 1;
        let expr = parse(source)?;
        self.eval(&expr, 0)
    }

    fn eval(&mut self, node: &SpannedExpr<'_>, depth: usize) -> Check<Operand> {
        if depth > 24 || self.remaining == 0 {
            return Err("expression too complex");
        }
        self.remaining -= 1;
        match &node.inner {
            Expr::Literal(literal) => Ok(Some(match literal {
                Literal::String(s) => Value::from(s.as_ref()),
                Literal::Boolean(b) => Value::Bool(*b),
                Literal::Number(n) if n.is_finite() => {
                    if n.fract() == 0.0 && n.abs() <= 9_007_199_254_740_991.0 {
                        Value::from(*n as i64)
                    } else {
                        Value::from(*n)
                    }
                }
                Literal::Null => Value::Null,
                _ => return Err("invalid condition number"),
            })),
            Expr::Context(context) if is_call(context) => self.members(&context.parts, depth),
            Expr::Context(context) => {
                let token = context_name(context)?;
                if self.context.step.is_some() && token == "runner.temp" {
                    return Ok(Some(Value::from(super::runtime::RUNNER_TEMP)));
                }
                self.context.lookup(&token)
            }
            Expr::UnExpr { expr, .. } => {
                Ok(self.eval(expr, depth + 1)?.map(|v| Value::Bool(!truth(&v))))
            }
            Expr::BinExpr(binary) => {
                let left = self.eval(&binary.lhs, depth + 1)?;
                let right = self.eval(&binary.rhs, depth + 1)?;
                match binary.op {
                    BinOp::Or => Ok(left.and_then(|v| if truth(&v) { Some(v) } else { right })),
                    BinOp::And => Ok(left.and_then(|v| if truth(&v) { right } else { Some(v) })),
                    _ => compare(&binary.op, left, right),
                }
            }
            Expr::Call(call) => {
                use Function::*;
                if matches!(call.func, Always | Success | Failure | Cancelled) {
                    if !self.allow_status {
                        return Err("status functions require a condition");
                    }
                    self.saw_status = true;
                    if call.func == Always {
                        return Ok(Some(Value::Bool(true)));
                    }
                    if self.context.step.is_some() {
                        // Revoked jobs cannot request another step, even for always().
                        return Ok(self.context.runtime.map(|r| {
                            Value::Bool(match call.func {
                                Success => !r.failing(),
                                Failure => r.failing(),
                                _ => false,
                            })
                        }));
                    }
                    if self.context.needs.len() != self.context.settled.len() {
                        return Ok(None);
                    }
                    let settled = self.context.settled;
                    return Ok(Some(Value::Bool(match call.func {
                        Success => self.context.succeeded(),
                        Failure => settled.iter().any(|need| need.chain.contains("failure")),
                        // A replaced leg does not cancel its entire workflow.
                        _ => false,
                    })));
                }
                let count = call.args.len();
                let mut args = call
                    .args
                    .iter()
                    .map(|arg| self.eval(arg, depth + 1))
                    .collect::<Check<Vec<_>>>()?;
                match (call.func, args.as_mut_slice()) {
                    (Join, [items]) => join(items.take(), Some(Value::from(","))),
                    (Join, [items, separator]) => join(items.take(), separator.take()),
                    (Contains | StartsWith | EndsWith, [a, b]) => {
                        predicate(call.func, a.take(), b.take())
                    }
                    (FromJSON, [arg]) => from_json(arg.take()),
                    (ToJSON, [arg]) => arg
                        .as_ref()
                        .map(|v| {
                            serde_json::to_string_pretty(v)
                                .ok()
                                .filter(|s| s.len() <= LIMIT)
                                .map(Value::String)
                                .ok_or("toJSON result exceeds 16 KiB")
                        })
                        .transpose(),
                    (Case, [pairs @ .., default]) => {
                        for [predicate, value] in pairs.as_chunks_mut::<2>().0 {
                            match predicate {
                                Some(Value::Bool(true)) => return Ok(value.take()),
                                Some(Value::Bool(false)) => {}
                                None => return Ok(None),
                                _ => return Err("expected boolean case predicate"),
                            }
                        }
                        Ok(default.take())
                    }
                    (Format, [pattern, values @ ..]) => format_values(pattern.as_ref(), values),
                    (HashFiles, [_, ..]) if self.context.step.is_some() && count <= 32 => {
                        // Planning has no files, but it can already refuse a pattern.
                        for pattern in args.iter().flatten() {
                            let raw = pattern.as_str().ok_or("expected hashFiles patterns")?;
                            super::runtime::hash_pattern(raw)?;
                        }
                        self.context
                            .runtime
                            .map(|r| r.hash_files(&args))
                            .transpose()
                    }
                    _ => Err("unsupported function at this expression scope"),
                }
            }
            _ => Err("unsupported expression"),
        }
    }

    // Selects a part of what a function returned. As on GitHub, a missing one
    // is null.
    fn members(&mut self, parts: &[SpannedExpr<'_>], depth: usize) -> Check<Operand> {
        let mut parts = parts.iter();
        let call = parts.next().ok_or("unsupported context expression")?;
        let mut value = self.eval(call, depth + 1)?;
        for part in parts {
            let key = match &part.inner {
                Expr::Identifier(name) => Some(name.as_str().into()),
                Expr::Index(key) => self.eval(key, depth + 1)?,
                _ => return Err("unsupported context expression"),
            };
            let (Some(from), Some(key)) = (value, key) else {
                return Ok(None);
            };
            let key = text(&key)?;
            let found = match &from {
                Value::Object(map) => {
                    let mut entries = map.iter();
                    let entry = entries.find(|(name, _)| name.eq_ignore_ascii_case(&key));
                    entry.map(|(_, value)| value)
                }
                Value::Array(items) => key.parse().ok().and_then(|i: usize| items.get(i)),
                _ => None,
            };
            value = Some(found.cloned().unwrap_or_default());
        }
        Ok(value)
    }
}

// Whether this is a part of what a function returned, such as fromJSON(x).y.
fn is_call(context: &context::Context<'_>) -> bool {
    matches!(
        context.parts.first().map(|part| &part.inner),
        Some(Expr::Call(_))
    )
}

// Names have no case.
fn context_name(context: &context::Context<'_>) -> Check<String> {
    let mut path = Vec::new();
    for part in &context.parts {
        match &part.inner {
            Expr::Identifier(id) => path.push(id.as_str()),
            Expr::Star => path.push("*"),
            Expr::Index(key) => match &key.inner {
                Expr::Literal(Literal::String(key)) if identifier(key) => path.push(key.as_ref()),
                Expr::Star => path.push("*"),
                _ => return Err("expected a literal property name"),
            },
            _ => return Err("unsupported context expression"),
        }
    }
    Ok(path.join(".").to_ascii_lowercase())
}

fn compare(op: &BinOp, left: Operand, right: Operand) -> Check<Operand> {
    let (Some(left), Some(right)) = (left, right) else {
        return Ok(None);
    };
    // Use the Actions numeric coercions and ordinal string comparison.
    // Preserve the planner's numeric-only restriction on ordering.
    use github_actions_expressions::Evaluation as Data;
    let numeric = left.is_number() && right.is_number();
    let left = Data::try_from(left).map_err(|_| "unsupported comparison operand")?;
    let right = Data::try_from(right).map_err(|_| "unsupported comparison operand")?;
    let value = match op {
        BinOp::Eq => left.sema() == right.sema(),
        BinOp::Neq => left.sema() != right.sema(),
        BinOp::Lt if numeric => left.sema() < right.sema(),
        BinOp::Gt if numeric => left.sema() > right.sema(),
        BinOp::Le if numeric => left.sema() <= right.sema(),
        BinOp::Ge if numeric => left.sema() >= right.sema(),
        _ => return Err("ordered comparisons require numbers"),
    };
    Ok(Some(Value::Bool(value)))
}

fn join(items: Operand, separator: Operand) -> Check<Operand> {
    let items = match &items {
        Some(Value::Array(values)) => Some(values.as_slice()),
        Some(value @ Value::String(_)) => Some(std::slice::from_ref(value)),
        None => None,
        _ => return Err("join requires a string or an array"),
    };
    let separator = match &separator {
        Some(Value::String(s)) if s.is_ascii() => s.as_str(),
        None => return Ok(None),
        _ => return Err("expected an ASCII separator"),
    };
    let Some(items) = items else { return Ok(None) };
    let mut result = String::new();
    // Check before appending. Repeated separators can amplify a short
    // expression, especially when one join feeds another.
    for (index, value) in items.iter().enumerate() {
        let text = text(value)?;
        if !text.is_ascii() {
            return Err("expected an ASCII string");
        }
        let between = if index == 0 { "" } else { separator };
        if result.len() + between.len() + text.len() > 16 * 1024 {
            return Err("join result exceeds 16 KiB");
        }
        result.push_str(between);
        result.push_str(&text);
    }
    Ok(Some(Value::String(result)))
}

fn predicate(name: Function, left: Operand, right: Operand) -> Check<Operand> {
    if let Some(Value::Array(items)) = &left {
        if name != Function::Contains {
            return Err("only contains accepts an array");
        }
        let mut found = Some(Value::Bool(false));
        for item in items {
            if found == Some(Value::Bool(false)) {
                found = compare(&BinOp::Eq, Some(item.clone()), right.clone())?;
            }
        }
        return Ok(right.and(found));
    }
    let text = |v: Value| match v {
        Value::String(s) => Ok(s.to_uppercase()),
        Value::Bool(b) => Ok(b.to_string().to_uppercase()),
        Value::Number(n) if n.is_i64() => Ok(n.to_string()),
        Value::Null => Ok(String::new()),
        _ => Err("expected a string, boolean or integer"),
    };
    let left = left.map(text).transpose()?;
    let right = right.map(text).transpose()?;
    let (Some(left), Some(right)) = (left, right) else {
        return Ok(None);
    };
    let result = if name == Function::Contains {
        left.contains(&right)
    } else if name == Function::StartsWith {
        left.starts_with(&right)
    } else {
        left.ends_with(&right)
    };
    Ok(Some(Value::Bool(result)))
}

fn from_json(arg: Operand) -> Check<Operand> {
    let Some(arg) = arg else { return Ok(None) };
    let json = arg
        .as_str()
        .filter(|s| s.len() <= 16 * 1024)
        .ok_or("fromJSON requires a string up to 16 KiB")?;
    let value: Value = serde_json::from_str(json).map_err(|_| "invalid fromJSON value")?;
    let list = |value: &Value| {
        value.as_array().is_some_and(|items| {
            let mut items = items.iter();
            items.len() <= 256
                && items.all(|v| super::scalar(v) && v.as_str().is_none_or(str::is_ascii))
        })
    };
    let simple = |value: &Value| value.is_null() || super::scalar(value) || list(value);
    let map = value.as_object();
    if !simple(&value) && !map.is_some_and(|map| map.len() <= 256 && map.values().all(simple)) {
        return Err("expected a value, or a list or mapping of up to 256 values");
    }
    Ok(Some(value))
}

fn format_values(pattern: Option<&Value>, values: &[Operand]) -> Check<Operand> {
    if values.len() > 254 {
        return Err("too many format arguments");
    }
    let Some(pattern) = pattern else {
        return Ok(None);
    };
    let pattern = text(pattern)?;
    let mut rest = pattern.as_str();
    let mut result = String::new();
    let mut deferred = false;
    while let Some(i) = rest.find(['{', '}']) {
        result.push_str(&rest[..i]);
        rest = &rest[i..];
        if rest.starts_with("{{") || rest.starts_with("}}") {
            result.push_str(&rest[..1]);
            rest = &rest[2..];
        } else {
            let (index, tail) = rest
                .strip_prefix('{')
                .and_then(|s| s.split_once('}'))
                .ok_or("invalid format string")?;
            let arg = index
                .parse::<usize>()
                .ok()
                .filter(|_| index.bytes().all(|b| b.is_ascii_digit()))
                .and_then(|i| values.get(i))
                .ok_or("invalid format argument index")?;
            match arg {
                Some(value) => result.push_str(&text(value)?),
                None => deferred = true,
            }
            rest = tail;
        }
        if result.len() > LIMIT {
            return Err("format exceeds 16 KiB");
        }
    }
    result.push_str(rest);
    if result.len() > LIMIT {
        return Err("format exceeds 16 KiB");
    }
    Ok((!deferred).then_some(Value::String(result)))
}

#[cfg(test)]
#[test]
fn workflow_groups_must_resolve_at_admission() {
    let plan = |group: &str| {
        super::fixture(&format!(
            "name: CI\non: workflow_dispatch\nconcurrency: {group}\njobs: {{test: {{runs-on: ubuntu-latest, steps: [{{run: echo hi}}]}}}}"
        ))
    };
    let source = "{group: '${{ github.workflow }}-${{ github.ref }}', queue: single, cancel-in-progress: \"${{ github.ref_name == 'main' }}\"}";
    let admission = plan(source).unwrap().admit(&Default::default()).unwrap();
    let group = admission.concurrency.unwrap();
    assert_eq!(group.group, "ci-refs/heads/main");
    assert!(group.cancel_in_progress);
    for invalid in [
        "''",
        "{}",
        "{group: CI, queue: max}",
        "{group: CI, cancel-in-progress: yes}",
        "'${{ matrix.os }}'",
        "'${{ inputs.missing }}'",
        "'${{ always() }}'",
        "'${{ github.ref'",
        // Only a pull request has these. A fallback makes them usable.
        "'${{ github.head_ref }}'",
        "'${{ github.event.pull_request.number }}'",
        "'${{ github.event.pull_request.title }}'",
    ] {
        assert!(plan(invalid).is_err(), "{invalid}");
    }
}

#[cfg(test)]
#[test]
fn string_predicates_and_numeric_comparisons_are_bounded() {
    let fields = Fields::new();
    let context = Context {
        inputs: &fields,
        github: &fields,
        needs: &["build"],
        settled: &[],
        runtime: None,
        matrix: None,
        strategy: None,
        step: None,
    };
    let evaluate = |s: &str| context.condition(Some(&Value::from(s)));
    for (expression, expected) in [
        (
            "contains('Release-22', 'EASE') && endsWith('v22', 22)",
            Some(true),
        ),
        ("startsWith('Feature/foo', 'main') || 4 < 2", Some(false)),
        ("1 >= 1 && -2 <= 0 && 3 > 2", Some(true)),
        ("contains(needs.build.outputs.kind, 'prod')", None),
    ] {
        assert_eq!(evaluate(expression).unwrap(), expected);
    }
    for expr in [
        "startsWith('a')",
        "endsWith('x', 'y', 'z')",
        "'x' < 'y'",
        "true || contains(inputs.missing, 'x')",
    ] {
        assert!(evaluate(expr).is_err(), "{expr}");
    }
    assert!(
        evaluate(&format!(
            "{}true{}",
            "contains('a',".repeat(28),
            ")".repeat(28)
        ))
        .is_err()
    );
}

#[cfg(test)]
#[test]
fn json_membership_matches_whole_strings_and_defers_job_outputs() {
    let fields = Fields::new();
    let context = Context {
        inputs: &fields,
        github: &fields,
        needs: &["build"],
        settled: &[],
        runtime: None,
        matrix: None,
        strategy: None,
        step: None,
    };
    let evaluate = |s: &str| context.condition(Some(&Value::from(s)));
    for (expression, expected) in [
        (
            r#"contains(fromJSON('["push","pull_request"]'), 'PUSH')"#,
            Some(true),
        ),
        (r#"contains(fromJSON('["push"]'), 'us')"#, Some(false)),
        ("contains(fromJSON('[20, 22]'), '22')", Some(true)),
        (r#"fromJSON('{"Linux": "a"}')['linux'] == 'a'"#, Some(true)),
        (r#"fromJSON('{"a": [1, 2]}').a[1] == 2"#, Some(true)),
        (r#"fromJSON('{"a": 1}').b == null"#, Some(true)),
        ("fromJSON('[1]')[1] == null", Some(true)),
        ("fromJSON(needs.build.outputs.map).a == 'x'", None),
        ("contains(fromJSON('[20, true]'), 2)", Some(false)),
        (
            r#"join(fromJSON('[1,true,"a"]'), '-') == '1-true-a'"#,
            Some(true),
        ),
        ("fromJSON('3') > 2 && !fromJSON('false')", Some(true)),
        ("fromJSON('[]') && true", Some(true)),
        (r#"join(fromJSON('["a","B"]')) == 'a,b'"#, Some(true)),
        ("join(fromJSON('[]'), '-')", Some(false)),
        ("join('abc', '-') == 'abc'", Some(true)),
        ("join(fromJSON(needs.build.outputs.tags), '-')", None),
        ("!contains(needs.*.result, 'failure')", None),
        (
            "contains(fromJSON(needs.build.outputs.events), 'push')",
            None,
        ),
    ] {
        assert_eq!(evaluate(expression).unwrap(), expected, "{expression}");
    }
    let root = Context {
        needs: &[],
        ..context
    };
    assert_eq!(
        root.condition(Some(&Value::from("contains(needs.*.result, 'failure')")))
            .unwrap(),
        Some(false)
    );
    for invalid in [
        "fromJSON('invalid')",
        "fromJSON('[[1]]')",
        r#"fromJSON('{"a": {"b": 1}}')"#,
        "fromJSON('[1]').*",
        "startsWith(fromJSON('[]'), 's')",
        "fromJSON('true', 'false')",
        "contains(needs.*.results, 'success')",
        "true || needs.b*.result",
        "needs.*.result.extra",
        "join(true)",
        "join(needs.build.outputs.tags, false)",
        "join('a', 'b', 'c')",
        &format!(r#"join(fromJSON('["a","b","c"]'), '{}')"#, "x".repeat(8192)),
        &format!("fromJSON('{}')", Value::from(vec!["x"; 257])),
    ] {
        assert!(evaluate(invalid).is_err(), "{invalid}");
    }
}
