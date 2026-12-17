//! Consume one YAML event stream. Reject references before expansion and keep
//! source positions through key sorting, matrix expansion and local calls.
use super::{Check, Fields, Value};
use std::{collections::BTreeMap, str::Chars};
use yaml_rust2::{
    parser::{Event, Parser},
    scanner::TScalarStyle,
};

#[derive(Default)]
pub(super) struct Location {
    pub line: usize,
    children: BTreeMap<String, Location>,
}

impl Location {
    pub fn at(&self, key: &str) -> &Self {
        self.children.get(key).unwrap_or(self)
    }
}

struct Reader<'a, 'b> {
    parser: Parser<Chars<'a>>,
    line: &'b mut Option<usize>,
    remaining: usize,
}

pub(super) fn parse(source: &str, line: &mut Option<usize>) -> Check<(Value, Location)> {
    let mut reader = Reader {
        parser: Parser::new_from_str(source),
        line,
        remaining: 16_384,
    };
    if reader.next()? != Event::StreamStart || reader.next()? != Event::DocumentStart {
        return Err("expected a YAML document");
    }
    let first = reader.next()?;
    let mut root = Location::default();
    let doc = reader.value(first, &mut root, 0)?;
    if reader.next()? != Event::DocumentEnd || reader.next()? != Event::StreamEnd {
        return Err("expected exactly one YAML document");
    }
    *line = Some(root.line);
    Ok((doc, root))
}

impl Reader<'_, '_> {
    fn next(&mut self) -> Check<Event> {
        self.remaining = self
            .remaining
            .checked_sub(1)
            .ok_or("too many YAML tokens")?;
        let (event, mark) = self.parser.next_token().map_err(|error| {
            *self.line = Some(error.marker().line());
            "invalid workflow YAML"
        })?;
        *self.line = Some(mark.line());
        Ok(event)
    }

    fn value(&mut self, event: Event, location: &mut Location, depth: usize) -> Check<Value> {
        if depth > 32 {
            return Err("workflow YAML exceeds 32 levels");
        }
        location.line = self.line.unwrap_or(1);
        match event {
            Event::Scalar(s, style, 0, None) => {
                if s.contains('\0') {
                    return Err("NUL in workflow scalar");
                }
                if style == TScalarStyle::Plain {
                    match s.as_str() {
                        "" | "~" | "null" | "Null" | "NULL" => return Ok(Value::Null),
                        "true" | "True" | "TRUE" => return Ok(Value::Bool(true)),
                        "false" | "False" | "FALSE" => return Ok(Value::Bool(false)),
                        _ => {
                            if let Ok(number) = s.parse::<serde_json::Number>() {
                                return Ok(Value::Number(number));
                            }
                        }
                    }
                }
                Ok(Value::String(s))
            }
            Event::MappingStart(0, None) => {
                let mut fields = Fields::new();
                loop {
                    let key = match self.next()? {
                        Event::MappingEnd => break,
                        Event::Scalar(s, _, 0, None) if !s.is_empty() && !s.contains('\0') => s,
                        _ => return Err("expected a plain YAML key"),
                    };
                    if fields.contains_key(&key) {
                        return Err("duplicate YAML key");
                    }
                    let key_line = self.line.unwrap_or(1);
                    let event = self.next()?;
                    let child = location.children.entry(key.clone()).or_default();
                    fields.insert(key, self.value(event, child, depth + 1)?);
                    child.line = key_line;
                }
                Ok(Value::Object(fields))
            }
            Event::SequenceStart(0, None) => {
                let mut values = Vec::new();
                loop {
                    let event = self.next()?;
                    if event == Event::SequenceEnd {
                        break;
                    }
                    let child = location
                        .children
                        .entry(values.len().to_string())
                        .or_default();
                    values.push(self.value(event, child, depth + 1)?);
                }
                Ok(Value::Array(values))
            }
            _ => Err("YAML tags, anchors and aliases are unsupported"),
        }
    }
}
