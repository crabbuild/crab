//! Bounded conditions for planning. Runtime values stay unknown until their owner
//! completes. Parsing both sides prevents a short-circuit from hiding a bad name.
use super::{Check, Fields, Value, identifier};
use std::collections::BTreeSet;

pub(super) struct Context<'a> {
    pub inputs: &'a Fields,
    pub github: &'a Fields,
    pub needs: &'a [&'a str],
    pub skipped: &'a [&'a str],
    pub step: Option<(&'a Fields, &'a BTreeSet<&'a str>)>,
}

type Operand = Option<Value>;

pub(super) struct Condition {
    pub enabled: Option<bool>,
    pub requires_success: bool,
}

impl Context<'_> {
    pub fn condition(&self, condition: Option<&Value>) -> Check<Condition> {
        // Job conditions imply success() unless the expression contains a
        // status call. A quoted function name must not change that default.
        let evaluate = |value, saw_status: bool| {
            let requires_success = self.step.is_none() && !saw_status;
            let enabled = if requires_success && !self.skipped.is_empty() {
                Some(false)
            } else {
                value
            };
            Condition {
                enabled,
                requires_success,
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
        let mut parser = Parser {
            rest,
            context: self,
            remaining: 256,
            allow_status: true,
            saw_status: false,
        };
        let result = parser.or(0)?;
        if !parser.rest.trim().is_empty() {
            return Err("unsupported condition syntax");
        }
        Ok(evaluate(result.as_ref().map(truth), parser.saw_status))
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
        let mut rest = group
            .as_str()
            .ok_or("expected a workflow concurrency group")?;
        if rest.len() > 16 * 1024 {
            return Err("concurrency group exceeds 16 KiB");
        }
        let mut name = String::new();
        let mut parser = Parser {
            rest: "",
            context: self,
            remaining: 256,
            allow_status: false,
            saw_status: false,
        };
        while let Some((literal, expression)) = rest.split_once("${{") {
            name.push_str(literal);
            parser.rest = expression;
            match parser.or(0)? {
                Some(Value::String(s)) => name.push_str(&s),
                Some(v @ (Value::Bool(_) | Value::Number(_))) => name.push_str(&v.to_string()),
                _ => return Err("unknown concurrency group value"),
            }
            if name.len() > 256 || !parser.take("}}") {
                return Err("invalid concurrency group expression or length");
            }
            rest = parser.rest;
        }
        name.push_str(rest);
        if name.trim().is_empty()
            || name.len() > 256
            || !name.bytes().all(|c| matches!(c, b' '..=b'~'))
        {
            return Err("expected 1 to 256 printable ASCII characters in concurrency group");
        }
        let cancel_in_progress = match cancel {
            None => false,
            Some(Value::Bool(b)) => *b,
            Some(Value::String(s)) if s.trim().starts_with("${{") => {
                parser.rest = &s.trim()[3..];
                let result = parser.or(0)?;
                if !parser.take("}}") || !parser.rest.trim().is_empty() {
                    return Err("invalid cancel-in-progress expression");
                }
                result
                    .and_then(|v| v.as_bool())
                    .ok_or("expected boolean cancel-in-progress")?
            }
            _ => return Err("expected boolean cancel-in-progress"),
        };
        Ok(super::Concurrency {
            group: name.to_ascii_lowercase(),
            cancel_in_progress,
        })
    }

    fn lookup(&self, token: &str) -> Check<Operand> {
        if token == "needs.*.result" {
            return Ok((self.needs.len() == self.skipped.len())
                .then(|| Value::Array(vec![Value::from("skipped"); self.needs.len()])));
        }
        let mut parts = token.split('.');
        let scope = parts.next();
        let key = parts
            .next()
            .filter(|key| identifier(key))
            .ok_or("invalid condition variable")?;
        let field = parts.next();
        let map = match (scope, field) {
            (Some("inputs"), None) => self.inputs,
            (Some("github"), None) => self.github,
            (Some("matrix"), None) => {
                self.step
                    .ok_or("job conditions run before matrix expansion")?
                    .0
            }
            (Some("needs"), Some("result"))
                if self.needs.contains(&key) && parts.next().is_none() =>
            {
                return Ok(self.skipped.contains(&key).then(|| Value::from("skipped")));
            }
            (Some("steps"), Some("outcome" | "conclusion"))
                if self.step.is_some_and(|(_, ids)| ids.contains(key))
                    && parts.next().is_none() =>
            {
                return Ok(None);
            }
            (Some("needs" | "steps"), Some("outputs")) => {
                let known = if scope == Some("needs") {
                    self.needs.contains(&key)
                } else {
                    self.step.is_some_and(|(_, ids)| ids.contains(key))
                };
                if known && parts.next().is_some_and(identifier) && parts.next().is_none() {
                    return Ok(None);
                }
                return Err("invalid output reference");
            }
            _ => return Err("unsupported condition or undeclared dependency"),
        };
        map.get(key)
            .cloned()
            .map(Some)
            .ok_or("unknown condition variable")
    }
}

fn truth(v: &Value) -> bool {
    match v {
        Value::Bool(b) => *b,
        Value::String(s) => !s.is_empty(),
        Value::Number(n) => n.as_f64() != Some(0.0),
        Value::Array(_) => true,
        _ => false,
    }
}

struct Parser<'a> {
    rest: &'a str,
    context: &'a Context<'a>,
    remaining: usize,
    allow_status: bool,
    saw_status: bool,
}

impl Parser<'_> {
    fn take(&mut self, token: &str) -> bool {
        if let Some(after) = self.rest.trim_start().strip_prefix(token) {
            self.rest = after;
            return true;
        }
        false
    }

    fn or(&mut self, depth: usize) -> Check<Operand> {
        let mut left = self.and(depth)?;
        while self.take("||") {
            let right = self.and(depth)?;
            left = left.and_then(|v| if truth(&v) { Some(v) } else { right });
        }
        Ok(left)
    }

    fn and(&mut self, depth: usize) -> Check<Operand> {
        let mut left = self.comparison(depth)?;
        while self.take("&&") {
            let right = self.comparison(depth)?;
            left = left.and_then(|v| if truth(&v) { right } else { Some(v) });
        }
        Ok(left)
    }

    fn comparison(&mut self, depth: usize) -> Check<Operand> {
        let left = self.atom(depth)?;
        let Some(op) = ["!=", "==", "<=", ">=", "<", ">"]
            .into_iter()
            .find(|op| self.take(op))
        else {
            return Ok(left);
        };
        let right = self.atom(depth)?;
        let (Some(left), Some(right)) = (left, right) else {
            return Ok(None);
        };
        let numeric = matches!((&left, &right), (Value::Number(_), Value::Number(_)));
        let order = match (left, right) {
            (Value::String(a), Value::String(b)) if a.is_ascii() && b.is_ascii() => {
                a.to_ascii_lowercase().cmp(&b.to_ascii_lowercase())
            }
            (Value::Bool(a), Value::Bool(b)) => a.cmp(&b),
            (Value::Number(a), Value::Number(b)) => a
                .as_f64()
                .and_then(|a| a.partial_cmp(&b.as_f64()?))
                .ok_or("invalid number")?,
            _ => return Err("unsupported comparison types or non-ASCII strings"),
        };
        let value = match op {
            "==" => order.is_eq(),
            "!=" => !order.is_eq(),
            "<" if numeric => order.is_lt(),
            ">" if numeric => order.is_gt(),
            "<=" if numeric => !order.is_gt(),
            ">=" if numeric => !order.is_lt(),
            _ => return Err("ordered comparisons require numbers"),
        };
        Ok(Some(Value::Bool(value)))
    }

    fn join(&mut self, depth: usize) -> Check<Operand> {
        let items = self.or(depth + 1)?;
        let separator = if self.take(",") {
            self.or(depth + 1)?
        } else {
            Some(Value::from(","))
        };
        if !self.take(")") {
            return Err("expected one or two join arguments");
        }
        let items = match &items {
            Some(Value::Array(values)) => Some(values.as_slice()),
            Some(value @ Value::String(_)) => Some(std::slice::from_ref(value)),
            None => None,
            _ => return Err("join requires a string or array of strings"),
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
            let text = value
                .as_str()
                .filter(|s| s.is_ascii())
                .ok_or("expected an ASCII string")?;
            let between = if index == 0 { "" } else { separator };
            if result.len() + between.len() + text.len() > 16 * 1024 {
                return Err("join result exceeds 16 KiB");
            }
            result.push_str(between);
            result.push_str(text);
        }
        Ok(Some(Value::String(result)))
    }

    fn predicate(&mut self, name: &str, depth: usize) -> Check<Operand> {
        if !self.take("(") {
            return Err("expected function arguments");
        }
        let left = self.or(depth + 1)?;
        if !self.take(",") {
            return Err("expected two arguments");
        }
        let right = self.or(depth + 1)?;
        if !self.take(")") {
            return Err("invalid function arguments");
        }
        if let Some(Value::Array(items)) = &left {
            if !name.eq_ignore_ascii_case("contains") {
                return Err("only contains accepts an array");
            }
            return match right {
                Some(Value::String(item)) if item.is_ascii() => {
                    Ok(Some(Value::Bool(items.iter().any(|v| {
                        v.as_str().is_some_and(|s| s.eq_ignore_ascii_case(&item))
                    }))))
                }
                None => Ok(None),
                _ => Err("expected an ASCII string for array membership"),
            };
        }
        let text = |v: Value| match v {
            Value::String(s) if s.is_ascii() => Ok(s.to_ascii_lowercase()),
            Value::Bool(b) => Ok(b.to_string()),
            Value::Number(n) if n.is_i64() => Ok(n.to_string()),
            _ => Err("expected an ASCII string, boolean or integer"),
        };
        let left = left.map(text).transpose()?;
        let right = right.map(text).transpose()?;
        let (Some(left), Some(right)) = (left, right) else {
            return Ok(None);
        };
        let result = if name.eq_ignore_ascii_case("contains") {
            left.contains(&right)
        } else if name.eq_ignore_ascii_case("startsWith") {
            left.starts_with(&right)
        } else {
            left.ends_with(&right)
        };
        Ok(Some(Value::Bool(result)))
    }

    fn atom(&mut self, depth: usize) -> Check<Operand> {
        if depth > 24 || self.remaining == 0 {
            return Err("condition too complex");
        }
        self.remaining -= 1;
        if self.take("!") {
            return Ok(self.atom(depth + 1)?.map(|v| Value::Bool(!truth(&v))));
        }
        if self.take("(") {
            let value = self.or(depth + 1)?;
            if !self.take(")") {
                return Err("missing condition parenthesis");
            }
            return Ok(value);
        }
        if self.take("'") {
            let mut text = String::new();
            loop {
                let (part, after) = self.rest.split_once('\'').ok_or("unterminated string")?;
                text.push_str(part);
                self.rest = after;
                let Some(after) = after.strip_prefix('\'') else {
                    break;
                };
                self.rest = after;
                text.push('\'');
            }
            return Ok(Some(Value::String(text)));
        }
        self.rest = self.rest.trim_start();
        let end = self
            .rest
            .find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | '*')))
            .unwrap_or(self.rest.len());
        let (token, rest) = self.rest.split_at(end);
        self.rest = rest;
        match token {
            "true" | "false" => Ok(Some(Value::Bool(token == "true"))),
            "success" | "failure" | "always" | "cancelled"
                if self.allow_status && self.take("(") && self.take(")") =>
            {
                self.saw_status = true;
                if token == "always" {
                    return Ok(Some(Value::Bool(true)));
                }
                if self.context.step.is_some()
                    || self.context.needs.len() != self.context.skipped.len()
                {
                    return Ok(None);
                }
                Ok(Some(Value::Bool(
                    token == "success" && self.context.needs.is_empty(),
                )))
            }
            name if name.eq_ignore_ascii_case("join") && self.take("(") => self.join(depth),
            name if name.eq_ignore_ascii_case("fromJSON") && self.take("(") => {
                let arg = self.or(depth + 1)?;
                if !self.take(")") {
                    return Err("expected one fromJSON argument");
                }
                let Some(arg) = arg else { return Ok(None) };
                let json = arg
                    .as_str()
                    .filter(|s| s.len() <= 16 * 1024)
                    .ok_or("fromJSON requires a string up to 16 KiB")?;
                let value: Value =
                    serde_json::from_str(json).map_err(|_| "invalid fromJSON value")?;
                match &value {
                    Value::Bool(_) | Value::String(_) | Value::Number(_) => {}
                    Value::Array(items)
                        if items.len() <= 256
                            && items.iter().all(|v| v.as_str().is_some_and(str::is_ascii)) => {}
                    _ => return Err("expected a scalar or up to 256 ASCII strings"),
                }
                Ok(Some(value))
            }
            name if ["contains", "startsWith", "endsWith"]
                .iter()
                .any(|f| name.eq_ignore_ascii_case(f)) =>
            {
                self.predicate(name, depth)
            }
            "" => Err("expected condition operand"),
            _ if token.starts_with(|c: char| c.is_ascii_digit() || c == '-') => token
                .parse()
                .map(|number| Some(Value::Number(number)))
                .map_err(|_| "invalid condition number"),
            _ => self.context.lookup(token),
        }
    }
}

#[cfg(test)]
#[test]
fn workflow_groups_must_resolve_before_admission() {
    let plan = |group: &str| {
        super::fixture(&format!(
            "name: CI\non: workflow_dispatch\nconcurrency: {group}\njobs: {{test: {{runs-on: ubuntu-latest, steps: [{{run: echo hi}}]}}}}"
        ))
    };
    let group = plan("{group: '${{ github.workflow }}-${{ github.ref }}', queue: single, cancel-in-progress: \"${{ github.ref_name == 'main' }}\"}").unwrap().concurrency.unwrap();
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
        skipped: &[],
        step: None,
    };
    let evaluate = |s: &str| context.condition(Some(&Value::from(s))).map(|c| c.enabled);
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
        skipped: &[],
        step: None,
    };
    let evaluate = |s: &str| context.condition(Some(&Value::from(s))).map(|c| c.enabled);
    for (expression, expected) in [
        (
            r#"contains(fromJSON('["push","pull_request"]'), 'PUSH')"#,
            Some(true),
        ),
        (r#"contains(fromJSON('["push"]'), 'us')"#, Some(false)),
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
            .unwrap()
            .enabled,
        Some(false)
    );
    for invalid in [
        "fromJSON('invalid')",
        "fromJSON('[[1]]')",
        "fromJSON('{}')",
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
