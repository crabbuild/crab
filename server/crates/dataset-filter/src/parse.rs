//! The `/filter` endpoint's `where` and `orderby` parameters.
//!
//! Both parse with the DuckDB dialect of `sqlparser`, matching the Reference_Viewer's DuckDB quoting: double quotes
//! delimit identifiers and single quotes delimit strings. Identifiers resolve
//! like DuckDB's, exactly first and then case-insensitively. An allowlist
//! check lowers the AST to row predicates over the Split's columns;
//! anything outside it is a 422 before any read.

use super::{Condition, Filter, Operator, Sort};
use arrow_schema::{DataType, FieldRef, Schema};
use serde_json::Value as Json;
use sqlparser::{
    ast::{self, BinaryOperator, Ident, OrderByExpr, UnaryOperator, Value},
    dialect::DuckDbDialect,
    parser::Parser,
    tokenizer::Token,
};

/// Longest accepted parameter, in bytes.
const MAX_LENGTH: usize = 4096;
/// AST nodes one `where` may hold, including list items. Keeps the SQLite
/// statement under its expression depth and parameter limits.
const MAX_NODES: usize = 256;
const MAX_ORDER: usize = 8;
const WHERE: &str = "Parameter 'where' is invalid";
const ORDER_BY: &str = "Parameter 'orderby' is invalid";

/// Parses `where` and `orderby` over `schema`'s columns. An absent or blank
/// parameter adds nothing. Returns the parameter error for SQL outside the
/// allowlist, unknown or ambiguous columns and type mismatches.
pub fn parse(
    predicate: Option<&str>,
    order: Option<&str>,
    schema: &Schema,
) -> Result<Filter, &'static str> {
    let predicate = match present(predicate) {
        Some(sql) => Some(predicate_ast(sql, schema)?.1),
        None => None,
    };
    let order = match present(order) {
        Some(sql) => order_ast(sql, schema)?.1,
        None => Vec::new(),
    };
    Ok(Filter { predicate, order })
}

fn present(value: Option<&str>) -> Option<&str> {
    value.filter(|value| !value.trim().is_empty())
}

fn parser(sql: &str) -> Option<Parser<'_>> {
    if sql.len() > MAX_LENGTH {
        return None;
    }
    Parser::new(&DuckDbDialect {}).try_with_sql(sql).ok()
}

/// The accepted `where` AST and its lowering.
fn predicate_ast(sql: &str, schema: &Schema) -> Result<(ast::Expr, Condition), &'static str> {
    let accepted = parser(sql).and_then(|mut parser| {
        let expr = parser.parse_expr().ok()?;
        (parser.peek_token().token == Token::EOF).then_some(expr)
    });
    let ast = accepted.ok_or(WHERE)?;
    let mut lowering = Lowering { schema, nodes: 0 };
    let expr = lowering.predicate(&ast).ok_or(WHERE)?;
    Ok((ast, expr))
}

/// The accepted `orderby` AST and its lowering. Unspecified null placement
/// is DuckDB's default, `NULLS LAST` in both directions.
fn order_ast(sql: &str, schema: &Schema) -> Result<(Vec<OrderByExpr>, Vec<Sort>), &'static str> {
    let accepted = parser(sql).and_then(|mut parser| {
        let list = parser
            .parse_comma_separated(Parser::parse_order_by_expr)
            .ok()?;
        (parser.peek_token().token == Token::EOF).then_some(list)
    });
    let list = accepted
        .filter(|list| list.len() <= MAX_ORDER)
        .ok_or(ORDER_BY)?;
    let mut lowering = Lowering { schema, nodes: 0 };
    let order = list
        .iter()
        .map(|item| {
            if item.with_fill.is_some() {
                return None;
            }
            let (column, _) = lowering.column(&item.expr)?;
            Some(Sort {
                column,
                descending: item.options.asc == Some(false),
                nulls_first: item.options.nulls_first.unwrap_or(false),
            })
        })
        .collect::<Option<Vec<_>>>()
        .ok_or(ORDER_BY)?;
    Ok((list, order))
}

/// What a column or literal holds, as far as the allowlist compares it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Kind {
    Bool,
    Number,
    Text,
    /// Dates, timestamps and the null type: `IS NULL` and `ORDER BY` only.
    /// Their row JSON differs between the SQLite and columnar indexes, so
    /// literal comparisons could disagree.
    Opaque,
}

fn kind(data_type: &DataType) -> Option<Kind> {
    Some(match data_type {
        DataType::Boolean => Kind::Bool,
        DataType::Int8
        | DataType::Int16
        | DataType::Int32
        | DataType::Int64
        | DataType::UInt8
        | DataType::UInt16
        | DataType::UInt32
        | DataType::UInt64
        | DataType::Float32
        | DataType::Float64 => Kind::Number,
        DataType::Utf8 | DataType::LargeUtf8 | DataType::Utf8View => Kind::Text,
        DataType::Null | DataType::Date32 | DataType::Date64 | DataType::Timestamp(..) => {
            Kind::Opaque
        }
        DataType::Dictionary(_, value) => kind(value)?,
        // Nested, binary and decimal cells have no scalar key in the indexes.
        _ => return None,
    })
}

struct Lowering<'a> {
    schema: &'a Schema,
    nodes: usize,
}

impl Lowering<'_> {
    fn visit(&mut self) -> Option<()> {
        self.nodes += 1;
        (self.nodes <= MAX_NODES).then_some(())
    }

    fn predicate(&mut self, expr: &ast::Expr) -> Option<Condition> {
        self.visit()?;
        match expr {
            ast::Expr::Nested(inner) => self.predicate(inner),
            ast::Expr::BinaryOp { left, op, right } => {
                let combine = match op {
                    BinaryOperator::And => Condition::And,
                    BinaryOperator::Or => Condition::Or,
                    op => return self.compare(left, comparison(op)?, right),
                };
                Some(combine(
                    Box::new(self.predicate(left)?),
                    Box::new(self.predicate(right)?),
                ))
            }
            ast::Expr::UnaryOp {
                op: UnaryOperator::Not,
                expr,
            } => Some(Condition::Not(Box::new(self.predicate(expr)?))),
            ast::Expr::IsNull(column) => Some(Condition::IsNull(self.column(column)?.0)),
            ast::Expr::IsNotNull(column) => Some(Condition::Not(Box::new(Condition::IsNull(
                self.column(column)?.0,
            )))),
            ast::Expr::InList {
                expr,
                list,
                negated,
            } => {
                let (column, kind) = self.comparable(expr)?;
                if list.is_empty() {
                    return None;
                }
                let list = list
                    .iter()
                    .map(|item| self.literal(item, kind))
                    .collect::<Option<_>>()?;
                Some(negate(
                    *negated,
                    Condition::In {
                        column,
                        values: list,
                    },
                ))
            }
            ast::Expr::Like {
                negated,
                any: false,
                expr,
                pattern,
                escape_char: None,
            } => self.like(expr, pattern, *negated, false),
            ast::Expr::ILike {
                negated,
                any: false,
                expr,
                pattern,
                escape_char: None,
            } => self.like(expr, pattern, *negated, true),
            // DuckDB reads a boolean column as a predicate.
            ast::Expr::Identifier(_) => match self.column(expr)? {
                (column, Kind::Bool) => Some(Condition::Compare {
                    column,
                    op: Operator::Eq,
                    value: Json::Bool(true),
                }),
                _ => None,
            },
            _ => None,
        }
    }

    /// One side is a column and the other a literal of its kind.
    fn compare(&mut self, left: &ast::Expr, op: Operator, right: &ast::Expr) -> Option<Condition> {
        if let Some((column, kind)) = self.comparable(left) {
            let value = self.literal(right, kind)?;
            return Some(Condition::Compare { column, op, value });
        }
        let (column, kind) = self.comparable(right)?;
        let value = self.literal(left, kind)?;
        // Normalize a literal on the left to the index's column-first comparison.
        let op = match op {
            Operator::Lt => Operator::Gt,
            Operator::Le => Operator::Ge,
            Operator::Gt => Operator::Lt,
            Operator::Ge => Operator::Le,
            other => other,
        };
        Some(Condition::Compare { column, op, value })
    }

    fn like(
        &mut self,
        expr: &ast::Expr,
        pattern: &ast::Expr,
        negated: bool,
        case_insensitive: bool,
    ) -> Option<Condition> {
        let column = match self.column(expr)? {
            (column, Kind::Text) => column,
            _ => return None,
        };
        let Json::String(pattern) = self.literal(pattern, Kind::Text)? else {
            return None;
        };
        Some(negate(
            negated,
            Condition::Like {
                column,
                pattern,
                case_insensitive,
            },
        ))
    }

    /// A column whose values compare with literals.
    fn comparable(&mut self, expr: &ast::Expr) -> Option<(String, Kind)> {
        self.column(expr).filter(|(_, kind)| *kind != Kind::Opaque)
    }

    fn column(&mut self, expr: &ast::Expr) -> Option<(String, Kind)> {
        self.visit()?;
        match expr {
            ast::Expr::Nested(inner) => self.column(inner),
            ast::Expr::Identifier(ident) => {
                let field = resolve(self.schema, ident)?;
                if field.extension_type_name() == Some("arrow.json") {
                    return None;
                }
                let kind = kind(field.data_type())?;
                Some((field.name().clone(), kind))
            }
            _ => None,
        }
    }

    /// A non-null literal of `kind`. Integers stay exact 64-bit values.
    fn literal(&mut self, expr: &ast::Expr, kind: Kind) -> Option<Json> {
        self.visit()?;
        let (value, found) = match expr {
            ast::Expr::Nested(inner) => return self.literal(inner, kind),
            ast::Expr::UnaryOp {
                op: op @ (UnaryOperator::Minus | UnaryOperator::Plus),
                expr,
            } => match expr.as_ref() {
                ast::Expr::Value(value) => match &value.value {
                    Value::Number(digits, false) => {
                        (number(digits, *op == UnaryOperator::Minus)?, Kind::Number)
                    }
                    _ => return None,
                },
                _ => return None,
            },
            ast::Expr::Value(value) => match &value.value {
                Value::Number(digits, false) => (number(digits, false)?, Kind::Number),
                Value::SingleQuotedString(text) => (Json::String(text.clone()), Kind::Text),
                Value::Boolean(value) => (Json::Bool(*value), Kind::Bool),
                _ => return None,
            },
            _ => return None,
        };
        (found == kind).then_some(value)
    }
}

fn comparison(op: &BinaryOperator) -> Option<Operator> {
    Some(match op {
        BinaryOperator::Eq => Operator::Eq,
        BinaryOperator::NotEq => Operator::Ne,
        BinaryOperator::Lt => Operator::Lt,
        BinaryOperator::LtEq => Operator::Le,
        BinaryOperator::Gt => Operator::Gt,
        BinaryOperator::GtEq => Operator::Ge,
        _ => return None,
    })
}

fn negate(negated: bool, condition: Condition) -> Condition {
    if negated {
        Condition::Not(Box::new(condition))
    } else {
        condition
    }
}

/// A decimal literal: integers as `Int64` or `UInt64`, others as finite
/// `Float64`. Integers past 64 bits are rejected rather than rounded.
fn number(digits: &str, negative: bool) -> Option<Json> {
    if digits.bytes().all(|b| b.is_ascii_digit()) {
        let signed = if negative {
            format!("-{digits}")
        } else {
            digits.to_owned()
        };
        if let Ok(value) = signed.parse::<i64>() {
            return Some(value.into());
        }
        return match negative {
            false => digits.parse::<u64>().ok().map(Json::from),
            true => None,
        };
    }
    if !digits
        .bytes()
        .all(|b| b.is_ascii_digit() || matches!(b, b'.' | b'e' | b'E' | b'+' | b'-'))
    {
        return None;
    }
    let value = digits.parse::<f64>().ok()?;
    serde_json::Number::from_f64(if negative { -value } else { value }).map(Json::Number)
}

/// DuckDB resolution: an exact name, else the one case-insensitive match.
/// Only bare and double-quoted identifiers name columns.
fn resolve<'a>(schema: &'a Schema, ident: &Ident) -> Option<&'a FieldRef> {
    if !matches!(ident.quote_style, None | Some('"')) {
        return None;
    }
    let fields = schema.fields();
    if let Some(field) = fields.iter().find(|f| f.name() == &ident.value) {
        return Some(field);
    }
    let mut folded = fields
        .iter()
        .filter(|f| f.name().to_lowercase() == ident.value.to_lowercase());
    match (folded.next(), folded.next()) {
        (Some(field), None) => Some(field),
        _ => None,
    }
}

#[cfg(test)]
#[path = "parse_tests.rs"]
mod tests;
