//! Consume one YAML event stream. Bound what aliases copy, and keep source
//! positions through key sorting, matrix expansion and local calls.
use super::{Check, Fields, Value};
use std::{borrow::Cow, collections::BTreeMap, str::Chars};
use yaml_rust2::{
    parser::{Event, Parser},
    scanner::TScalarStyle,
};

const MAX_LEVELS: usize = 32;

#[derive(Clone, Default)]
pub struct Location {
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
    anchors: BTreeMap<usize, (Value, Location)>,
}

const FLOW: &str = "invalid indentation in brackets";

pub fn parse(source: &str, line: &mut Option<usize>) -> Check<(Value, Location)> {
    // Unlike other parsers, this one refuses a line inside of brackets that
    // starts at its key or before it, such as the last bracket of a list.
    // Spaces have no meaning there, so move the line. Each pass finds a later one.
    let mut text = Cow::Borrowed(source);
    let mut moved = 0;
    for _ in 0..64 {
        let result = read(&text, line);
        let found = line.unwrap_or_default();
        if !matches!(result, Err(FLOW)) || found <= moved {
            return result;
        }
        moved = found;
        // The parser also ends a line at a lone carriage return.
        let end = |&(at, c): &(usize, &str)| c == "\n" || !text[at + 1..].starts_with('\n');
        let mut ends = text.match_indices(['\n', '\r']).filter(end);
        let before = found.checked_sub(2).and_then(|n| ends.nth(n));
        let start = before.map_or(0, |(at, _)| at + 1);
        text.to_mut().insert_str(start, &" ".repeat(256));
    }
    Err(FLOW)
}

fn read(source: &str, line: &mut Option<usize>) -> Check<(Value, Location)> {
    let mut reader = Reader {
        parser: Parser::new_from_str(source),
        line,
        remaining: 16_384,
        anchors: BTreeMap::new(),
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

// The tokens and the levels of a value. A long text counts as several tokens.
fn size(value: &Value) -> (usize, usize) {
    let text = |text: &str| 1 + text.len() / 16;
    let parts: Vec<_> = match value {
        Value::Object(map) => {
            let entry = |(key, value): (&String, _)| (text(key), size(value));
            let entries = map.iter().map(entry);
            let entries = entries.map(|(key, (tokens, levels))| (key + tokens, levels));
            entries.collect()
        }
        Value::Array(items) => items.iter().map(size).collect(),
        Value::String(value) => return (text(value), 0),
        _ => return (1, 0),
    };
    let tokens = parts.iter().map(|(tokens, _)| tokens).sum::<usize>();
    let levels = parts.iter().map(|(_, levels)| levels + 1).max();
    (tokens + 1, levels.unwrap_or(1))
}

impl Reader<'_, '_> {
    fn next(&mut self) -> Check<Event> {
        self.remaining = self
            .remaining
            .checked_sub(1)
            .ok_or("too many YAML tokens")?;
        let (event, mark) = self.parser.next_token().map_err(|error| {
            *self.line = Some(error.marker().line());
            match error.info() {
                "invalid indentation" | "invalid indentation in flow construct" => FLOW,
                _ => "invalid workflow YAML",
            }
        })?;
        *self.line = Some(mark.line());
        Ok(event)
    }

    // A copy counts like its original. A short file must not become a huge one.
    fn alias(&mut self, id: usize, location: &mut Location, depth: usize) -> Check<Value> {
        let (value, known) = self.anchors.get(&id).ok_or("unknown YAML alias")?;
        let (tokens, levels) = size(value);
        if depth + levels > MAX_LEVELS {
            return Err("workflow YAML exceeds 32 levels");
        }
        let remaining = self.remaining.checked_sub(tokens);
        self.remaining = remaining.ok_or("too many YAML tokens")?;
        *location = known.clone();
        Ok(value.clone())
    }

    fn value(&mut self, event: Event, location: &mut Location, depth: usize) -> Check<Value> {
        if depth > MAX_LEVELS {
            return Err("workflow YAML exceeds 32 levels");
        }
        location.line = self.line.unwrap_or(1);
        let anchor = match &event {
            Event::Alias(id) => return self.alias(*id, location, depth),
            Event::Scalar(_, _, id, None)
            | Event::MappingStart(id, None)
            | Event::SequenceStart(id, None) => *id,
            _ => return Err("YAML tags are unsupported"),
        };
        let value = self.content(event, location, depth)?;
        if anchor != 0 {
            self.anchors
                .insert(anchor, (value.clone(), location.clone()));
        }
        Ok(value)
    }

    fn content(&mut self, event: Event, location: &mut Location, depth: usize) -> Check<Value> {
        match event {
            Event::Scalar(s, style, ..) => {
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
            Event::MappingStart(..) => {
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
            _ => {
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
        }
    }
}

#[cfg(test)]
#[path = "source_tests.rs"]
mod tests;
