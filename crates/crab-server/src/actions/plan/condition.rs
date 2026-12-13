//! Bounded conditions for planning. Runtime values stay unknown until their owner
//! completes. Parsing both sides prevents a short-circuit from hiding a bad name.
use super::{Check, Fields, Value, identifier};
use std::collections::BTreeSet;

pub(super) struct Context<'a> {
    pub inputs: &'a Fields,
    pub github: &'a Fields,
    pub needs: &'a [&'a str],
    pub step: Option<(&'a Fields, &'a BTreeSet<&'a str>)>,
}

type Operand = Option<Value>;

impl Context<'_> {
    pub fn enabled(&self, condition: Option<&Value>) -> Check<Option<bool>> {
        let Some(condition) = condition else {
            return Ok(Some(true));
        };
        if let Some(enabled) = condition.as_bool() {
            return Ok(Some(enabled));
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
        };
        let result = parser.or(0)?;
        if !parser.rest.trim().is_empty() {
            return Err("unsupported condition syntax");
        }
        Ok(result.as_ref().map(truth))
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
                return Ok(None);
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
        _ => false,
    }
}

struct Parser<'a> {
    rest: &'a str,
    context: &'a Context<'a>,
    remaining: usize,
    allow_status: bool,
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
        let negate = self.take("!=");
        if !negate && !self.take("==") {
            return Ok(left);
        }
        let right = self.atom(depth)?;
        let (Some(left), Some(right)) = (left, right) else {
            return Ok(None);
        };
        let equal = match (left, right) {
            (Value::String(a), Value::String(b)) if a.is_ascii() && b.is_ascii() => {
                a.eq_ignore_ascii_case(&b)
            }
            (Value::Bool(a), Value::Bool(b)) => a == b,
            (Value::Number(a), Value::Number(b)) => a.as_f64() == b.as_f64(),
            _ => return Err("unsupported comparison types or non-ASCII strings"),
        };
        Ok(Some(Value::Bool(equal != negate)))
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
            .find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_')))
            .unwrap_or(self.rest.len());
        let (token, rest) = self.rest.split_at(end);
        self.rest = rest;
        match token {
            "true" | "false" => Ok(Some(Value::Bool(token == "true"))),
            "success" | "failure" | "always" | "cancelled"
                if self.allow_status && self.take("(") && self.take(")") =>
            {
                if token == "always" {
                    return Ok(Some(Value::Bool(true)));
                }
                if self.context.step.is_some() || !self.context.needs.is_empty() {
                    return Ok(None);
                }
                Ok(Some(Value::Bool(token == "success")))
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
