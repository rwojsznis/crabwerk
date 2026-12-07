//! A port of `Slim::Parser` (slim 5.2) that keeps the Ruby and the template
//! position of every byte of it, and drops the HTML.
//!
//! The methods follow the gem's, name for name, so that a difference from the
//! gem can be found by reading the two side by side. Where the gem raises a
//! syntax error, this reads on: a template the gem refuses fails the
//! application's own tests, so it has nothing to check.

use std::ops::Range;

/// A line and a byte column of the template, both counted from 0.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Position {
    pub line: usize,
    pub col: usize,
}

/// Text read from the template, with the position of each byte of it.
/// The parser also adds text of its own, such as the line break between two
/// lines of one code line, and that text has no position.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(super) struct Snippet {
    pub text: String,
    /// Sorted by `at`; each run starts where its predecessor's bytes stop
    /// being contiguous in the template.
    runs: Vec<Run>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Run {
    at: usize,
    origin: Option<Position>,
}

impl Snippet {
    fn push(&mut self, origin: Position, text: &str) {
        if text.is_empty() {
            return;
        }
        let at = self.text.len();
        let contiguous = self.runs.last().is_some_and(|run| {
            run.origin.is_some_and(|start| {
                start.line == origin.line
                    && start.col + (at - run.at) == origin.col
            })
        });
        if !contiguous {
            self.runs.push(Run {
                at,
                origin: Some(origin),
            });
        }
        self.text.push_str(text);
    }

    pub fn push_added(&mut self, text: &str) {
        let at = self.text.len();
        if self.runs.last().is_none_or(|run| run.origin.is_some()) {
            self.runs.push(Run { at, origin: None });
        }
        self.text.push_str(text);
    }

    fn slice(&self, range: Range<usize>) -> Snippet {
        let mut slice = Snippet::default();
        for (index, run) in self.runs.iter().enumerate() {
            let end = self
                .runs
                .get(index + 1)
                .map_or(self.text.len(), |next| next.at);
            let start = run.at.max(range.start);
            let stop = end.min(range.end);
            if start >= stop {
                continue;
            }
            let text = &self.text[start..stop];
            match run.origin {
                Some(origin) => slice.push(
                    Position {
                        line: origin.line,
                        col: origin.col + (start - run.at),
                    },
                    text,
                ),
                None => slice.push_added(text),
            }
        }
        slice
    }

    /// The runs, in order: where each starts in the template, and its text.
    pub fn pieces(&self) -> impl Iterator<Item = (Option<Position>, &str)> {
        self.runs.iter().enumerate().map(|(index, run)| {
            let end = self
                .runs
                .get(index + 1)
                .map_or(self.text.len(), |next| next.at);
            (run.origin, &self.text[run.at..end])
        })
    }
}

pub(super) type NodeId = usize;

/// The expressions of the gem's parser that hold Ruby, or that the filters
/// which complete the Ruby look at.
#[derive(Debug)]
pub(super) enum Node {
    /// A `-` line: code that runs, and whose nested lines may form its block.
    Control { code: Snippet, body: NodeId },
    /// An `=` line, also after a tag: code whose value is written out, and
    /// whose nested lines may form its block.
    Output { code: Snippet, body: NodeId },
    /// Code that takes no block: an attribute value, a splat, a `#{}`.
    Expr(Snippet),
    /// The body of a `ruby:` block.
    Ruby(Snippet),
    /// The gem's `[:multi]`: the lines nested under one line.
    Block(Vec<NodeId>),
    /// Anything that writes HTML: a tag, text, a comment, a doctype. Its
    /// children are the code inside it and its nested block, if any.
    Markup(Vec<NodeId>),
}

pub(super) struct Tree {
    pub nodes: Vec<Node>,
    pub root: NodeId,
    pub line_count: usize,
}

pub(super) fn parse(template: &str) -> Tree {
    let template = template.strip_prefix('\u{feff}').unwrap_or(template);
    let lines: Vec<&str> = template
        .split('\n')
        .map(|line| line.strip_suffix('\r').unwrap_or(line))
        .collect();

    let mut parser = Parser {
        line_count: lines.len(),
        lines,
        next: 0,
        lineno: 0,
        orig_line: "",
        line: "",
        indents: vec![],
        stacks: vec![],
        nodes: vec![],
    };
    let root = parser.add(Node::Block(vec![]));
    parser.stacks.push(root);

    while parser.next_line() {
        parser.parse_line();
    }

    Tree {
        nodes: parser.nodes,
        root,
        line_count: parser.line_count,
    }
}

const EMBEDDED_ENGINES: [&str; 10] = [
    "asciidoc",
    "markdown",
    "textile",
    "rdoc",
    "coffee",
    "sass",
    "scss",
    "javascript",
    "css",
    "ruby",
];

/// The engines that the gem renders when it compiles the template: what
/// looks like `#{}` in them belongs to Sass or CoffeeScript, not to Ruby.
const COMPILED_ENGINES: [&str; 3] = ["coffee", "sass", "scss"];

struct Parser<'a> {
    lines: Vec<&'a str>,
    line_count: usize,
    /// The index of the next line to read.
    next: usize,
    /// The index of the current line.
    lineno: usize,
    orig_line: &'a str,
    /// The part of the current line that is not read yet.
    line: &'a str,
    indents: Vec<usize>,
    /// The blocks that the lines go into; the gem's `@stacks`.
    stacks: Vec<NodeId>,
    nodes: Vec<Node>,
}

impl<'a> Parser<'a> {
    fn add(&mut self, node: Node) -> NodeId {
        self.nodes.push(node);
        self.nodes.len() - 1
    }

    fn add_child(&mut self, parent: NodeId, child: NodeId) {
        if let Node::Block(children) | Node::Markup(children) =
            &mut self.nodes[parent]
        {
            children.push(child);
        }
    }

    /// Adds to the block on top of the stack, the gem's `@stacks.last <<`.
    fn append(&mut self, node: Node) -> NodeId {
        let id = self.add(node);
        let top = self.top();
        self.add_child(top, id);
        id
    }

    fn top(&self) -> NodeId {
        *self.stacks.last().expect("the root block is never popped")
    }

    fn indent(&self) -> usize {
        self.indents.last().copied().unwrap_or(0)
    }

    /// `text` is a part of the current line.
    fn position_of(&self, text: &str) -> Position {
        Position {
            line: self.lineno,
            col: text.as_ptr() as usize - self.orig_line.as_ptr() as usize,
        }
    }

    fn snippet(&self, text: &str) -> Snippet {
        let mut snippet = Snippet::default();
        snippet.push(self.position_of(text), text);
        snippet
    }

    fn next_line(&mut self) -> bool {
        let Some(&line) = self.lines.get(self.next) else {
            return false;
        };
        self.lineno = self.next;
        self.next += 1;
        self.orig_line = line;
        self.line = line;
        true
    }

    fn expect_next_line(&mut self) -> bool {
        if !self.next_line() {
            return false;
        }
        self.line = strip(self.line);
        true
    }

    fn parse_line(&mut self) {
        if is_blank(self.line) {
            return;
        }

        let indent = indent_of(self.line);
        if self.indents.is_empty() {
            self.indents.push(indent);
        }
        self.line = lstrip(self.line);

        let expecting_indentation = self.stacks.len() > self.indents.len();
        if indent > self.indent() {
            if !expecting_indentation {
                // The gem's "Unexpected indentation": the line stays in the
                // block it would have been in.
                self.stacks.push(self.top());
            }
            self.indents.push(indent);
        } else {
            if expecting_indentation {
                self.stacks.pop();
            }
            while indent < self.indent() && self.indents.len() > 1 {
                self.indents.pop();
                self.stacks.pop();
            }
        }

        self.parse_line_indicators();
    }

    fn parse_line_indicators(&mut self) {
        let line = self.line;

        if let Some(rest) = line.strip_prefix("/!") {
            // HTML comment, written out with its interpolation
            let first = rest.strip_prefix(' ').unwrap_or(rest);
            let first = self.snippet(first);
            let text = self.parse_text_block(first);
            let children = self.interpolations(&text);
            self.append(Node::Markup(children));
        } else if line.starts_with("/[") && rstrip(line).ends_with(']') {
            // HTML conditional comment
            let block = self.add(Node::Block(vec![]));
            self.append(Node::Markup(vec![block]));
            self.stacks.push(block);
        } else if line.starts_with('/') {
            // Slim comment
            self.parse_comment_block();
        } else if let Some(rest) =
            line.strip_prefix('|').or_else(|| line.strip_prefix('\''))
        {
            // verbatim text
            let first = self.snippet(verbatim_text(rest));
            let text = self.parse_text_block(first);
            let children = self.interpolations(&text);
            self.append(Node::Markup(children));
        } else if line.starts_with('<') {
            // inline HTML, which may nest lines
            let html = self.snippet(line);
            let mut children = self.interpolations(&[html]);
            let block = self.add(Node::Block(vec![]));
            children.push(block);
            self.append(Node::Markup(children));
            self.stacks.push(block);
        } else if let Some(rest) = line.strip_prefix('-') {
            self.line = rest;
            let code = self.parse_broken_line();
            let body = self.add(Node::Block(vec![]));
            self.append(Node::Control { code, body });
            self.stacks.push(body);
        } else if let Some(rest) = line.strip_prefix('=') {
            let rest = rest.strip_prefix('=').unwrap_or(rest);
            self.line = rest.trim_start_matches(['<', '>']);
            let code = self.parse_broken_line();
            let body = self.add(Node::Block(vec![]));
            self.append(Node::Output { code, body });
            self.stacks.push(body);
        } else if let Some(embedded) = embedded(line) {
            let node = self.parse_embedded(embedded);
            let top = self.top();
            self.add_child(top, node);
        } else if is_doctype(line) {
            self.append(Node::Markup(vec![]));
        } else if let Some(tag) = tag(line) {
            self.line = &line[tag.consumed..];
            self.parse_tag();
        }
        // Anything else is the gem's "Unknown line indicator".
    }

    fn parse_comment_block(&mut self) {
        while let Some(&next) = self.lines.get(self.next) {
            if !is_blank(next) && indent_of(next) <= self.indent() {
                break;
            }
            self.next_line();
        }
    }

    /// The first line, and the lines nested under the current one, each
    /// without its indentation.
    fn parse_text_block(&mut self, first: Snippet) -> Vec<Snippet> {
        let mut lines = vec![first];
        while let Some(&next) = self.lines.get(self.next) {
            if !is_blank(next) && indent_of(next) <= self.indent() {
                break;
            }
            self.next_line();
            if !is_blank(self.line) {
                self.line = lstrip(self.line);
                lines.push(self.snippet(self.line));
            }
        }
        lines
    }

    /// Code that goes on while a line ends in `,` or `\`.
    fn parse_broken_line(&mut self) -> Snippet {
        let mut code = Snippet::default();
        let first = strip(self.line);
        code.push(self.position_of(first), first);

        // The gem matches `/[,\\]\Z/`, and `\Z` also matches before one final
        // line break: a single blank line does not end the code.
        while code
            .text
            .strip_suffix('\n')
            .unwrap_or(&code.text)
            .ends_with([',', '\\'])
        {
            if !self.expect_next_line() {
                break;
            }
            code.push_added("\n");
            code.push(self.position_of(self.line), self.line);
        }
        code
    }

    fn parse_tag(&mut self) {
        while let Some(length) = attribute_shortcut(self.line) {
            self.line = &self.line[length..];
        }
        self.line = self.line.trim_start_matches(['<', '>', '\'']);

        let mut children = vec![];
        self.parse_attributes(&mut children);
        let tag = self.append(Node::Markup(children));

        let line = self.line;
        let content = lstrip(line);
        if let Some(rest) = content.strip_prefix(':') {
            // block expansion
            self.line = lstrip(rest);
            if let Some(embedded) = embedded(self.line) {
                let node = self.parse_embedded(embedded);
                self.add_child(tag, node);
            } else if let Some(nested) = self::tag(self.line) {
                self.line = &self.line[nested.consumed..];
                let block = self.add(Node::Block(vec![]));
                self.add_child(tag, block);
                let index = self.stacks.len();
                self.stacks.push(block);
                self.parse_tag();
                self.stacks.remove(index);
            }
        } else if let Some(rest) = content.strip_prefix('=') {
            let rest = rest.strip_prefix('=').unwrap_or(rest);
            self.line = rest.trim_start_matches(['\'', '<', '>']);
            let code = self.parse_broken_line();
            let body = self.add(Node::Block(vec![]));
            let output = self.add(Node::Output { code, body });
            self.add_child(tag, output);
            self.stacks.push(body);
        } else if content.starts_with('/') {
            // a closed tag: nothing follows
        } else if content.is_empty() {
            let block = self.add(Node::Block(vec![]));
            self.add_child(tag, block);
            self.stacks.push(block);
        } else {
            let first = self.snippet(line.strip_prefix(' ').unwrap_or(line));
            let text = self.parse_text_block(first);
            for child in self.interpolations(&text) {
                self.add_child(tag, child);
            }
        }
    }

    fn parse_attributes(&mut self, children: &mut Vec<NodeId>) {
        let mut delimiter = None;
        let start = lstrip(self.line);
        if let Some(close) = start.chars().next().and_then(closing_delimiter) {
            delimiter = Some(close);
            self.line = &start[1..];
        }

        loop {
            if let Some(rest) = splat(self.line) {
                self.line = rest;
                let code = self.parse_ruby_code(delimiter);
                children.push(self.add(Node::Expr(code)));
            } else if let Some((rest, quote)) = quoted_attribute(self.line) {
                self.line = rest;
                let value = self.parse_quoted_attribute(quote);
                children.extend(self.interpolations(&[value]));
            } else if let Some(rest) = code_attribute(self.line) {
                self.line = rest;
                let code = self.parse_ruby_code(delimiter);
                if !code.text.is_empty() {
                    children.push(self.add(Node::Expr(code)));
                }
            } else {
                let Some(delimiter) = delimiter else {
                    break;
                };
                if let Some(rest) = boolean_attribute(self.line, delimiter) {
                    self.line = rest;
                } else if let Some(rest) =
                    lstrip(self.line).strip_prefix(delimiter)
                {
                    self.line = rest;
                    break;
                } else if !lstrip(self.line).is_empty() || !self.next_line() {
                    // The gem's "Expected attribute" and "Expected closing
                    // delimiter".
                    break;
                }
            }
        }
    }

    /// An attribute value or a splat: it ends at a space or at the closing
    /// delimiter of the attribute list, unless a bracket is still open.
    fn parse_ruby_code(&mut self, outer_delimiter: Option<char>) -> Snippet {
        let mut code = Snippet::default();
        let mut count = 0;
        let mut delimiters = ('(', ')');

        while let Some(c) = self.line.chars().next() {
            if count == 0 && (is_space(c) || Some(c) == outer_delimiter) {
                break;
            }
            if self.line == "," || self.line == "\\" {
                code.push(self.position_of(self.line), self.line);
                code.push_added("\n");
                if !self.expect_next_line() {
                    break;
                }
                continue;
            }
            if count > 0 {
                if c == delimiters.0 {
                    count += 1;
                } else if c == delimiters.1 {
                    count -= 1;
                }
            } else if let Some(close) = closing_delimiter(c) {
                count = 1;
                delimiters = (c, close);
            }
            let (head, rest) = self.line.split_at(c.len_utf8());
            code.push(self.position_of(head), head);
            self.line = rest;
        }
        code
    }

    fn parse_quoted_attribute(&mut self, quote: char) -> Snippet {
        let mut value = Snippet::default();
        // The gem counts below zero too, on a `}` with no `{` before it.
        let mut count: i32 = 0;

        loop {
            let Some(c) = self.line.chars().next() else {
                value.push_added("\n");
                if !self.expect_next_line() {
                    return value;
                }
                continue;
            };
            if count == 0 && c == quote {
                self.line = &self.line[1..];
                return value;
            }
            if self.line == "\\" {
                value.push_added(" ");
                if !self.expect_next_line() {
                    return value;
                }
                continue;
            }
            if c == '{' {
                count += 1;
            } else if c == '}' {
                count -= 1;
            }
            let (head, rest) = self.line.split_at(c.len_utf8());
            value.push(self.position_of(head), head);
            self.line = rest;
        }
    }

    fn parse_embedded(&mut self, embedded: Embedded<'a>) -> NodeId {
        // Read before the attributes, which may take more lines.
        let first = self.snippet(embedded.first_line);
        self.line = embedded.attributes;
        let mut children = vec![];
        self.parse_attributes(&mut children);
        let lines = self.parse_text_block(first);

        if embedded.engine == "ruby" {
            let mut code = Snippet::default();
            for (index, line) in lines.iter().enumerate() {
                if index > 0 {
                    code.push_added("\n");
                }
                for (origin, text) in line.pieces() {
                    match origin {
                        Some(origin) => code.push(origin, text),
                        None => code.push_added(text),
                    }
                }
            }
            children.push(self.add(Node::Ruby(code)));
        } else if !COMPILED_ENGINES.contains(&embedded.engine) {
            children.extend(self.interpolations(&lines));
        }
        self.add(Node::Markup(children))
    }

    /// The gem's `Interpolation` filter: the code of each `#{}`.
    fn interpolations(&mut self, lines: &[Snippet]) -> Vec<NodeId> {
        let mut nodes = vec![];
        for line in lines {
            for range in interpolated_code(&line.text) {
                nodes.push(self.add(Node::Expr(line.slice(range))));
            }
        }
        nodes
    }
}

/// The byte ranges of the code in each `#{}` of `text`, as the gem's
/// `Interpolation` filter reads it: `\#{` is no interpolation, and `#{{x}}`
/// writes `x` without escaping it.
fn interpolated_code(text: &str) -> Vec<Range<usize>> {
    let bytes = text.as_bytes();
    let mut ranges = vec![];
    let mut index = 0;

    while index < bytes.len() {
        if bytes[index..].starts_with(b"\\#{") {
            index += 3;
            continue;
        }
        if bytes[index..].starts_with(b"#{")
            && let Some(close) = closing_brace(bytes, index + 2)
        {
            let code = &text[index + 2..close];
            if code.len() >= 2
                && code.starts_with('{')
                && code.ends_with('}')
                && !code.contains('\n')
            {
                ranges.push(index + 3..close - 1);
            } else {
                ranges.push(index + 2..close);
            }
            index = close + 1;
            continue;
        }
        index = static_text_end(bytes, index);
    }
    ranges
}

/// The `}` that closes a `{` opened before `start`.
fn closing_brace(bytes: &[u8], start: usize) -> Option<usize> {
    let mut depth = 0;
    for (index, byte) in bytes.iter().enumerate().skip(start) {
        match byte {
            b'{' => depth += 1,
            b'}' if depth == 0 => return Some(index),
            b'}' => depth -= 1,
            _ => {}
        }
    }
    None
}

/// The gem's static text pattern, `[#\\]?[^#\\]*([#\\][^\\#\{][^#\\]*)*`.
fn static_text_end(bytes: &[u8], start: usize) -> usize {
    let mut index = start;
    if matches!(bytes[index], b'#' | b'\\') {
        index += 1;
    }
    loop {
        while index < bytes.len() && !matches!(bytes[index], b'#' | b'\\') {
            index += 1;
        }
        match bytes.get(index + 1) {
            Some(next) if !matches!(next, b'\\' | b'#' | b'{') => index += 2,
            _ => return index,
        }
    }
}

/// Ruby's `\s`.
fn is_space(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n' | '\x0b' | '\x0c' | '\r')
}

/// Ruby's `\p{Word}`, near enough.
fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn is_blank(line: &str) -> bool {
    line.chars().all(is_space)
}

fn lstrip(text: &str) -> &str {
    text.trim_start_matches(|c| is_space(c) || c == '\0')
}

fn rstrip(text: &str) -> &str {
    text.trim_end_matches(|c| is_space(c) || c == '\0')
}

fn strip(text: &str) -> &str {
    rstrip(lstrip(text))
}

/// The gem's `get_indent`, which counts a tab up to the next multiple of 4.
fn indent_of(line: &str) -> usize {
    let mut indent = 0;
    for c in line.chars() {
        match c {
            ' ' => indent += 1,
            '\t' => indent = (indent / 4 + 1) * 4,
            _ => break,
        }
    }
    indent
}

fn closing_delimiter(open: char) -> Option<char> {
    match open {
        '(' => Some(')'),
        '[' => Some(']'),
        '{' => Some('}'),
        _ => None,
    }
}

/// After `|` or `'`: the gem's `([<>]{1,2}(?: |\z)| ?)`.
fn verbatim_text(rest: &str) -> &str {
    let markers = rest
        .bytes()
        .take(2)
        .take_while(|b| matches!(b, b'<' | b'>'));
    for length in (1..=markers.count()).rev() {
        let after = &rest[length..];
        if after.is_empty() {
            return after;
        }
        if let Some(text) = after.strip_prefix(' ') {
            return text;
        }
    }
    rest.strip_prefix(' ').unwrap_or(rest)
}

fn is_doctype(line: &str) -> bool {
    line.strip_prefix("doctype")
        .is_some_and(|rest| !rest.starts_with(is_word))
}

struct Embedded<'a> {
    engine: &'static str,
    attributes: &'a str,
    first_line: &'a str,
}

/// The gem's `\A(engines)(?:\s*(?:(.*)))?:(\s*)`, where `.*` runs to the
/// last colon of the line.
fn embedded(line: &str) -> Option<Embedded<'_>> {
    let engine = EMBEDDED_ENGINES
        .into_iter()
        .find(|engine| line.starts_with(engine))?;
    let rest = &line[engine.len()..];
    let colon = rest.rfind(':')?;
    Some(Embedded {
        engine,
        attributes: lstrip(&rest[..colon]),
        first_line: lstrip(&rest[colon + 1..]),
    })
}

struct Tag {
    /// The bytes that name the tag. A `#id` or `.class` shortcut and a splat
    /// tag `*` are read as attributes, so they consume nothing here.
    consumed: usize,
}

/// The gem's `@tag_re`.
fn tag(line: &str) -> Option<Tag> {
    let mut chars = line.chars();
    match chars.next()? {
        '#' | '.' => Some(Tag { consumed: 0 }),
        '*' if chars.next().is_some_and(|c| !is_space(c)) => {
            Some(Tag { consumed: 0 })
        }
        c if is_word(c) => {
            // `\p{Word}(?:\p{Word}|:|-)*\p{Word}|\p{Word}+`: the name ends on
            // a word character.
            let run = line
                .find(|c: char| !(is_word(c) || c == ':' || c == '-'))
                .unwrap_or(line.len());
            let (end, last) = line[..run]
                .char_indices()
                .rfind(|(_, c)| is_word(*c))
                .expect("the run starts with a word character");
            Some(Tag {
                consumed: end + last.len_utf8(),
            })
        }
        _ => None,
    }
}

/// The length of one `#id` or `.class` shortcut at the start of `line`: the
/// gem's `\A([#.]+)((?:\p{Word}|-|\/\d+|:(\w|-)+)*)`.
fn attribute_shortcut(line: &str) -> Option<usize> {
    let markers = line.len() - line.trim_start_matches(['#', '.']).len();
    if markers == 0 {
        return None;
    }
    let bytes = line.as_bytes();
    let mut index = markers;
    loop {
        let rest = &line[index..];
        let Some(c) = rest.chars().next() else {
            break;
        };
        if is_word(c) || c == '-' {
            index += c.len_utf8();
        } else if c == '/'
            && bytes.get(index + 1).is_some_and(u8::is_ascii_digit)
        {
            index += 1;
            while bytes.get(index).is_some_and(u8::is_ascii_digit) {
                index += 1;
            }
        } else if c == ':'
            && bytes.get(index + 1).is_some_and(|b| {
                b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-')
            })
        {
            index += 1;
            while bytes.get(index).is_some_and(|b| {
                b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-')
            }) {
                index += 1;
            }
        } else {
            break;
        }
    }
    Some(index)
}

/// The gem's `@attr_name`, `\A\s*([^\0\s"'><\/=()\[\]{}]+)`: the bytes from
/// the start of `line` to the end of the name.
fn attribute_name(line: &str) -> Option<usize> {
    let start = line.len() - lstrip(line).len();
    let length = line[start..]
        .find(|c: char| c == '\0' || is_space(c) || "\"'></=()[]{}".contains(c))
        .unwrap_or(line.len() - start);
    (length > 0).then_some(start + length)
}

/// After an attribute name: `\s*=(=?)\s*`.
fn attribute_assignment(line: &str) -> Option<&str> {
    let rest = lstrip(&line[attribute_name(line)?..]).strip_prefix('=')?;
    Some(lstrip(rest.strip_prefix('=').unwrap_or(rest)))
}

fn quoted_attribute(line: &str) -> Option<(&str, char)> {
    let rest = attribute_assignment(line)?;
    let quote = rest.chars().next().filter(|c| matches!(c, '"' | '\''))?;
    Some((&rest[1..], quote))
}

fn code_attribute(line: &str) -> Option<&str> {
    attribute_assignment(line)
}

/// `name(?=(\s|delimiter|\Z))`.
fn boolean_attribute(line: &str, delimiter: char) -> Option<&str> {
    let rest = &line[attribute_name(line)?..];
    match rest.chars().next() {
        None => Some(rest),
        Some(c) if is_space(c) || c == delimiter => Some(rest),
        Some(_) => None,
    }
}

/// `\A\s*\*(?=[^\s]+)`.
fn splat(line: &str) -> Option<&str> {
    let rest = lstrip(line).strip_prefix('*')?;
    rest.chars().next().filter(|c| !is_space(*c))?;
    Some(rest)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tab_indents_to_the_next_multiple_of_four() {
        assert_eq!(4, indent_of("\tp"));
        assert_eq!(4, indent_of("  \tp"));
        assert_eq!(6, indent_of("\t  p"));
        assert_eq!(8, indent_of("    \tp"));
    }

    #[test]
    fn interpolation_reads_nested_braces() {
        let text = "a #{x.map { |y| y }} b #{{raw}} \\#{no}";
        let codes: Vec<&str> = interpolated_code(text)
            .into_iter()
            .map(|range| &text[range])
            .collect();
        assert_eq!(vec!["x.map { |y| y }", "raw"], codes);
    }

    #[test]
    fn an_unclosed_interpolation_is_text() {
        assert!(interpolated_code("a #{b").is_empty());
    }

    #[test]
    fn a_tag_name_ends_on_a_word_character() {
        assert_eq!(8, tag("svg:path x").unwrap().consumed);
        assert_eq!(1, tag("a- x").unwrap().consumed);
        assert_eq!(0, tag(".x").unwrap().consumed);
        assert!(tag("* x").is_none());
    }

    #[test]
    fn attribute_shortcuts_take_slashes_and_colons() {
        assert_eq!(Some(6), attribute_shortcut(".w-1/2 x"));
        assert_eq!(Some(13), attribute_shortcut(".md:flex-none: x"));
        assert_eq!(Some(4), attribute_shortcut("#foo.bar"));
        assert_eq!(None, attribute_shortcut("p"));
    }

    #[test]
    fn the_last_colon_ends_an_embedded_engine() {
        let embedded = embedded("javascript nonce=true: var a = {b: 1}")
            .expect("an engine");
        assert_eq!("javascript", embedded.engine);
        assert_eq!("nonce=true: var a = {b", embedded.attributes);
        assert_eq!("1}", embedded.first_line);
    }
}
