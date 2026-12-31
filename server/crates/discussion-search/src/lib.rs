//! Discussion query tokens, indexed filters and stable ordering for issues and pull requests.

pub mod counts;
pub mod order;
pub mod page;
pub mod text;

const MAX_TERMS: usize = 64;

#[derive(Debug, PartialEq)]
pub enum Token {
    Atom(String),
    And,
    Or,
    Open,
    Close,
}

pub fn tokenize(source: &str) -> Result<Vec<Token>, &'static str> {
    if source.is_empty()
        || source.trim() != source
        || source.chars().count() > 256
        || source.chars().any(char::is_control)
    {
        return Err("Search query must contain 1–256 characters without controls");
    }
    let mut characters = source.chars().peekable();
    let mut tokens = Vec::new();
    while let Some(character) = characters.next() {
        if character.is_whitespace() {
            continue;
        }
        if tokens.len() >= MAX_TERMS {
            return Err("Search query has too many terms");
        }
        match character {
            '(' => tokens.push(Token::Open),
            ')' => tokens.push(Token::Close),
            _ => {
                let mut atom = String::from(character);
                let mut quoted = character == '"';
                let mut escaped = false;
                while let Some(&next) = characters.peek() {
                    if !quoted && (next.is_whitespace() || next == '(' || next == ')') {
                        break;
                    }
                    characters.next();
                    atom.push(next);
                    if escaped {
                        escaped = false;
                    } else if quoted && next == '\\' {
                        escaped = true;
                    } else if next == '"' {
                        quoted = !quoted;
                    }
                }
                if quoted {
                    return Err("Search query has an unclosed quotation mark");
                }
                tokens.push(match atom.as_str() {
                    "AND" => Token::And,
                    "OR" => Token::Or,
                    _ => Token::Atom(atom),
                });
            }
        }
    }
    Ok(tokens)
}

pub fn unquote(value: &str) -> Result<String, &'static str> {
    if value.is_empty() {
        return Err("Search qualifier or phrase needs a value");
    }
    if !value.starts_with('"') {
        return (!value.contains('"'))
            .then(|| value.to_owned())
            .ok_or("Search quotation marks must enclose the whole value");
    }
    let inner = value
        .strip_prefix('"')
        .and_then(|value| value.strip_suffix('"'))
        .ok_or("Search query has an unclosed quotation mark")?;
    let mut result = String::new();
    let mut characters = inner.chars();
    while let Some(character) = characters.next() {
        match character {
            '"' => return Err("Search quotation marks must enclose the whole value"),
            '\\' => match characters.next() {
                Some(escaped @ ('"' | '\\')) => result.push(escaped),
                _ => {
                    return Err("Search quoted values only escape quotation marks and backslashes");
                }
            },
            _ => result.push(character),
        }
    }
    if result.trim().is_empty() {
        return Err("Search qualifier or phrase needs a value");
    }
    Ok(result)
}

pub fn label_names(value: &str) -> Result<Vec<String>, &'static str> {
    let mut quoted = false;
    let mut escaped = false;
    let mut start = 0;
    let mut names = Vec::new();
    for (offset, character) in value.char_indices() {
        if escaped {
            escaped = false;
        } else if quoted && character == '\\' {
            escaped = true;
        } else if character == '"' {
            quoted = !quoted;
        } else if character == ',' && !quoted {
            names.push(unquote(&value[start..offset])?.to_lowercase());
            start = offset + 1;
        }
    }
    names.push(unquote(&value[start..])?.to_lowercase());
    Ok(names)
}

#[cfg(test)]
mod tests;
