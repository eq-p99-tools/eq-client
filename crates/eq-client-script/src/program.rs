//! Validated script source and the source location of each executable step.

use std::{fmt, ops::Range, path::Path, sync::Arc};

use super::{
    Step,
    language::{self, Builder, Code},
    parse::{MAX_STEPS, parse_words},
    source::without_bom,
};

/// Maximum UTF-8 source size accepted by the script loader and editor.
pub const MAX_SOURCE_BYTES: usize = 128 * 1024;

/// Which pass compiles a line: the top level, a function's body, or none,
/// under a `def` header that failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Owner {
    Top,
    Function(usize),
    Skipped,
}

/// An executable step and its one-based line in the original source.
#[derive(Clone, Debug, PartialEq)]
pub struct Instruction {
    /// The one-based source line.
    pub line: usize,
    /// The validated action on that line.
    pub step: Step,
}

impl Instruction {
    /// The one-based source line, including preceding comments and blank lines.
    #[must_use]
    pub const fn line(&self) -> usize {
        self.line
    }

    /// The validated action on this source line.
    #[must_use]
    pub const fn step(&self) -> &Step {
        &self.step
    }
}

/// A source location travels with its action rather than a parallel queue.
#[derive(Clone, Debug, PartialEq)]
pub struct QueuedStep {
    /// The action to carry out.
    pub step: Step,
    /// Its one-based source line, when it came from a program.
    pub line: Option<usize>,
}

/// An immutable execution snapshot, independent of subsequent editor changes.
#[derive(Clone, Debug, PartialEq)]
pub struct Program {
    source: Arc<str>,
    instructions: Vec<Instruction>,
    code: Option<Code>,
    statements: usize,
}

/// Why lines appended to a followed script were not taken.
#[derive(Debug)]
pub enum AppendError {
    /// The lines hold a variable or control flow, which a followed script
    /// may not; with the first such line when it is known.
    Structured(Option<usize>),
    /// A line does not parse.
    Invalid(ParseError),
}

impl Program {
    /// Direct control has one validated instruction and no source document.
    pub(crate) fn single(step: Step) -> Self {
        Self {
            source: Arc::default(),
            instructions: vec![Instruction { line: 1, step }],
            code: None,
            statements: 1,
        }
    }

    /// Validates source using the same language as command-line scripts.
    /// Screenshot paths are relative to `base`, normally the source file's folder.
    ///
    /// # Errors
    /// Returns the first malformed line or a source/step limit violation.
    pub fn parse(text: &str, base: &Path) -> Result<Self, ParseError> {
        Self::compile(text, base).map_err(|errors| errors[0].clone())
    }

    /// The program, or every error the parser finds in the source.
    ///
    /// # Errors
    /// Every malformed line in source order, or one source/step limit violation.
    pub fn check(text: &str, base: &Path) -> Result<Self, Vec<ParseError>> {
        Self::compile(text, base)
    }

    /// Check every source line with the executor's parser, without running it.
    #[must_use]
    pub fn diagnostics(text: &str, base: &Path) -> Vec<ParseError> {
        Self::compile(text, base).err().unwrap_or_default()
    }

    /// Parses complete lines appended to a followed script: actions only.
    ///
    /// # Errors
    /// A line with a variable or control flow, or a malformed line.
    pub fn parse_append(text: &str, base: &Path) -> Result<Vec<Instruction>, AppendError> {
        // An incomplete or malformed header can be followed by action lines
        // in another poll. Identify it before ordinary parse errors can skip it.
        if let Some(line) = language::first_structured_line(text) {
            return Err(AppendError::Structured(Some(line)));
        }
        Self::parse(text, base)
            .map_err(AppendError::Invalid)?
            .into_linear_instructions()
            .map_err(|error| AppendError::Structured(error.line))
    }

    #[allow(
        clippy::too_many_lines,
        reason = "one pass over the lines: owners, then each owner's statements"
    )]
    fn compile(text: &str, base: &Path) -> Result<Self, Vec<ParseError>> {
        #[cfg(test)]
        COMPILES.set(COMPILES.get() + 1);
        if text.len() > MAX_SOURCE_BYTES {
            return Err(vec![ParseError::document(format!(
                "script exceeds the {MAX_SOURCE_BYTES}-byte source limit"
            ))]);
        }
        let source = text;
        let text = without_bom(text);
        // Spans count bytes of the line as given, before a leading BOM is dropped.
        let bom = source.len() - text.len();
        let shift = |line: usize, span: Range<usize>| {
            let bom = if line == 1 { bom } else { 0 };
            Some(span.start + bom..span.end + bom)
        };
        let lines = text.lines().collect::<Vec<_>>();
        let mut instructions = Vec::new();
        let mut errors = Vec::new();
        let mut flow = Builder::new();
        let mut statements = 0;
        let error = |line: usize, span: Range<usize>, message: String| ParseError {
            line: Some(line),
            span: shift(line, span),
            message,
        };
        // Every column-0 `def` header is read first, so a call resolves
        // before or after its function. Each line is the top level's, a
        // function's body, or skipped under a header that failed.
        let mut owner = vec![Owner::Top; lines.len()];
        let mut current = Owner::Top;
        for (index, raw) in lines.iter().enumerate() {
            let line = index + 1;
            let code = raw[..language::comment(raw)].trim_end();
            if code.trim().is_empty() {
                owner[index] = current;
                continue;
            }
            statements += 1;
            if statements > MAX_STEPS {
                return Err(vec![ParseError::document(format!(
                    "script has more than {MAX_STEPS} statements"
                ))]);
            }
            if code.starts_with(char::is_whitespace) {
                owner[index] = current;
                continue;
            }
            current = Owner::Top;
            if matches!(language::shape(code), language::Shape::Keyword("def")) {
                current = match flow.declare_function(code, line) {
                    Ok(function) => Owner::Function(function),
                    Err(fault) => {
                        errors.push(error(
                            line,
                            fault.span.unwrap_or(0..code.len()),
                            fault.message,
                        ));
                        Owner::Skipped
                    }
                };
                // The header line belongs to neither pass.
                owner[index] = Owner::Skipped;
                continue;
            }
            owner[index] = Owner::Top;
        }
        let mut compile = |flow: &mut Builder, errors: &mut Vec<ParseError>, owned: Owner| {
            // Lines under a misplaced `def`, deeper than it, are skipped.
            let mut under: Option<usize> = None;
            for (index, raw) in lines.iter().enumerate() {
                if owner[index] != owned {
                    // A column-0 def ends every open top-level block, so an
                    // else after it has no if to join.
                    if owned == Owner::Top
                        && !raw.starts_with(char::is_whitespace)
                        && matches!(
                            language::shape(raw[..language::comment(raw)].trim_end()),
                            language::Shape::Keyword("def")
                        )
                    {
                        flow.close_all();
                    }
                    continue;
                }
                let line = index + 1;
                let code = raw[..language::comment(raw)].trim();
                if code.is_empty() {
                    continue;
                }
                let indent = raw.len() - raw.trim_start().len();
                if let Some(depth) = under {
                    if indent > depth {
                        continue;
                    }
                    under = None;
                }
                let start = language::offset(raw, code);
                if matches!(language::shape(code), language::Shape::Keyword("def")) {
                    under = Some(indent);
                }
                let step = match flow.statement(raw, line) {
                    Ok(None) => continue,
                    Ok(Some(call)) => {
                        let words = call.words.iter().map(String::as_str).collect::<Vec<_>>();
                        match parse_words(call.command, &words) {
                            Ok(step) => step,
                            Err(message) => {
                                // The argument list, or its parentheses when empty.
                                let span = if call.arguments.is_empty() {
                                    call.arguments.start - 1..call.arguments.end + 1
                                } else {
                                    call.arguments
                                };
                                errors.push(error(line, span, message));
                                continue;
                            }
                        }
                    }
                    Err(fault) => {
                        errors.push(error(
                            line,
                            fault.span.unwrap_or(start..start + code.len()),
                            fault.message,
                        ));
                        continue;
                    }
                };
                let step = match step {
                    Step::Screenshot(path) => Step::Screenshot(base.join(path)),
                    step => step,
                };
                flow.action(instructions.len(), line);
                instructions.push(Instruction { line, step });
            }
        };
        compile(&mut flow, &mut errors, Owner::Top);
        // Function bodies compile after the top level, so their ops follow
        // it; one with no body line still opens, and its empty body is an
        // error on its header.
        for function in 0..flow.function_count() {
            let line = flow.function_line(function);
            for fault in flow.begin_function(function) {
                errors.push(error(line, fault.span.unwrap_or(0..3), fault.message));
            }
            compile(&mut flow, &mut errors, Owner::Function(function));
            flow.end_function();
        }
        errors.extend(flow.end_of_source().into_iter().map(|deferred| {
            ParseError {
                line: Some(deferred.line),
                span: deferred
                    .fault
                    .span
                    .and_then(|span| shift(deferred.line, span)),
                message: deferred.fault.message,
            }
        }));
        if !errors.is_empty() {
            errors.sort_by_key(|error| error.line);
            return Err(errors);
        }
        Ok(Self {
            source: Arc::from(text),
            instructions,
            code: flow.finish(),
            statements,
        })
    }

    /// The source that was validated, without an optional UTF-8 byte-order mark.
    #[must_use]
    pub fn source(&self) -> &str {
        &self.source
    }

    /// Authored actions in source order, including actions inside blocks.
    #[must_use]
    pub fn instructions(&self) -> &[Instruction] {
        &self.instructions
    }

    /// The lines a breakpoint can pause on, in order: every action and
    /// statement that runs, and every `else`. Comments, blank lines and
    /// `pass` have none.
    #[must_use]
    pub fn statement_lines(&self) -> std::collections::BTreeSet<usize> {
        self.code.as_ref().map_or_else(
            || self.instructions.iter().map(Instruction::line).collect(),
            |code| code.statement_lines().collect(),
        )
    }

    /// Authored actions, those with expression arguments included.
    #[must_use]
    pub fn action_count(&self) -> usize {
        self.instructions.len() + self.code.as_ref().map_or(0, Code::composed)
    }

    /// Nonempty source statements, including block delimiters.
    #[must_use]
    pub const fn statement_count(&self) -> usize {
        self.statements
    }

    /// Converts a linear program to its action list.
    ///
    /// # Errors
    /// Structured programs need the executor to evaluate their control flow.
    pub fn into_steps(self) -> Result<Vec<Step>, ParseError> {
        Ok(self
            .into_linear_instructions()?
            .into_iter()
            .map(|instruction| instruction.step)
            .collect())
    }

    fn into_linear_instructions(self) -> Result<Vec<Instruction>, ParseError> {
        if self.code.is_some() {
            return Err(ParseError {
                line: language::first_structured_line(&self.source),
                span: None,
                message: "use Program to run scripts with variables or control flow".into(),
            });
        }
        Ok(self.instructions)
    }

    /// The source, its actions and, when it has control flow, the compiled
    /// code a [`language::Run`] executes.
    #[must_use]
    pub fn into_parts(self) -> (Arc<str>, Vec<Instruction>, Option<Code>) {
        (self.source, self.instructions, self.code)
    }
}

#[cfg(test)]
thread_local! {
    /// Compilations on this thread, so tests can show work is not repeated.
    pub(crate) static COMPILES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// A script validation error with a source line where one can be identified.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParseError {
    /// One-based source line; `None` for a limit applying to the entire document.
    pub line: Option<usize>,
    /// Bytes of that line the error is about, where they can be identified.
    /// Presentation only: the line and message carry the verdict.
    pub span: Option<Range<usize>>,
    /// The reason validation failed, without a redundant source-location prefix.
    pub message: String,
}

impl ParseError {
    fn document(message: String) -> Self {
        Self {
            line: None,
            span: None,
            message,
        }
    }
}

impl fmt::Display for ParseError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(line) = self.line {
            write!(formatter, "script line {line}: ")?;
        }
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for ParseError {}

#[cfg(test)]
mod tests;
