use serde_yaml::Value;

use super::*;

fn make_ctx(vars_yaml: &str, params_yaml: &str) -> TemplateContext {
    let vars: Value = if vars_yaml.is_empty() {
        Value::Mapping(serde_yaml::Mapping::new())
    } else {
        serde_yaml::from_str(vars_yaml).unwrap()
    };
    let params: Value = if params_yaml.is_empty() {
        Value::Mapping(serde_yaml::Mapping::new())
    } else {
        serde_yaml::from_str(params_yaml).unwrap()
    };
    TemplateContext::new(vars, params, false)
}

#[test]
fn no_expressions_passes_through() {
    let ctx = TemplateContext::empty();
    assert_eq!(substitute("hello world", &ctx).unwrap(), "hello world");
}

#[test]
fn simple_substitution() {
    let ctx = make_ctx("codedir: src", "");
    assert_eq!(
        substitute("python ${codedir}/train.py", &ctx).unwrap(),
        "python src/train.py"
    );
}

#[test]
fn nested_path_substitution() {
    let ctx = make_ctx("", "model:\n  lr: 0.001\n  epochs: 10");
    assert_eq!(
        substitute("--lr ${model.lr} --epochs ${model.epochs}", &ctx).unwrap(),
        "--lr 0.001 --epochs 10"
    );
}

#[test]
fn multiple_expressions() {
    let ctx = make_ctx("src: code\ndata: datasets", "");
    assert_eq!(
        substitute("${src}/train.py ${data}/input.csv", &ctx).unwrap(),
        "code/train.py datasets/input.csv"
    );
}

#[test]
fn escaped_expression_not_resolved() {
    let ctx = TemplateContext::empty();
    let result = substitute("echo \\${HOME}", &ctx).unwrap();
    assert_eq!(result, "echo ${HOME}");
}

#[test]
fn array_index_syntax() {
    let ctx = make_ctx("", "widths:\n  - 64\n  - 128\n  - 256");
    assert_eq!(substitute("${widths[0]}", &ctx).unwrap(), "64");
    assert_eq!(substitute("${widths[2]}", &ctx).unwrap(), "256");
}

#[test]
fn undefined_key_returns_error() {
    let ctx = TemplateContext::empty();
    let err = substitute("${nonexistent}", &ctx).unwrap_err();
    assert!(matches!(
        err,
        crate::WorkflowError::TemplateUndefined { .. }
    ));
}

#[test]
fn mixed_literal_and_expressions() {
    let ctx = make_ctx("name: world", "");
    assert_eq!(substitute("hello ${name}!", &ctx).unwrap(), "hello world!");
}

#[test]
fn empty_input() {
    let ctx = TemplateContext::empty();
    assert_eq!(substitute("", &ctx).unwrap(), "");
}

#[test]
fn expression_at_start_and_end() {
    let ctx = make_ctx("a: alpha\nb: beta", "");
    assert_eq!(substitute("${a}${b}", &ctx).unwrap(), "alphabeta");
}

#[test]
fn dollar_without_brace_passes_through() {
    let ctx = TemplateContext::empty();
    assert_eq!(substitute("cost is $5", &ctx).unwrap(), "cost is $5");
}

#[test]
fn normalize_bracket_to_dot() {
    assert_eq!(normalize_expr("widths[0]"), "widths.0");
    assert_eq!(normalize_expr("a.b[1].c[2]"), "a.b.1.c.2");
    assert_eq!(normalize_expr("simple"), "simple");
}

#[test]
fn command_substitution_unpacks_dictionary() {
    let ctx = make_ctx(
        "",
        "mydict:\n  foo: foo\n  bar: 1\n  bool: true\n  nested:\n    baz: bar\n  list: [2, 3, 'qux']\n",
    );

    let resolved = substitute_cmd("R train.r ${mydict}", &ctx).unwrap();

    assert_eq!(
        resolved,
        "R train.r --foo 'foo' --bar 1 --bool --nested.baz 'bar' --list 2 3 'qux'"
    );
}

#[test]
fn regular_substitution_rejects_dictionary() {
    let ctx = make_ctx("", "mydict:\n  foo: foo\n");

    let err = substitute("${mydict}", &ctx).unwrap_err();

    assert!(matches!(err, WorkflowError::TemplateInvalid { .. }));
}
