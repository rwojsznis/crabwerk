//! Ruby from a parsed template: the gem's `DoInserter`, `EndInserter` and
//! `Controls` filters, which complete the code with `do` and `end`.
//!
//! Each piece of code goes on its own template line, at its own column when
//! nothing on that line is in the way, so Prism reports a reference on the
//! line where the template has it. An inserted `end` goes in front of the
//! next code, where it closes the same block as at the end of the previous
//! code: only whitespace lies between the two.

use std::sync::LazyLock;

use regex::Regex;

use super::parser::{Node, NodeId, Position, Snippet, Tree};

/// `DoInserter::BLOCK_REGEX`: code that needs no `do` before its block.
static TAKES_A_BLOCK: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"\A(?:if|unless|else|elsif|when|in|begin|rescue|ensure|case)\b|\bdo\s*(?:\|[^|]*\|\s*)?\z",
    )
    .unwrap()
});

/// `EndInserter::IF_RE`: a `-` line that a later `end` must close. `$` is
/// Ruby's, which matches at the end of every line.
static OPENS_A_BLOCK: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?m)\A(?:if|begin|unless|else|elsif|when|in|rescue|ensure)\b|\bdo\s*(?:\|[^|]*\|)?\s*$",
    )
    .unwrap()
});

/// `EndInserter::ELSE_RE`: a `-` line that goes on with the open block.
static CONTINUES_A_BLOCK: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\A(?:else|elsif|when|in|rescue|ensure)\b").unwrap()
});

/// `Controls::IF_RE`: an `=` line whose block the generated code closes.
static CAPTURES_A_BLOCK: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?m)\A(?:if|unless)\b|\bdo\s*(?:\|[^|]*\|)?\s*$").unwrap()
});

/// Where each piece of code on a Ruby line came from in the template.
pub(super) struct SourceMap {
    lines: Vec<Vec<Segment>>,
}

struct Segment {
    ruby_col: usize,
    template_col: usize,
    length: usize,
}

impl SourceMap {
    /// The template column of a byte of the Ruby, by its line counted from 1
    /// and its column counted from 0. The line is the same in both.
    pub fn template_column(&self, row: usize, col: usize) -> Option<usize> {
        self.lines
            .get(row.checked_sub(1)?)?
            .iter()
            .find(|segment| {
                (segment.ruby_col..segment.ruby_col + segment.length)
                    .contains(&col)
            })
            .map(|segment| segment.template_col + (col - segment.ruby_col))
    }
}

pub(super) fn generate(tree: &Tree) -> (String, SourceMap) {
    let mut generator = Generator {
        tree,
        // One line more than the template, for the blocks open at its end.
        lines: vec![String::new(); tree.line_count + 1],
        segments: (0..=tree.line_count).map(|_| vec![]).collect(),
        line: 0,
        pending_ends: 0,
    };
    // Rails compiles a template into a method, so a template may `yield`;
    // at the top level, Prism reports that as an error.
    generator.lines[0].push_str("def template");
    generator.node(tree.root);
    generator.pending_ends += 1;
    generator.finish()
}

struct Generator<'t> {
    tree: &'t Tree,
    lines: Vec<String>,
    segments: Vec<Vec<Segment>>,
    /// The line that the last code went on.
    line: usize,
    /// `end`s that go in front of the next code.
    pending_ends: usize,
}

impl Generator<'_> {
    fn node(&mut self, id: NodeId) {
        let tree = self.tree;
        match &tree.nodes[id] {
            Node::Control { code, body } => {
                self.code(&self.with_do(code, *body));
                self.node(*body);
            }
            Node::Output { code, body } => {
                let code = self.with_do(code, *body);
                self.code(&code);
                self.node(*body);
                if CAPTURES_A_BLOCK.is_match(&code.text) {
                    self.pending_ends += 1;
                }
            }
            Node::Expr(code) | Node::Ruby(code) => self.code(code),
            Node::Block(children) | Node::Markup(children) => {
                self.children(children);
            }
        }
    }

    /// `EndInserter#on_multi`: a `-` line that opens a block is closed before
    /// the next sibling, unless that sibling is an `else`, a `when` or the
    /// like.
    fn children(&mut self, children: &[NodeId]) {
        let tree = self.tree;
        let mut open = false;
        for &child in children {
            if let Node::Control { code, body } = &tree.nodes[child] {
                let code = self.with_do(code, *body);
                if open && !CONTINUES_A_BLOCK.is_match(&code.text) {
                    self.pending_ends += 1;
                }
                open = OPENS_A_BLOCK.is_match(&code.text);
            } else if open {
                self.pending_ends += 1;
                open = false;
            }
            self.node(child);
        }
        if open {
            self.pending_ends += 1;
        }
    }

    /// `DoInserter`: code with nested lines takes them as a block.
    fn with_do(&self, code: &Snippet, body: NodeId) -> Snippet {
        let mut code = code.clone();
        if !TAKES_A_BLOCK.is_match(&code.text) && !self.is_empty(body) {
            code.push_added(" do");
        }
        code
    }

    /// Temple's `empty_exp?`: a block with no line that writes or runs
    /// anything, such as one that holds only Slim comments.
    fn is_empty(&self, id: NodeId) -> bool {
        match &self.tree.nodes[id] {
            Node::Block(children) => {
                children.iter().all(|&child| self.is_empty(child))
            }
            _ => false,
        }
    }

    fn code(&mut self, code: &Snippet) {
        let mut first = true;
        for (origin, text) in code.pieces() {
            match origin {
                Some(origin) => {
                    if first {
                        self.start_statement(origin.line);
                        first = false;
                    }
                    self.place(origin, text);
                }
                // The line breaks are there already, one per template line.
                None => self.lines[self.line].push_str(&text.replace('\n', "")),
            }
        }
    }

    fn start_statement(&mut self, line: usize) {
        self.line = line;
        for _ in 0..std::mem::take(&mut self.pending_ends) {
            self.separate();
            self.lines[line].push_str("end");
        }
        self.separate();
    }

    fn separate(&mut self) {
        let ruby = &mut self.lines[self.line];
        if !ruby.trim().is_empty() {
            ruby.push(';');
        }
    }

    fn place(&mut self, origin: Position, text: &str) {
        self.line = origin.line;
        let ruby = &mut self.lines[origin.line];
        if ruby.len() < origin.col {
            ruby.push_str(&" ".repeat(origin.col - ruby.len()));
        }
        self.segments[origin.line].push(Segment {
            ruby_col: ruby.len(),
            template_col: origin.col,
            length: text.len(),
        });
        ruby.push_str(text);
    }

    fn finish(mut self) -> (String, SourceMap) {
        let last = self.lines.len() - 1;
        self.start_statement(last);
        (
            self.lines.join("\n"),
            SourceMap {
                lines: self.segments,
            },
        )
    }
}
