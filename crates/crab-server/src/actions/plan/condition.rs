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
        };
        let result = parser.or(0)?;
        if !parser.rest.trim().is_empty() {
            return Err("unsupported condition syntax");
        }
        Ok(result.as_ref().map(truth))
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
            "success" | "failure" | "always" | "cancelled" if self.take("(") && self.take(")") => {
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
