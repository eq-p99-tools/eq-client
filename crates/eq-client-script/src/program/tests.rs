use std::fmt::Write as _;

use super::*;

#[test]
fn execution_locations_keep_comments_and_blank_lines() {
    let source = "\u{feff}# a scenario\r\n\r\nreport(\"first\")\r\n# another comment\r\nreport(\"second\")\r\n";
    let program = Program::parse(source, Path::new("scripts")).unwrap();
    assert_eq!(
        program
            .instructions()
            .iter()
            .map(Instruction::line)
            .collect::<Vec<_>>(),
        [3, 5]
    );
    assert_eq!(program.source(), source.trim_start_matches('\u{feff}'));
    assert_eq!(
        program.clone().into_steps().unwrap(),
        crate::parse(source, Path::new("scripts")).unwrap()
    );
}

#[test]
fn errors_point_to_the_source_instead_of_the_step_index() {
    let error = Program::parse("# scenario\n\nnot_a_command()\n", Path::new(".")).unwrap_err();
    assert_eq!(error.line, Some(3));
    assert!(error.to_string().starts_with("script line 3: "));
}

#[test]
fn diagnostics_find_every_bad_line_and_keep_execution_atomic() {
    let source =
        "# note\nwait(\"invalid\")\nreport(\"valid\")\npress(\"UNKNOWN\")\n\nno_command()\n";
    let errors = Program::diagnostics(source, Path::new("."));
    assert_eq!(
        errors.iter().map(|error| error.line).collect::<Vec<_>>(),
        [Some(2), Some(4), Some(6)]
    );
    assert_eq!(
        Program::parse(source, Path::new(".")).unwrap_err(),
        errors[0]
    );
    assert_eq!(Program::diagnostics("wait(1)\n", Path::new(".")), []);
}

/// The text each error's span covers, by line.
fn spans(source: &str) -> Vec<(usize, &str)> {
    let lines = source.lines().collect::<Vec<_>>();
    Program::diagnostics(source, Path::new("."))
        .into_iter()
        .map(|error| {
            let line = error.line.unwrap();
            (line, &lines[line - 1][error.span.unwrap()])
        })
        .collect()
}

#[test]
fn errors_point_at_the_words_they_are_about() {
    let source = concat!(
        "pres(\"I\") # typo\n",
        "wait(soon)\n",
        "n: int = 1 + \"é\"\n",
        "m: int = missing * 2\n",
        "t: text = \"open\n",
        "nope = 1\n",
        "9x: int = 0\n",
        "k: number = 0\n",
        "flag: bool = 5\n",
        "if (True:\n",
        // The body of a header that failed is read without an indent
        // error, and its else pairs with it.
        "    pass\n",
        "else:\n",
        "    pass\n",
        "while True limit 5:\n",
        "    pass\n",
        "if not 3:\n",
        "    pass\n",
        "if n == 1 n:\n",
        "    pass\n",
        "for _ in range(2)\n",
        "var q: int = 0\n",
        "loop(2)\n",
        "press I\n",
        "if True && False:\n",
        "    break\n",
        "continue\n",
        "wait = 1\n",
        "chta(\"hi\")\n",
        "def f():\n",
        "if True:\n",
        "pass\n",
        "for i in range(3):\n",
        "    i = 2\n",
        "  pass\n",
        "if True:\n",
        "\tpass\n",
    );
    assert_eq!(
        spans(source),
        [
            (1, "pres"),
            (2, "soon"),
            (3, "+"),
            (4, "missing"),
            (5, "\"open"),
            (6, "nope"),
            (7, "9x"),
            (8, "number"),
            (9, "5"),
            (10, "("),
            (14, "limit 5"),
            (16, "not"),
            (18, "n"),
            (20, "for"),
            (21, "var"),
            (22, "loop"),
            (23, "press"),
            (24, "&"),
            (25, "break"),
            (26, "continue"),
            (27, "wait"),
            (28, "chta"),
            (29, "def"),
            (30, "if"),
            (33, "i"),
            (34, "  "),
            (35, "if"),
            (36, "\t"),
        ]
    );
}

#[test]
fn spans_count_bytes_of_the_line_as_given_with_a_bom() {
    let errors = Program::diagnostics("\u{feff}pres(\"I\")\r\nwait(x)\r\n", Path::new("."));
    assert_eq!(errors[0].span, Some(3..7));
    assert_eq!(errors[1].span, Some(5..6));
    assert_eq!(
        errors[0].to_string(),
        "script line 1: unknown command 'pres'"
    );
}

/// Each error as (line, message).
fn errors(source: &str) -> Vec<(Option<usize>, String)> {
    Program::diagnostics(source, Path::new("."))
        .into_iter()
        .map(|error| (error.line, error.message))
        .collect()
}

#[test]
fn a_failed_header_keeps_its_body_without_errors_of_its_own() {
    // Nested headers in the body of a failed one.
    assert_eq!(
        errors("if nope:\n    if True:\n        if True:\n            pass\nreport(\"x\")\n"),
        [(Some(1), "unknown variable or client field 'nope'".into())]
    );
    assert_eq!(
        errors("if nope:\n    if True:\n        pass\nreport(\"x\")\n"),
        [(Some(1), "unknown variable or client field 'nope'".into())]
    );
    // A failed loop still holds its break and its variable.
    assert_eq!(
        errors("while nope, limit=3:\n    break\n"),
        [(Some(1), "unknown variable or client field 'nope'".into())]
    );
    assert_eq!(
        errors("for i in range(nope):\n    if i == 1:\n        continue\n"),
        [(Some(1), "unknown variable or client field 'nope'".into())]
    );
    // A failed if still takes its elif and else.
    assert_eq!(
        errors("if nope:\n    pass\nelif True:\n    pass\nelse:\n    pass\n"),
        [(Some(1), "unknown variable or client field 'nope'".into())]
    );
    // A failed header with no body has one error, not two.
    assert_eq!(
        errors("if nope:\nreport(\"x\")\n"),
        [(Some(1), "unknown variable or client field 'nope'".into())]
    );
}

#[test]
fn every_prefix_of_a_script_is_checked_without_panicking() {
    let scripts = [
        "if nope:\n    if True:\n        if True:\n            pass\nreport(\"x\")\n",
        "n: int = 0\nwhile n < 3, limit=5:\n    n += 1\n    if n == 2:\n        continue\n    elif n == 9:\n        break\n    else:\n        wait(1)\nfor i in range(2):\n    press(\"I\")\n",
        "for _ in range(2):\n    report(\"a\")\n    else:\n        pass\n\tif True:\n  pass\n",
        "if True:\n    if (False:\n        for x in rang(2):\n            while x, limit=:\n                pass\n        else\n    elif:\n",
    ];
    for script in scripts {
        for end in (0..=script.len()).filter(|end| script.is_char_boundary(*end)) {
            let _ = Program::diagnostics(&script[..end], Path::new("."));
        }
    }
}

#[test]
fn misplaced_else_needs_an_if_and_quotes_escape_both_ways() {
    assert_eq!(
        errors("for _ in range(2):\n    report(\"a\")\n    else:\n        pass\n"),
        [(Some(3), "this needs an 'if' at the same indentation".into())]
    );
    assert_eq!(
        errors(
            "if True:\n    if True:\n        pass\n    else:\n        pass\n    else:\n        pass\n"
        ),
        [(Some(6), "else requires an open if without an else".into())]
    );
    assert_eq!(
        errors("t: text = 'it\\'s'\nu: text = \"say \\\"hi\\\"\"\nv: text = \"it\\'s\"\n"),
        Vec::new()
    );
    assert_eq!(
        errors("press(\"I\") extra\n"),
        [(Some(1), "unexpected text after the call".into())]
    );
}

#[test]
fn breakpoints_take_every_statement_line_but_not_pass_comments_or_blanks() {
    let source = "# a comment\n\nn: int = 0\nif n == 0:\n    pass\nelif n == 1:\n    n += 1\nelse:\n    pass\nfor i in range(2):\n    if i == 1:\n        break\n    continue\nwhile n < 2, limit=3:\n    n += 1\npress(\"I\")\n";
    let program = Program::parse(source, Path::new(".")).unwrap();
    assert_eq!(
        program.statement_lines().into_iter().collect::<Vec<_>>(),
        [3, 4, 6, 7, 8, 10, 11, 12, 13, 14, 15, 16]
    );
}

/// Each error as (line, the text its span marks, message).
fn marked(source: &str) -> Vec<(usize, String, String)> {
    Program::diagnostics(source, Path::new("."))
        .into_iter()
        .map(|error| {
            let line = error.line.unwrap();
            let text = source.lines().nth(line - 1).unwrap();
            let span = error.span.clone().map_or_else(String::new, |span| {
                text.get(span).unwrap_or_default().to_owned()
            });
            (line, span, error.message)
        })
        .collect()
}

fn one(line: usize, span: &str, message: &str) -> Vec<(usize, String, String)> {
    vec![(line, span.to_owned(), message.to_owned())]
}

#[test]
fn calls_are_checked_against_their_function() {
    let def = "def heal(threshold: int, loud: bool):\n    pass\n";
    assert_eq!(
        marked(&format!("{def}heal()\n")),
        one(3, "()", "heal takes 2 arguments, given 0")
    );
    assert_eq!(
        marked(&format!("{def}heal(1, True, 3)\n")),
        one(3, "1, True, 3", "heal takes 2 arguments, given 3")
    );
    assert_eq!(
        marked(&format!("{def}heal(1, 2)\n")),
        one(3, "2", "expected bool, found int")
    );
    assert_eq!(
        marked(&format!("{def}heal(nope, True)\n")),
        one(3, "nope", "unknown variable or client field 'nope'")
    );
    assert_eq!(
        marked(&format!("{def}heal(1, True) extra\n")),
        one(3, "extra", "unexpected text after the call")
    );
    assert_eq!(
        marked(&format!("{def}heal(1, )\n")),
        one(3, ")", "expected an argument")
    );
    assert_eq!(
        marked("heel(1)\n"),
        one(1, "heel", "unknown command 'heel'")
    );
    // A call reads text arguments with commas and parentheses inside.
    assert_eq!(
        marked("def say(t: text):\n    pass\nsay(\"a, (b\")\n"),
        Vec::new()
    );
}

#[test]
fn definitions_are_checked_once_each() {
    assert_eq!(
        marked("def f(a: int, a: int):\n    pass\n"),
        one(1, "a", "parameter 'a' is given twice")
    );
    assert_eq!(
        marked("def f(a: number):\n    pass\n"),
        one(1, "number", "expected type int, bool or text")
    );
    // A call to a function whose header failed is accepted unchecked,
    // before or after it, so the header has the only error.
    assert_eq!(
        marked("f(1, 2)\ndef f(a: number):\n    pass\nf(1)\n"),
        one(2, "number", "expected type int, bool or text")
    );
    assert_eq!(
        marked("def f(a: int, a: int):\n    pass\nf(1, 2)\n"),
        one(1, "a", "parameter 'a' is given twice")
    );
    // Without parentheses, a function name is told how to call it.
    assert_eq!(
        marked("def f():\n    pass\nf\n"),
        one(3, "f", "call f with parentheses, such as f(...)")
    );
    assert_eq!(
        marked("def f(a: number):\n    pass\nf\n"),
        [
            (
                1,
                "number".to_owned(),
                "expected type int, bool or text".to_owned()
            ),
            (
                3,
                "f".to_owned(),
                "call f with parentheses, such as f(...)".to_owned()
            ),
        ]
    );
    // A def ends every top-level block open before it.
    assert_eq!(
        errors("if True:\n    wait(1)\ndef f():\n    pass\nelse:\n    wait(2)\n"),
        [(Some(5), "else requires an open if without an else".into())]
    );
    // A duplicate or malformed header skips its body.
    assert_eq!(
        marked("def f():\n    pass\ndef f():\n    nope = 1\n"),
        one(3, "f", "function 'f' is already defined")
    );
    assert_eq!(
        marked("def f(:\n    nope = 1\n"),
        one(1, "(:", "expected ')' to close the parameters")
    );
    assert_eq!(
        marked("def press():\n    pass\n"),
        one(1, "press", "'press' is reserved and can't name a function")
    );
    assert_eq!(
        marked("def f() -> int:\n    pass\n"),
        one(1, "-> int:", "return values are not available yet")
    );
    // A def that isn't at column 0 is one error, with nothing for its body.
    assert_eq!(
        marked("if True:\n    def g():\n        nope = 1\n    pass\n"),
        one(
            2,
            "def",
            "def is allowed only at the start of a line, outside any block"
        )
    );
    assert_eq!(
        marked("  def g():\n      nope = 1\nwait(1)\n"),
        one(
            1,
            "def",
            "def is allowed only at the start of a line, outside any block"
        )
    );
    assert_eq!(
        marked("def f():\n# only a comment\nwait(1)\n"),
        one(
            1,
            "def",
            "expected an indented block; use pass for an empty one"
        )
    );
}

#[test]
fn names_are_checked_across_the_whole_program() {
    assert_eq!(
        marked("x: int = 0\ndef x():\n    pass\n"),
        one(1, "x", "'x' is a function and can't be a variable")
    );
    assert_eq!(
        marked("g: int = 0\ndef f():\n    g: int = 1\n"),
        one(
            3,
            "g",
            "'g' is a global variable; a function's variable can't reuse its name"
        )
    );
    // A global declared after the function, too.
    assert_eq!(
        marked("def f():\n    x: int = 1\nx: int = 2\n"),
        one(
            2,
            "x",
            "'x' is a global variable; a function's variable can't reuse its name"
        )
    );
    assert_eq!(
        marked("n: int = 0\ndef f(n: int):\n    pass\n"),
        one(
            2,
            "n",
            "'n' is a global variable; a function's variable can't reuse its name"
        )
    );
    assert_eq!(
        marked("def f(n: int):\n    n: int = 1\n"),
        one(2, "n", "variable 'n' is reserved or already declared")
    );
    // Locals stay in their function.
    assert_eq!(
        marked("def f():\n    x: int = 1\nf()\ny: int = x\n"),
        one(4, "x", "unknown variable or client field 'x'")
    );
    assert_eq!(
        marked("def f():\n    x: int = 1\ndef g():\n    x = 2\n"),
        one(
            4,
            "x",
            "'x' must be declared with a type first, such as 'x: int = 0'"
        )
    );
    // Two functions may each have a local of the same name.
    assert_eq!(
        marked("def f():\n    x: int = 1\ndef g():\n    x: int = 2\n"),
        Vec::new()
    );
    assert_eq!(
        marked("def f():\n    if True:\n        x: int = 1\n"),
        one(
            3,
            "x",
            "declare variables at the top level of the script or of a function, then assign them inside blocks"
        )
    );
}

#[test]
fn return_break_and_continue_stay_inside_their_function() {
    assert_eq!(
        marked("return\n"),
        one(1, "return", "'return' outside a function")
    );
    assert_eq!(
        marked("def f():\n    return 1\n"),
        one(
            2,
            "1",
            "return values are not available yet; use return alone"
        )
    );
    assert_eq!(
        marked("for i in range(2):\n    f()\ndef f():\n    break\n"),
        one(4, "break", "'break' outside a loop")
    );
    assert_eq!(
        marked("def f():\n    for i in range(2):\n        continue\n    return\n"),
        Vec::new()
    );
}

#[test]
fn functions_have_limits_and_their_actions_are_checked_uncalled() {
    let mut many = String::new();
    for k in 0..33 {
        write!(many, "def f{k}():\n    pass\n").unwrap();
    }
    assert_eq!(
        marked(&many),
        one(65, "f32", "at most 32 functions can be defined")
    );
    assert_eq!(
        marked(
            "def f(a: int, b: int, c: int, d: int, e: int, f2: int, g: int, h: int, i: int):\n    pass\n"
        ),
        one(1, "i: int", "a function takes at most 8 parameters")
    );
    let mut locals = "def f():\n".to_owned();
    for k in 0..33 {
        writeln!(locals, "    v{k}: int = 0").unwrap();
    }
    assert_eq!(
        marked(&locals),
        one(
            34,
            "v32",
            "a function has at most 32 variables, parameters included"
        )
    );
    // Nesting counts within the body.
    let mut deep = "def f():\n".to_owned();
    for level in 0..16 {
        writeln!(deep, "{}if True:", "    ".repeat(level + 1)).unwrap();
    }
    writeln!(deep, "{}pass", "    ".repeat(17)).unwrap();
    assert!(marked(&deep).is_empty(), "{:?}", marked(&deep));
    // An action inside a function is checked even if nothing calls it.
    assert_eq!(
        marked("def f():\n    press(\"Nope\")\n"),
        one(2, "\"Nope\"", "unknown key")
    );
    // A script with a function is structured.
    let program = Program::parse("def f():\n    press(\"I\")\nf()\n", Path::new(".")).unwrap();
    assert!(program.code.is_some());
    assert_eq!(
        program.statement_lines().into_iter().collect::<Vec<_>>(),
        [1, 2, 3]
    );
}

#[test]
fn loops_in_sequence_share_their_variable_slot() {
    let source = "for i in range(1):\n    wait(1)\n".repeat(40);
    let program = Program::parse(&source, Path::new(".")).unwrap();
    assert_eq!(program.code.unwrap().variable_count(), 1);
}

#[test]
fn lines_outside_the_grammar_are_errors_on_their_line() {
    for (source, line, message) in [
        (
            "if True\n    pass\n",
            1,
            "expected ':' at the end of the line",
        ),
        (
            "if True:\n    pass\nelse\n    pass\n",
            3,
            "expected ':' at the end of the line",
        ),
        (
            "while True, 5:\n    pass\n",
            1,
            "expected 'while <bool expression>:' or 'while <bool expression>, limit=<integer literal>:'",
        ),
        (
            "if !False:\n    pass\n",
            1,
            "unexpected symbol in expression",
        ),
        (
            "press A\n",
            1,
            "call press with parentheses, such as press(...)",
        ),
    ] {
        let errors = Program::diagnostics(source, Path::new("."));
        assert_eq!(errors[0].line, Some(line), "{source}");
        assert_eq!(errors[0].message, message, "{source}");
        assert!(errors[0].span.is_some(), "{source}");
    }
}

#[test]
fn declarations_conditions_and_blocks_have_source_diagnostics() {
    let errors = Program::diagnostics(
        "n: int = 0\nn = True\nif n == 0:\n    scoped: bool = False\n    report(\"allowed\")\n",
        Path::new("."),
    );
    assert_eq!(
        errors.iter().map(|error| error.line).collect::<Vec<_>>(),
        [Some(2), Some(4)]
    );
    assert!(errors[0].message.contains("expected int"));
    assert!(errors[1].message.contains("top level"));
    assert_eq!(
        Program::parse("while True, limit=0:\n    pass\n", Path::new("."))
            .unwrap_err()
            .line,
        Some(1)
    );
}

#[test]
fn any_gm_line_a_user_could_type_parses_on_any_session() {
    // Nothing is checked against the session: the server decides what a
    // `#` line does, as it does for a typed one (6.584).
    for source in [
        "gm(\"show zone_status\")\n",
        "gm(\"set invulnerable on\")\n",
        "if False:\n    gm(\"stun 8000\")\nelse:\n    report(\"safe\")\n",
        "chat(\"say #time\")\n",
    ] {
        assert!(Program::parse(source, Path::new(".")).is_ok(), "{source}");
    }
}

#[test]
fn quoted_hashes_only_change_comment_handling_in_expressions() {
    let source = r#"name: text = "example # one" # comment
report("example") # trailing"#;
    let program = Program::parse(source, Path::new(".")).unwrap();
    assert_eq!(program.statement_count(), 2);
    assert_eq!(
        program.instructions()[0].step(),
        &Step::Report("example".into())
    );
}

#[test]
fn follow_append_keeps_linear_bom_support_and_rejects_structured_batches() {
    let base = Path::new(".");
    let instructions = Program::parse_append("\u{feff}report(\"if\") # comment\n", base).unwrap();
    assert_eq!(instructions[0].step(), &Step::Report("if".into()));
    for statement in [
        "\u{feff}\u{feff}n: int = 0\nquit()\n",
        "n = 1\n",
        "n += 1\n",
        "if True:\n",
        "for _ in range(2):\n",
        "pass\n",
        "    wait(1)\n",
    ] {
        assert!(
            matches!(
                Program::parse_append(statement, base),
                Err(AppendError::Structured(Some(1)))
            ),
            "{statement}"
        );
    }
    // A command without its call is an error in the batch, not a statement.
    assert!(matches!(
        Program::parse_append("press A\n", base),
        Err(AppendError::Invalid(error)) if error.message.starts_with("call press")
    ));
}

#[test]
fn large_documents_are_rejected_even_if_they_only_contain_comments() {
    let error = Program::parse(
        &format!("#{}", "x".repeat(MAX_SOURCE_BYTES)),
        Path::new("."),
    )
    .unwrap_err();
    assert_eq!(error.line, None);
    assert!(error.message.contains("source limit"));
}

#[test]
fn packs_and_bag_cells_are_numbered_from_one() {
    use crate::ClickTarget;
    let click = |source: &str| {
        Program::parse(source, Path::new("."))
            .map(|program| program.instructions()[0].step().clone())
            .map_err(|error| error.message)
    };
    assert_eq!(
        click("click(\"pack\", 1)\n"),
        Ok(Step::Click(ClickTarget::Slot(22)))
    );
    assert_eq!(
        click("right_click(\"pack\", 8)\n"),
        Ok(Step::RightClick(ClickTarget::Slot(29)))
    );
    assert_eq!(
        click("click(\"bag\", 1, 5)\n"),
        Ok(Step::Click(ClickTarget::Slot(255)))
    );
    assert_eq!(
        click("click(\"bag\", 8, 10)\n"),
        Ok(Step::Click(ClickTarget::Slot(330)))
    );
    for (bad, message) in [
        ("click(\"pack\", 0)\n", "a pack number runs from 1 to 8"),
        ("click(\"pack\", 9)\n", "a pack number runs from 1 to 8"),
        (
            "click(\"bag\", 1, 0)\n",
            "a bag cell number runs from 1 to 10",
        ),
        (
            "click(\"bag\", 1, 11)\n",
            "a bag cell number runs from 1 to 10",
        ),
    ] {
        assert_eq!(click(bad), Err(message.into()), "{bad}");
    }
}

#[test]
fn action_expressions_are_whole_numbers_and_their_errors_point_at_them() {
    let source = concat!(
        "word: text = \"I\"\n",
        "press(word)\n",
        "report(word)\n",
        "screenshot(1 + 1)\n",
        "click(\"bag\", 1, missing + 1)\n",
        "click(\"bag\", 1, is_bag(1))\n",
    );
    assert_eq!(
        spans(source),
        [
            (2, "word"),
            (3, "word"),
            (4, "1 + 1"),
            (5, "missing"),
            (6, "is_bag(1)"),
        ]
    );
    let program = Program::parse(
        "for i in range(2):\n    click(\"bag\", 2, i + 1)\nwait(1)\n",
        Path::new("."),
    )
    .unwrap();
    assert_eq!(program.action_count(), 2);
    // An expression makes a structured program, which a followed script
    // can't take.
    assert!(matches!(
        Program::parse_append("click(\"slot\", 250 + 5)\n", Path::new(".")),
        Err(AppendError::Structured(_))
    ));
    // Readings take a pack, and an item reading a cell too.
    for bad in [
        "b: bool = is_bag(1, 2)\n",
        "n: int = item_count()\n",
        "n: int = item_count(1, 2, 3)\n",
        "t: text = item_name(\"1\")\n",
        "is_bag: int = 0\n",
    ] {
        assert_eq!(Program::diagnostics(bad, Path::new(".")).len(), 1, "{bad}");
    }
}
