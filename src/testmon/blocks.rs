//! Block fingerprints of a Python file, as pytest-testmon makes them.
//!
//! A file splits into blocks: one per function body (nested ones apart) and the module block,
//! which is everything else (imports, constants, class bodies, `def` lines, decorators).
//! A block's checksum hashes its tokens without comments, blank lines or layout, so moving
//! code or editing a comment changes nothing. A test depends on the blocks it ran; it is
//! affected when one of them is gone from the file.

use ruff_python_ast::Stmt;
use ruff_python_ast::statement_visitor::{StatementVisitor, walk_stmt};
use ruff_python_ast::token::TokenKind;
use ruff_python_parser::parse_module;
use ruff_text_size::{Ranged, TextSize};
use std::collections::HashMap;

/// The blocks of one file: their checksums and how code objects map to them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileBlocks {
    /// Checksum per block; index 0 is the module block.
    pub checksums: Vec<u32>,
    /// First line of each function (its first decorator, as `co_firstlineno`) -> block.
    header_lines: HashMap<usize, usize>,
    /// `(first body line, last body line, block)` per function, outer before inner.
    bodies: Vec<(usize, usize, usize)>,
}

impl FileBlocks {
    /// Blocks of `source`; `None` when it does not parse (every dependent test is affected).
    pub fn parse(source: &str) -> Option<Self> {
        let parsed = parse_module(source).ok()?;
        let lines = LineStarts::new(source);
        let mut finder = FunctionFinder::default();
        finder.visit_body(&parsed.syntax().body);
        let functions = finder.functions;

        let mut hashers: Vec<blake3::Hasher> = Vec::with_capacity(functions.len() + 1);
        hashers.push(blake3::Hasher::new());
        let mut seen: HashMap<&str, usize> = HashMap::new();
        for f in &functions {
            let mut h = blake3::Hasher::new();
            // The qualified name (and its repeat count) keeps equal bodies apart.
            let n = seen.entry(f.qualname.as_str()).or_insert(0);
            h.update(format!("{}#{}\0", f.qualname, n).as_bytes());
            *n += 1;
            hashers.push(h);
        }

        // Walk tokens; each goes to the innermost function body around it.
        let mut stack: Vec<usize> = Vec::new();
        let mut next_fn = 0usize;
        for token in parsed.tokens().iter() {
            let kind = token.kind();
            if kind.is_trivia() || kind == TokenKind::EndOfFile {
                continue;
            }
            let start = token.start();
            while let Some(&top) = stack.last() {
                if start >= functions[top].body_end {
                    stack.pop();
                } else {
                    break;
                }
            }
            while next_fn < functions.len() && functions[next_fn].body_start <= start {
                let owner = stack.last().map_or(0, |&i| i + 1);
                hashers[owner].update(b"\x01body\0");
                stack.push(next_fn);
                next_fn += 1;
            }
            let owner = stack.last().map_or(0, |&i| i + 1);
            let h = &mut hashers[owner];
            h.update(&[kind as u8]);
            if !matches!(
                kind,
                TokenKind::Newline | TokenKind::Indent | TokenKind::Dedent
            ) {
                h.update(source[token.range()].as_bytes());
            }
            h.update(b"\0");
        }

        let checksums = hashers
            .into_iter()
            .map(|h| {
                let bytes = h.finalize();
                u32::from_le_bytes(bytes.as_bytes()[..4].try_into().unwrap())
            })
            .collect();
        let mut header_lines = HashMap::new();
        let mut bodies = Vec::with_capacity(functions.len());
        for (idx, f) in functions.iter().enumerate() {
            header_lines.insert(lines.line_of(f.header_start), idx + 1);
            bodies.push((
                lines.line_of(f.body_start),
                lines.line_of(f.body_end.checked_sub(1.into()).unwrap_or(f.body_end)),
                idx + 1,
            ));
        }
        Some(Self {
            checksums,
            header_lines,
            bodies,
        })
    }

    /// The block a code object starting at `line` (`co_firstlineno`) belongs to: the function
    /// starting there, else the innermost function body around it (a lambda, comprehension or
    /// class body), else the module block.
    pub fn block_of_code(&self, line: usize) -> usize {
        if let Some(&b) = self.header_lines.get(&line) {
            return b;
        }
        let mut found = 0;
        for &(start, end, b) in &self.bodies {
            // Outer bodies come first, so the last match is the innermost.
            if start <= line && line <= end {
                found = b;
            }
        }
        found
    }

    /// Checksums of the blocks of these code objects, plus the module block, sorted.
    pub fn fingerprint(&self, code_lines: &[usize]) -> Vec<u32> {
        let mut blocks: Vec<usize> = code_lines.iter().map(|&l| self.block_of_code(l)).collect();
        blocks.push(0);
        let mut out: Vec<u32> = blocks.into_iter().map(|b| self.checksums[b]).collect();
        out.sort_unstable();
        out.dedup();
        out
    }

    /// Whether every block of a fingerprint is still in this file.
    pub fn matches(&self, fingerprint: &[u32]) -> bool {
        fingerprint.iter().all(|c| self.checksums.contains(c))
    }
}

struct FunctionSpan {
    qualname: String,
    header_start: TextSize,
    body_start: TextSize,
    body_end: TextSize,
}

/// Every function in source order, with its qualified name (`Class.method`, `outer.inner`).
#[derive(Default)]
struct FunctionFinder {
    scope: Vec<String>,
    functions: Vec<FunctionSpan>,
}

impl<'a> StatementVisitor<'a> for FunctionFinder {
    fn visit_stmt(&mut self, stmt: &'a Stmt) {
        match stmt {
            Stmt::FunctionDef(f) => {
                if let (Some(first), Some(last)) = (f.body.first(), f.body.last()) {
                    let header_start = f
                        .decorator_list
                        .first()
                        .map_or(f.start(), |d| d.start().min(f.start()));
                    self.scope.push(f.name.to_string());
                    self.functions.push(FunctionSpan {
                        qualname: self.scope.join("."),
                        header_start,
                        body_start: first.start(),
                        body_end: last.end(),
                    });
                    walk_stmt(self, stmt);
                    self.scope.pop();
                }
            }
            Stmt::ClassDef(c) => {
                self.scope.push(c.name.to_string());
                walk_stmt(self, stmt);
                self.scope.pop();
            }
            _ => walk_stmt(self, stmt),
        }
    }
}

struct LineStarts(Vec<usize>);

impl LineStarts {
    fn new(source: &str) -> Self {
        let mut starts = vec![0];
        starts.extend(
            source
                .bytes()
                .enumerate()
                .filter(|(_, b)| *b == b'\n')
                .map(|(i, _)| i + 1),
        );
        Self(starts)
    }

    fn line_of(&self, offset: TextSize) -> usize {
        let offset = offset.to_usize();
        match self.0.binary_search(&offset) {
            Ok(idx) => idx + 1,
            Err(idx) => idx.max(1),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SRC: &str = r#"import os

X = 1


def add(a, b):
    # a comment
    return a + b


@decorator
def sub(a, b):
    def inner():
        return a
    return a - b + inner()


class Calc:
    factor = 2

    def mul(self, a):
        return a * self.factor
"#;

    fn blocks(src: &str) -> FileBlocks {
        FileBlocks::parse(src).expect("parses")
    }

    #[test]
    fn maps_code_objects_to_function_blocks() {
        let b = blocks(SRC);
        assert_eq!(b.checksums.len(), 5); // module, add, sub, sub.inner, Calc.mul
        assert_eq!(b.block_of_code(1), 0); // module code object
        assert_eq!(b.block_of_code(6), 1); // add
        assert_eq!(b.block_of_code(11), 2); // sub: `co_firstlineno` is the decorator line
        assert_eq!(b.block_of_code(13), 3); // sub.inner
        assert_eq!(b.block_of_code(18), 0); // class body
        assert_eq!(b.block_of_code(21), 4); // Calc.mul
        assert_eq!(b.fingerprint(&[6, 6]).len(), 2); // add + module
    }

    #[test]
    fn checksums_ignore_comments_layout_and_line_shifts() {
        let base = blocks(SRC);
        let moved = blocks(&SRC.replace("# a comment", "# another\n\n    # comment"));
        assert_eq!(base.checksums, moved.checksums);
        let fp = base.fingerprint(&[6]);
        assert!(moved.matches(&fp));
    }

    #[test]
    fn function_body_change_affects_only_that_block() {
        let base = blocks(SRC);
        let changed = blocks(&SRC.replace("return a + b", "return a + b + 0"));
        assert_ne!(base.checksums[1], changed.checksums[1]);
        assert_eq!(base.checksums[0], changed.checksums[0]);
        assert_eq!(base.checksums[2..], changed.checksums[2..]);
        assert!(!changed.matches(&base.fingerprint(&[6])));
        assert!(changed.matches(&base.fingerprint(&[21])));
    }

    #[test]
    fn nested_body_change_spares_the_outer_function() {
        let base = blocks(SRC);
        let changed = blocks(&SRC.replace("        return a\n", "        return b\n"));
        assert_eq!(base.checksums[2], changed.checksums[2]);
        assert_ne!(base.checksums[3], changed.checksums[3]);
    }

    #[test]
    fn module_level_change_affects_every_fingerprint() {
        let base = blocks(SRC);
        for edit in [
            ("X = 1", "X = 2"),
            ("factor = 2", "factor = 3"),
            ("def add(a, b)", "def add(a, b=0)"),
        ] {
            let changed = blocks(&SRC.replace(edit.0, edit.1));
            assert!(!changed.matches(&base.fingerprint(&[21])), "{edit:?}");
        }
    }

    #[test]
    fn equal_bodies_get_distinct_checksums() {
        let b = blocks("def a():\n    return 1\n\ndef b():\n    return 1\n");
        assert_ne!(b.checksums[1], b.checksums[2]);
    }

    #[test]
    fn syntax_error_has_no_blocks() {
        assert!(FileBlocks::parse("def broken(:\n").is_none());
    }
}
