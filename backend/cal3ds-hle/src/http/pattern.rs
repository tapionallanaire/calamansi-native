// SPDX-License-Identifier: GPL-3.0-or-later
//! Unit `svc-b-http`: the patterns and replacements of the rules for hosts, as `boost::regex` reads them.
//!
//! The rules are files that people already have, written for Boost's Perl syntax and its `format_all` replacements. The
//! `regex` crate has neither back references nor lookaround, and reads a replacement in another way (`$1a`, `\1`,
//! `(?1yes:no)`), so this is a matcher of its own. It works on bytes and goes back over its choices, with a limit.
//!
//! Not here, and an error in a pattern: recursion, conditions, `\K`, `\R`, `\X`, `\G`, `\p` and the flag `x`. In a
//! replacement `$LAST_SUBMATCH_RESULT` stays as it is written.

use std::cell::Cell;
use std::ops::Range;

/// Steps for one search, and how deep it may nest. Beyond them there is no match. Boost gives up as well.
const MAX_STEPS: u32 = 1_000_000;
const MAX_DEPTH: u32 = 4000;
/// Stack for a thread that searches: [`MAX_DEPTH`] in a build without optimization needs several MiB.
pub const STACK: usize = 16 << 20;
/// Groups in groups, while a pattern is read.
const MAX_NESTING: u32 = 100;

type Set = Box<[bool; 256]>;

#[derive(Debug)]
enum Node {
    Set(Set),
    LineStart,
    LineEnd,
    TextStart,
    TextEnd,
    /// `\Z`: also before line ends at the end.
    LastLineEnd,
    /// `true` for `\b`, `false` for `\B`.
    WordEdge(bool),
    WordStart,
    WordEnd,
    Group(usize, Box<Node>),
    All(Vec<Node>),
    Any(Vec<Node>),
    Repeat {
        node: Box<Node>,
        min: u32,
        max: u32,
        how: Greed,
    },
    Back {
        group: usize,
        ignore_case: bool,
    },
    Look {
        node: Box<Node>,
        ahead: bool,
        wanted: bool,
    },
    Atomic(Box<Node>),
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Greed {
    Greedy,
    Lazy,
    Possessive,
}

#[derive(Debug)]
pub struct Pattern {
    root: Node,
    /// Of the groups, without the match as a whole.
    names: Vec<Option<Vec<u8>>>,
}
type Groups = Vec<Option<(usize, usize)>>;

impl Pattern {
    /// The error is for the log.
    pub fn new(text: &[u8]) -> Result<Self, &'static str> {
        let mut parser = Parser { text, at: 0, names: Vec::new(), ignore_case: false, nesting: 0, last_back: 0 };
        let root = parser.alternatives()?;
        if parser.at < text.len() {
            return Err("a ) without its (");
        }
        if parser.last_back > parser.names.len() {
            return Err("a reference to a group that does not exist");
        }
        Ok(Self { root, names: parser.names })
    }
    /// The first match from `from` on. It is not empty at `from` if `not_empty` says so.
    fn search(&self, text: &[u8], from: usize, not_empty: bool) -> Option<Groups> {
        let search = Search { text, steps: 0.into(), depth: 0.into() };
        for start in from..=text.len() {
            let mut groups = vec![None; self.names.len() + 1];
            let mut found = None;
            search.node(&self.root, start, &mut groups, &mut |end, groups| {
                let ok = !(not_empty && start == from && end == from);
                if ok {
                    groups[0] = Some((start, end));
                    found = Some(groups.clone());
                }
                ok
            });
            if search.is_too_complex() {
                log::error!("A pattern for hosts is too complex and does not count");
                return None;
            }
            if found.is_some() {
                return found;
            }
        }
        None
    }
    /// `regex_search` and then `regex_replace` with `format_all`: every match. `None` if there is none.
    pub fn replace(&self, text: &[u8], replacement: &[u8]) -> Option<Vec<u8>> {
        let mut out = Vec::new();
        let (mut at, mut was_empty, mut any) = (0, false, false);
        while let Some(groups) = self.search(text, at, was_empty) {
            let (start, end) = groups[0].expect("the match itself");
            out.extend(&text[at..start]);
            let mut format = Format {
                text,
                before: at..start,
                groups: &groups,
                names: &self.names,
                input: replacement,
                at: 0,
                out: &mut out,
                case: Case::Copy,
                restore: Case::Copy,
                in_condition: false,
                nesting: 0,
            };
            format.part();
            (at, was_empty, any) = (end, start == end, true);
        }
        out.extend(&text[at..]);
        any.then_some(out)
    }
}

struct Parser<'a> {
    text: &'a [u8],
    at: usize,
    names: Vec<Option<Vec<u8>>>,
    ignore_case: bool,
    nesting: u32,
    last_back: usize,
}
fn is_word(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}
fn is_space(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t'..=b'\r')
}
fn set_of(test: impl Fn(u8) -> bool) -> Set {
    Box::new(std::array::from_fn(|byte| test(byte as u8)))
}
/// What `\d` and its like match.
fn class_of(letter: u8) -> Option<Set> {
    let test: fn(u8) -> bool = match letter.to_ascii_lowercase() {
        b'd' => |byte| byte.is_ascii_digit(),
        b'w' => is_word,
        b's' => is_space,
        b'l' => |byte| byte.is_ascii_lowercase(),
        b'u' => |byte| byte.is_ascii_uppercase(),
        b'h' => |byte| matches!(byte, b' ' | b'\t'),
        b'v' => |byte| matches!(byte, b'\n'..=b'\r'),
        _ => return None,
    };
    let wanted = letter.is_ascii_lowercase();
    Some(set_of(|byte| test(byte) == wanted))
}
fn named_class(name: &[u8]) -> Option<fn(u8) -> bool> {
    Some(match name {
        b"alnum" => |byte| byte.is_ascii_alphanumeric(),
        b"alpha" => |byte| byte.is_ascii_alphabetic(),
        b"blank" | b"h" => |byte| matches!(byte, b' ' | b'\t'),
        b"cntrl" => |byte| byte.is_ascii_control(),
        b"digit" | b"d" => |byte| byte.is_ascii_digit(),
        b"graph" => |byte| byte.is_ascii_graphic(),
        b"lower" | b"l" => |byte| byte.is_ascii_lowercase(),
        b"print" => |byte| byte.is_ascii_graphic() || byte == b' ',
        b"punct" => |byte| byte.is_ascii_punctuation(),
        b"space" | b"s" => is_space,
        b"upper" | b"u" => |byte| byte.is_ascii_uppercase(),
        b"word" | b"w" => is_word,
        b"xdigit" => |byte| byte.is_ascii_hexdigit(),
        _ => return None,
    })
}
/// A number at the start of `text` with at most `most` digits, and how many it has.
fn number(text: &[u8], radix: u32, most: usize) -> Option<(u32, usize)> {
    let digits = text.iter().take(most).take_while(|byte| char::from(**byte).is_digit(radix)).count();
    let text = std::str::from_utf8(&text[..digits]).ok()?;
    Some((u32::from_str_radix(text, radix).ok()?, digits))
}

impl Parser<'_> {
    fn rest(&self) -> &[u8] {
        &self.text[self.at..]
    }
    fn peek(&self) -> Option<u8> {
        self.rest().first().copied()
    }
    fn next(&mut self) -> Option<u8> {
        let byte = self.peek()?;
        self.at += 1;
        Some(byte)
    }
    fn eat(&mut self, token: &[u8]) -> bool {
        let found = self.rest().starts_with(token);
        self.at += if found { token.len() } else { 0 };
        found
    }
    fn number(&mut self, radix: u32, most: usize) -> Option<u32> {
        let (value, digits) = number(self.rest(), radix, most)?;
        self.at += digits;
        Some(value)
    }
    /// Up to `end`, which is skipped.
    fn until(&mut self, end: &[u8]) -> Result<&[u8], &'static str> {
        let len = self.rest().windows(end.len()).position(|part| part == end).ok_or("something is not closed")?;
        let start = self.at;
        self.at += len + end.len();
        Ok(&self.text[start..start + len])
    }

    /// To the end or a `)`, which stays. Flags that are set in here end with it.
    fn alternatives(&mut self) -> Result<Node, &'static str> {
        self.nesting += 1;
        if self.nesting > MAX_NESTING {
            return Err("too many groups in groups");
        }
        let ignore_case = self.ignore_case;
        let mut alternatives = Vec::new();
        loop {
            alternatives.push(self.sequence()?);
            if !self.eat(b"|") {
                break;
            }
        }
        (self.ignore_case, self.nesting) = (ignore_case, self.nesting - 1);
        Ok(if alternatives.len() == 1 { alternatives.remove(0) } else { Node::Any(alternatives) })
    }
    fn sequence(&mut self) -> Result<Node, &'static str> {
        let mut nodes = Vec::new();
        while !matches!(self.peek(), None | Some(b'|' | b')')) {
            if self.eat(b"\\Q") {
                let len = self.rest().windows(2).position(|part| part == b"\\E").unwrap_or(self.rest().len());
                let literal = self.rest()[..len].to_vec();
                self.at = self.text.len().min(self.at + len + 2);
                nodes.extend(literal.into_iter().map(|byte| self.literal(byte)));
                continue;
            }
            let Some(node) = self.atom()? else { continue };
            nodes.push(self.repeated(node)?);
        }
        Ok(Node::All(nodes))
    }
    fn repeated(&mut self, mut node: Node) -> Result<Node, &'static str> {
        loop {
            let (min, max) = match self.peek() {
                Some(b'*') => (0, u32::MAX),
                Some(b'+') => (1, u32::MAX),
                Some(b'?') => (0, 1),
                Some(b'{') => {
                    let Some(range) = self.range()? else { return Ok(node) };
                    range
                }
                _ => return Ok(node),
            };
            self.at += 1;
            let how = match self.peek() {
                Some(b'?') => Greed::Lazy,
                Some(b'+') => Greed::Possessive,
                _ => Greed::Greedy,
            };
            self.at += usize::from(how != Greed::Greedy);
            if matches!(self.peek(), Some(b'*' | b'+' | b'?')) || (self.peek() == Some(b'{') && self.is_range()) {
                return Err("a repeat of a repeat");
            }
            node = Node::Repeat { node: Box::new(node), min, max, how };
        }
    }
    fn is_range(&mut self) -> bool {
        let at = self.at;
        let found = matches!(self.range(), Ok(Some(_)));
        self.at = at;
        found
    }
    /// `{2}`, `{2,}` or `{2,3}`, up to the last brace. Anything else is text, and nothing is read.
    fn range(&mut self) -> Result<Option<(u32, u32)>, &'static str> {
        let start = self.at;
        self.at += 1;
        let min = self.number(10, 9);
        let max = if self.eat(b",") { self.number(10, 9).or(Some(u32::MAX)) } else { min };
        match (min, max, self.peek()) {
            (Some(min), Some(max), Some(b'}')) if min <= max => Ok(Some((min, max))),
            (Some(_), Some(_), Some(b'}')) => Err("a repeat with more at least than at most"),
            _ => {
                self.at = start;
                Ok(None)
            }
        }
    }
    fn literal(&self, byte: u8) -> Node {
        let ignore_case = self.ignore_case;
        Node::Set(set_of(|other| other == byte || (ignore_case && other.eq_ignore_ascii_case(&byte))))
    }
    /// `None` for what matches nothing by itself, as a flag or a comment.
    fn atom(&mut self) -> Result<Option<Node>, &'static str> {
        let byte = self.next().ok_or("the pattern ends too early")?;
        Ok(Some(match byte {
            b'^' => Node::LineStart,
            b'$' => Node::LineEnd,
            b'.' => Node::Set(set_of(|_| true)),
            b'[' => Node::Set(self.set()?),
            b'\\' => self.escape()?,
            b'(' => return self.group(),
            b'*' | b'+' | b'?' => return Err("a repeat of nothing"),
            b'}' => return Err("a } without its {"),
            byte => self.literal(byte),
        }))
    }
    fn group(&mut self) -> Result<Option<Node>, &'static str> {
        if !self.eat(b"?") {
            return self.capture(None).map(Some);
        }
        if self.eat(b"#") {
            self.until(b")")?;
            return Ok(None);
        }
        for (token, ahead, wanted) in
            [(&b"="[..], true, true), (b"!", true, false), (b"<=", false, true), (b"<!", false, false)]
        {
            if self.eat(token) {
                return Ok(Some(Node::Look { node: Box::new(self.inside()?), ahead, wanted }));
            }
        }
        if self.eat(b">") {
            return Ok(Some(Node::Atomic(Box::new(self.inside()?))));
        }
        for (open, close) in [(&b"P<"[..], &b">"[..]), (b"<", b">"), (b"'", b"'")] {
            if self.eat(open) {
                let name = self.until(close)?.to_vec();
                return self.capture(Some(name)).map(Some);
            }
        }
        let (mut on, before) = (true, self.ignore_case);
        loop {
            match self.next() {
                Some(b'-') => on = false,
                Some(b'i') => self.ignore_case = on,
                // About line ends, which no host has.
                Some(b's' | b'm') => {}
                // To the end of the group around it.
                Some(b')') => return Ok(None),
                Some(b':') => {
                    let node = self.inside()?;
                    self.ignore_case = before;
                    return Ok(Some(node));
                }
                _ => return Err("an unknown kind of group"),
            }
        }
    }
    fn capture(&mut self, name: Option<Vec<u8>>) -> Result<Node, &'static str> {
        self.names.push(name);
        let group = self.names.len();
        Ok(Node::Group(group, Box::new(self.inside()?)))
    }
    fn inside(&mut self) -> Result<Node, &'static str> {
        let node = self.alternatives()?;
        if self.eat(b")") { Ok(node) } else { Err("a ( without its )") }
    }
    fn back(&mut self, group: usize) -> Result<Node, &'static str> {
        if group == 0 {
            return Err("a reference to a group that does not exist");
        }
        self.last_back = self.last_back.max(group);
        Ok(Node::Back { group, ignore_case: self.ignore_case })
    }
    fn named_back(&mut self, close: &[u8]) -> Result<Node, &'static str> {
        let names = self.names.clone();
        let name = self.until(close)?;
        let group = names.iter().position(|known| known.as_deref() == Some(name)).map(|at| at + 1);
        let relative = |text: &[u8]| Some(names.len() as i64 + 1 - i64::from(number(text, 10, 9)?.0));
        let group = group.or_else(|| match name {
            [b'-', digits @ ..] => usize::try_from(relative(digits)?).ok(),
            digits => Some(number(digits, 10, 9)?.0 as usize),
        });
        self.back(group.ok_or("a reference to a group that does not exist")?)
    }
    /// A byte that is written as an escape, after its letter. `None` if the letter does not stand for one.
    fn control(&mut self, letter: u8) -> Result<Option<u8>, &'static str> {
        const BAD: &str = "an escape without its number";
        Ok(Some(match letter {
            b'a' => 7,
            b'e' => 27,
            b'f' => 12,
            b'n' => b'\n',
            b'r' => b'\r',
            b't' => b'\t',
            b'c' => self.next().ok_or(BAD)? % 32,
            b'0' => self.number(8, 3).unwrap_or(0) as u8,
            b'x' if self.eat(b"{") => {
                let value = self.number(16, 8).ok_or(BAD)?;
                if !self.eat(b"}") {
                    return Err(BAD);
                }
                u8::try_from(value).map_err(|_| BAD)?
            }
            b'x' => self.number(16, 2).ok_or(BAD)? as u8,
            _ => return Ok(None),
        }))
    }
    fn escape(&mut self) -> Result<Node, &'static str> {
        let letter = self.next().ok_or("a \\ at the end")?;
        if let Some(set) = class_of(letter) {
            return Ok(Node::Set(set));
        }
        if let Some(byte) = self.control(letter)? {
            return Ok(self.literal(byte));
        }
        Ok(match letter {
            b'b' => Node::WordEdge(true),
            b'B' => Node::WordEdge(false),
            b'<' => Node::WordStart,
            b'>' => Node::WordEnd,
            b'A' | b'`' => Node::TextStart,
            b'z' | b'\'' => Node::TextEnd,
            b'Z' => Node::LastLineEnd,
            b'1'..=b'9' => {
                self.at -= 1;
                let group = self.number(10, 9).ok_or("a reference to a group that does not exist")?;
                self.back(group as usize)?
            }
            b'g' | b'k' if self.eat(b"{") => self.named_back(b"}")?,
            b'k' if self.eat(b"<") => self.named_back(b">")?,
            b'k' if self.eat(b"'") => self.named_back(b"'")?,
            b'g' => {
                let group = self.number(10, 9).ok_or("a reference to a group that does not exist")?;
                self.back(group as usize)?
            }
            b'E' => Node::All(Vec::new()),
            b'C' => Node::Set(set_of(|_| true)),
            b'K' | b'R' | b'X' | b'G' | b'p' | b'P' | b'N' => return Err("an escape that is not supported"),
            byte => self.literal(byte),
        })
    }
    /// After its `[`. A `]` that comes first is one.
    fn set(&mut self) -> Result<Set, &'static str> {
        let negated = self.eat(b"^");
        let mut set = set_of(|_| false);
        let mut first = true;
        while std::mem::take(&mut first) || !self.eat(b"]") {
            if self.eat(b"[:") {
                let name = self.until(b":]")?;
                let (name, wanted) = name.strip_prefix(b"^").map_or((name, true), |name| (name, false));
                let test = named_class(name).ok_or("an unknown class of characters")?;
                add(&mut set, |byte| test(byte) == wanted);
                continue;
            }
            let low = match self.member()? {
                Member::Class(class) => {
                    add(&mut set, |byte| class[usize::from(byte)]);
                    continue;
                }
                Member::Byte(byte) => byte,
            };
            // A - at the end is one.
            let mut high = low;
            if self.peek() == Some(b'-') && self.text.get(self.at + 1) != Some(&b']') {
                self.at += 1;
                let Member::Byte(end) = self.member()? else { return Err("a range to a class of characters") };
                high = end;
            }
            if high < low {
                return Err("a range that ends before it starts");
            }
            add(&mut set, |byte| (low..=high).contains(&byte));
        }
        if self.ignore_case {
            let written = set.clone();
            let has = |byte: u8| written[usize::from(byte)];
            add(&mut set, |byte| has(byte.to_ascii_lowercase()) || has(byte.to_ascii_uppercase()));
        }
        if negated {
            set.iter_mut().for_each(|has| *has = !*has);
        }
        Ok(set)
    }
    fn member(&mut self) -> Result<Member, &'static str> {
        const OPEN: &str = "a [ without its ]";
        let byte = self.next().ok_or(OPEN)?;
        if byte == b'\\' {
            let letter = self.next().ok_or(OPEN)?;
            if let Some(class) = class_of(letter) {
                return Ok(Member::Class(class));
            }
            let byte = self.control(letter)?;
            return Ok(Member::Byte(byte.unwrap_or(if letter == b'b' { 8 } else { letter })));
        }
        for (open, close) in [(b".", b".]"), (b"=", b"=]")] {
            if byte == b'[' && self.eat(open) {
                let &[byte] = self.until(close)? else { return Err("an unknown name of a character") };
                return Ok(Member::Byte(byte));
            }
        }
        Ok(Member::Byte(byte))
    }
}
enum Member {
    Byte(u8),
    Class(Set),
}
fn add(set: &mut Set, test: impl Fn(u8) -> bool) {
    set.iter_mut().enumerate().for_each(|(byte, has)| *has |= test(byte as u8));
}

/// What has to match behind a node.
type Next<'a> = &'a mut dyn FnMut(usize, &mut Groups) -> bool;

struct Search<'a> {
    text: &'a [u8],
    steps: Cell<u32>,
    depth: Cell<u32>,
}
impl Search<'_> {
    fn is_too_complex(&self) -> bool {
        self.steps.get() > MAX_STEPS
    }
    fn step(&self) -> bool {
        self.steps.set(self.steps.get().saturating_add(1));
        !self.is_too_complex()
    }
    /// Whether `node` matches at `at` and `next` behind it. `groups` changes only if so.
    fn node(&self, node: &Node, at: usize, groups: &mut Groups, next: Next<'_>) -> bool {
        self.depth.set(self.depth.get() + 1);
        if self.depth.get() > MAX_DEPTH {
            self.steps.set(u32::MAX);
        }
        let matches = self.step() && self.matches(node, at, groups, next);
        self.depth.set(self.depth.get() - 1);
        matches
    }
    fn matches(&self, node: &Node, at: usize, groups: &mut Groups, next: Next<'_>) -> bool {
        let text = self.text;
        let is_line_end = |at: usize| matches!(text[at], b'\n' | b'\r');
        let before = at.checked_sub(1).is_some_and(|at| is_word(text[at]));
        let after = text.get(at).copied().is_some_and(is_word);
        let holds = match node {
            Node::Set(set) => {
                return text.get(at).is_some_and(|byte| set[usize::from(*byte)]) && next(at + 1, groups);
            }
            Node::LineStart => at == 0 || is_line_end(at - 1),
            Node::LineEnd => at == text.len() || is_line_end(at),
            Node::TextStart => at == 0,
            Node::TextEnd => at == text.len(),
            Node::LastLineEnd => (at..text.len()).all(is_line_end),
            Node::WordEdge(wanted) => (before != after) == *wanted,
            Node::WordStart => !before && after,
            Node::WordEnd => before && !after,
            Node::Group(group, node) => {
                return self.node(node, at, groups, &mut |end, groups| {
                    let old = groups[*group].replace((at, end));
                    let matches = next(end, groups);
                    if !matches {
                        groups[*group] = old;
                    }
                    matches
                });
            }
            Node::All(nodes) => return self.all(nodes, at, groups, next),
            Node::Any(nodes) => return nodes.iter().any(|node| self.node(node, at, groups, next)),
            Node::Repeat { node, min, max, how } => {
                let (min, max, how) = (*min, *max, *how);
                if let Node::Set(set) = &**node {
                    return self.repeat_set(set, min, max, how, at, groups, next);
                }
                if how == Greed::Possessive {
                    let repeat = |at, groups: &mut Groups, next: Next<'_>| {
                        self.repeat(node, min, max, false, 0, at, groups, next)
                    };
                    return self.once(repeat, at, groups, next);
                }
                return self.repeat(node, min, max, how == Greed::Lazy, 0, at, groups, next);
            }
            Node::Back { group, ignore_case } => {
                // As in Boost, one to a group that has matched nothing is fine.
                let (start, end) = groups[*group].unwrap_or_default();
                let (wanted, Some(found)) = (&text[start..end], text.get(at..at + end - start)) else { return false };
                let same = if *ignore_case { found.eq_ignore_ascii_case(wanted) } else { found == wanted };
                return same && next(at + end - start, groups);
            }
            Node::Look { node, ahead, wanted } => {
                let mut inside = groups.clone();
                let found = if *ahead {
                    self.node(node, at, &mut inside, &mut |_, _| true)
                } else {
                    (0..=at).rev().any(|start| self.node(node, start, &mut inside, &mut |end, _| end == at))
                };
                if self.is_too_complex() || found != *wanted {
                    return false;
                }
                if !found {
                    return next(at, groups);
                }
                let old = std::mem::replace(groups, inside);
                let matches = next(at, groups);
                if !matches {
                    *groups = old;
                }
                return matches;
            }
            Node::Atomic(node) => {
                return self.once(|at, groups, next| self.node(node, at, groups, next), at, groups, next);
            }
        };
        holds && next(at, groups)
    }
    fn all(&self, nodes: &[Node], at: usize, groups: &mut Groups, next: Next<'_>) -> bool {
        match nodes {
            [] => next(at, groups),
            [last] => self.node(last, at, groups, next),
            [first, rest @ ..] => {
                self.node(first, at, groups, &mut |at, groups| self.all(rest, at, groups, &mut *next))
            }
        }
    }
    /// Only the first way in which `inner` matches.
    fn once(
        &self,
        inner: impl Fn(usize, &mut Groups, Next<'_>) -> bool,
        at: usize,
        groups: &mut Groups,
        next: Next<'_>,
    ) -> bool {
        let (old, mut end) = (groups.clone(), at);
        let matches = inner(at, groups, &mut |at, _| {
            end = at;
            true
        }) && next(end, groups);
        if !matches {
            *groups = old;
        }
        matches
    }
    /// Without nesting, so that `.*` takes a host of any length.
    #[allow(clippy::too_many_arguments)]
    fn repeat_set(
        &self,
        set: &Set,
        min: u32,
        max: u32,
        how: Greed,
        at: usize,
        groups: &mut Groups,
        next: Next<'_>,
    ) -> bool {
        let rest = &self.text[at..];
        let most = rest.iter().take(max as usize).take_while(|byte| set[usize::from(**byte)]).count();
        let mut lengths = min as usize..most + 1;
        let mut matches = |len: usize| self.step() && next(at + len, groups);
        match how {
            Greed::Greedy => lengths.rev().any(matches),
            Greed::Lazy => lengths.any(matches),
            Greed::Possessive => most >= min as usize && matches(most),
        }
    }
    #[allow(clippy::too_many_arguments)]
    fn repeat(
        &self,
        node: &Node,
        min: u32,
        max: u32,
        lazy: bool,
        count: u32,
        at: usize,
        groups: &mut Groups,
        next: Next<'_>,
    ) -> bool {
        let enough = count >= min;
        if enough && lazy && next(at, groups) {
            return true;
        }
        let again = count < max
            && self.node(node, at, groups, &mut |end, groups| {
                // Nothing more comes of matching nothing again.
                let count = if end == at { min.max(count + 1) } else { count + 1 };
                (end != at || !enough) && self.repeat(node, min, max, lazy, count, end, groups, &mut *next)
            });
        again || (enough && !lazy && next(at, groups))
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Case {
    Copy,
    Lower,
    Upper,
    NextLower,
    NextUpper,
    /// The half of a condition that does not count.
    Drop,
}
/// `basic_regex_formatter` of Boost, with `format_all`.
struct Format<'a> {
    text: &'a [u8],
    /// Between the match before and this one.
    before: Range<usize>,
    groups: &'a Groups,
    names: &'a [Option<Vec<u8>>],
    input: &'a [u8],
    at: usize,
    out: &'a mut Vec<u8>,
    case: Case,
    /// After `\l` and `\u`.
    restore: Case,
    in_condition: bool,
    nesting: u32,
}
impl Format<'_> {
    fn peek(&self) -> Option<u8> {
        self.input.get(self.at).copied()
    }
    fn number(&mut self, radix: u32, most: usize) -> Option<u32> {
        let (value, digits) = number(&self.input[self.at..], radix, most)?;
        self.at += digits;
        Some(value)
    }
    fn put(&mut self, byte: u8) {
        let byte = match self.case {
            Case::Drop => return,
            Case::Copy => byte,
            Case::Lower | Case::NextLower => byte.to_ascii_lowercase(),
            Case::Upper | Case::NextUpper => byte.to_ascii_uppercase(),
        };
        if matches!(self.case, Case::NextLower | Case::NextUpper) {
            self.case = self.restore;
        }
        self.out.push(byte);
    }
    fn put_part(&mut self, part: Range<usize>) {
        self.text[part].iter().for_each(|byte| self.put(*byte));
    }
    /// Nothing for one that did not match or does not exist.
    fn put_group(&mut self, group: usize) {
        if let Some((start, end)) = self.groups.get(group).copied().flatten() {
            self.put_part(start..end);
        }
    }
    fn group_named(&self, name: &[u8]) -> Option<usize> {
        self.names.iter().position(|known| known.as_deref() == Some(name)).map(|at| at + 1)
    }
    /// To the `)` that ends this part, or in a condition its `:`. Both stay.
    fn part(&mut self) {
        while let Some(byte) = self.peek() {
            match byte {
                b'\\' => self.escape(),
                b'$' => self.dollar(),
                b')' => return,
                b':' if self.in_condition => return,
                b'(' => {
                    self.at += 1;
                    let in_condition = std::mem::replace(&mut self.in_condition, false);
                    self.scope();
                    self.in_condition = in_condition;
                    self.at += 1;
                }
                b'?' => {
                    self.at += 1;
                    self.condition();
                }
                byte => {
                    self.at += 1;
                    self.put(byte);
                }
            }
        }
    }
    /// [`Self::part`] in parentheses or a condition.
    fn scope(&mut self) {
        self.nesting += 1;
        if self.nesting > MAX_NESTING {
            log::error!("A replacement for hosts has too many groups in groups");
            self.at = self.input.len();
        }
        self.part();
        self.nesting -= 1;
    }
    fn dollar(&mut self) {
        self.at += 1;
        let start = self.at;
        let whole = self.groups[0].expect("the match itself");
        match self.peek() {
            None => return self.put(b'$'),
            Some(b'&') => self.put_part(whole.0..whole.1),
            Some(b'`') => self.put_part(self.before.clone()),
            Some(b'\'') => self.put_part(whole.1..self.text.len()),
            Some(b'$') => self.put(b'$'),
            Some(b'+') => {
                let rest = &self.input[start + 1..];
                let name = rest.strip_prefix(b"{").and_then(|rest| rest.split(|byte| *byte == b'}').next());
                if let Some(name) = name.filter(|name| name.len() + 1 < rest.len()) {
                    let group = self.group_named(name);
                    self.at = start + name.len() + 3;
                    return group.into_iter().for_each(|group| self.put_group(group));
                }
                self.put_group((self.groups.len() - 1).max(1));
            }
            Some(first) => {
                let braces = first == b'{';
                self.at += usize::from(braces);
                match self.number(10, 9) {
                    Some(group) if !braces || self.peek() == Some(b'}') => {
                        self.at += usize::from(braces);
                        self.put_group(group as usize);
                    }
                    _ if self.long_name(braces) => {}
                    _ => {
                        self.at = start;
                        self.put(b'$');
                    }
                }
                return;
            }
        }
        self.at += 1;
    }
    /// `$MATCH`, `${MATCH}` or `${^MATCH}` and the like, after the brace. `false` if it is none.
    fn long_name(&mut self, braces: bool) -> bool {
        let whole = self.groups[0].expect("the match itself");
        self.at += usize::from(braces && self.peek() == Some(b'^'));
        let names: [(&[u8], _); 4] = [
            (b"MATCH", Some(whole.0..whole.1)),
            (b"PREMATCH", Some(self.before.clone())),
            (b"POSTMATCH", Some(whole.1..self.text.len())),
            (b"LAST_PAREN_MATCH", None),
        ];
        let Some((name, part)) = names.into_iter().find(|(name, _)| self.input[self.at..].starts_with(name)) else {
            return false;
        };
        let end = self.at + name.len();
        if braces && self.input.get(end) != Some(&b'}') {
            return false;
        }
        self.at = end + usize::from(braces);
        match part {
            Some(part) => self.put_part(part),
            None => self.put_group((self.groups.len() - 1).max(1)),
        }
        true
    }
    fn escape(&mut self) {
        self.at += 1;
        let Some(letter) = self.peek() else { return self.put(b'\\') };
        self.at += 1;
        let byte = match letter {
            b'a' => 7,
            b'e' => 27,
            b'f' => 12,
            b'n' => b'\n',
            b'r' => b'\r',
            b't' => b'\t',
            b'v' => 11,
            b'c' => match self.peek() {
                Some(byte) => {
                    self.at += 1;
                    byte % 32
                }
                None => b'c',
            },
            b'x' => {
                let start = self.at;
                let braces = self.peek() == Some(b'{');
                self.at += usize::from(braces);
                let value = self.number(16, if braces { 8 } else { 2 });
                match value {
                    Some(value) if !braces || self.peek() == Some(b'}') => {
                        self.at += usize::from(braces);
                        value as u8
                    }
                    _ => {
                        self.at = start;
                        b'x'
                    }
                }
            }
            b'l' | b'u' => {
                self.restore = self.case;
                if self.case != Case::Drop {
                    self.case = if letter == b'l' { Case::NextLower } else { Case::NextUpper };
                }
                return;
            }
            b'L' | b'U' | b'E' => {
                if self.case != Case::Drop {
                    self.case = match letter {
                        b'L' => Case::Lower,
                        b'U' => Case::Upper,
                        _ => Case::Copy,
                    };
                }
                return;
            }
            b'1'..=b'9' => return self.put_group(usize::from(letter - b'0')),
            b'0' => self.number(8, 3).unwrap_or(0) as u8,
            byte => byte,
        };
        self.put(byte);
    }
    /// `?1yes:no` or `?{name}yes:no`, after the question mark.
    fn condition(&mut self) {
        let start = self.at;
        let group = if self.peek() == Some(b'{') {
            let rest = &self.input[start + 1..];
            let close = rest.iter().position(|byte| *byte == b'}');
            close.and_then(|len| {
                self.at = start + len + 2;
                let whole_number = number(&rest[..len], 10, 9).filter(|(_, digits)| *digits == len);
                whole_number.map(|(group, _)| group as usize).or_else(|| self.group_named(&rest[..len]))
            })
        } else {
            self.number(10, 2).map(|group| group as usize)
        };
        let Some(group) = group else {
            self.at = start;
            return self.put(b'?');
        };
        let matched = self.groups.get(group).is_some_and(|group| group.is_some());
        self.in_condition = true;
        self.half(matched);
        self.in_condition = false;
        if self.peek() == Some(b':') {
            self.at += 1;
            self.half(!matched);
        }
    }
    fn half(&mut self, counts: bool) {
        if counts {
            return self.scope();
        }
        let case = std::mem::replace(&mut self.case, Case::Drop);
        self.scope();
        self.case = case;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn replaced(pattern: &str, text: &str, replacement: &str) -> Option<String> {
        let pattern = Pattern::new(pattern.as_bytes()).unwrap_or_else(|error| panic!("{pattern}: {error}"));
        pattern.replace(text.as_bytes(), replacement.as_bytes()).map(|new| String::from_utf8(new).unwrap())
    }
    /// The matches in brackets.
    fn marked(pattern: &str, text: &str) -> String {
        replaced(pattern, text, "[$&]").unwrap_or_else(|| text.into())
    }

    /// What Perl gives, except for the last reference.
    #[test]
    fn patterns_match_as_in_perl() {
        for (pattern, text, expected) in [
            ("a.c", "xabcabc", "x[abc][abc]"),
            (r"^nasc\.nintendowifi\.net$", "nasc.nintendowifi.net", "[nasc.nintendowifi.net]"),
            (r"^nasc\.nintendowifi\.net$", "nascxnintendowifi.net", "nascxnintendowifi.net"),
            ("a|ab|abc", "abc", "[a]bc"),
            ("(?:a|ab)(?:c|bcd)", "abcd", "[abcd]"),
            ("a*", "baac", "[]b[aa][]c[]"),
            ("a+?", "aaa", "[a][a][a]"),
            ("a{2}", "aaaaa", "[aa][aa]a"),
            ("a{2,}", "aaaaa a", "[aaaaa] a"),
            ("a{1,2}?b", "aaab", "a[aab]"),
            ("(ab){2,3}", "abababab", "[ababab]ab"),
            ("a{x", "a{x}", "[a{x]}"),
            ("a{,2", "a{,2}", "[a{,2]}"),
            ("a++a", "aaa", "aaa"),
            ("(?:ab)*+ab", "abab", "abab"),
            ("(?>a|ab)c", "abc", "abc"),
            ("(?:a|ab)c", "abc", "[abc]"),
            ("(a*)*b", "aab", "[aab]"),
            ("(a|b*)*c", "abbc", "[abbc]"),
            (r"(\w)\1", "hello", "he[ll]o"),
            (r"(?<x>\w)\k<x>", "hello", "he[ll]o"),
            (r"(\w)(\w)\g{-1}", "hello", "h[ell]o"),
            (r"(?i)(L)\1", "hello", "he[ll]o"),
            ("a(?=b)", "acab", "ac[a]b"),
            ("a(?!b)", "acab", "[a]cab"),
            ("(?<=a)b", "bab", "ba[b]"),
            ("(?<!a)b", "bab", "[b]ab"),
            (r"\bnin\w*", "xnin nintendo", "xnin [nintendo]"),
            (r"\Bb", "b ab", "b a[b]"),
            (r"\<a|b\>", "aa bb", "[a]a b[b]"),
            ("[a-c]+", "xabcd", "x[abc]d"),
            ("[^a-c]+", "xabcd", "[x]abc[d]"),
            ("[]a]+", "x]a", "x[]a]"),
            ("[^]a]+", "x]a", "[x]]a"),
            ("[a-]+", "b-a", "b[-a]"),
            (r"[\d.]+", "v1.2", "v[1.2]"),
            (r"[\]\-]+", "a]-", "a[]-]"),
            ("[[:alpha:][:digit:]]+", "-a1-", "-[a1]-"),
            ("[[:^alpha:]]+", "a1b", "a[1]b"),
            ("(?i)AbC", "xaBc", "x[aBc]"),
            ("(?i)[a-b]+", "AbC", "[Ab]C"),
            ("(?i:a)b", "Ab AB", "[Ab] AB"),
            ("((?i)a)b", "Ab AB", "[Ab] AB"),
            ("a(?#comment)b", "ab", "[ab]"),
            (r"\Qa.b\E", "a.bb axb", "[a.b]b axb"),
            (r"\x61\x{62}\0143?", "abc", "[abc]"),
            (r"\S+\s", "ab c", "[ab ]c"),
            ("", "ab", "[]a[]b[]"),
            ("a|", "ba", "[]b[a][]"),
            (r"\Aa|a\z", "aaa", "[a]a[a]"),
            // Perl and PCRE fail here.
            (r"(a)?\1b", "b", "[b]"),
        ] {
            assert_eq!(marked(pattern, text), expected, "{pattern} in {text}");
        }
    }

    #[test]
    fn bad_patterns_are_errors() {
        for pattern in [
            "(",
            ")",
            "a)",
            "[",
            "[a",
            "[]",
            "*",
            "+a",
            "a**",
            "a{2}{3}",
            "a{3,2}",
            "}",
            "a{x}",
            r"\",
            r"\1",
            r"(a)\2",
            "[b-a]",
            "[[:nope:]]",
            "(?z)",
            r"\pL",
            "(?<x",
            r"\k<y>",
            r"\x",
            "[[.ab.]]",
        ] {
            assert!(Pattern::new(pattern.as_bytes()).is_err(), "{pattern}");
        }
        assert!(Pattern::new("(".repeat(100_000).as_bytes()).is_err());
    }

    #[test]
    fn replacements_are_written_as_for_boost() {
        let new = |replacement: &str| replaced(r"(?<first>\w+)\.(x)?(\w+)", "<Ab.cd>", replacement).unwrap();
        for (replacement, expected) in [
            ("$1-$3", "<Ab-cd>"),
            (r"\1-\3", "<Ab-cd>"),
            ("$2$9", "<>"),
            ("$1a", "<Aba>"),
            ("${1}0", "<Ab0>"),
            ("$+{first}", "<Ab>"),
            ("$+", "<cd>"),
            ("$&&", "<Ab.cd&>"),
            ("$`$'", "<<>>"),
            ("$$1", "<$1>"),
            ("$x", "<$x>"),
            ("$MATCHx", "<Ab.cdx>"),
            ("${^PREMATCH}${POSTMATCH}", "<<>>"),
            ("$LAST_PAREN_MATCH", "<cd>"),
            ("${MATCH", "<${MATCH>"),
            ("${1", "<${1>"),
            ("a$", "<a$>"),
            // Parentheses and question marks have to be escaped.
            ("(a)b", "<ab>"),
            (r"\(a\)\?", "<(a)?>"),
            ("a)b", "<a>"),
            ("a:b", "<a:b>"),
            ("?1yes:no", "<yes>"),
            ("?2yes:no", "<no>"),
            ("(?1$1:no).net", "<Ab.net>"),
            ("(?2yes).net", "<.net>"),
            ("(?{first}a:b)(?{2}a:b)", "<ab>"),
            ("(?2a:(?1b:c))d", "<bd>"),
            ("(?1a:b:c)", "<a>"),
            ("(?2a:b:c)", "<b:c>"),
            ("a?b", "<a?b>"),
            (r"\U$1\E$1\L$1", "<ABAbab>"),
            (r"\u$3\l$1", "<Cdab>"),
            (r"\x41\x{42}\0103\n", "<ABC\n>"),
            ("a\\", "<a\\>"),
        ] {
            assert_eq!(new(replacement), expected, "{replacement}");
        }
    }

    #[test]
    fn searches_end() {
        let work = || {
            let text = "a".repeat(100_000);
            assert_eq!(replaced("(?:a|a)*b", &text, ""), None);
            assert_eq!(replaced("(a*)*b", &text[..40], ""), None);
            assert_eq!(replaced("^.*$", &text, "x").as_deref(), Some("x"));
            assert!(replaced("a", "a", &"(".repeat(100_000)).is_some());
        };
        std::thread::Builder::new().stack_size(STACK).spawn(work).unwrap().join().unwrap();
    }
}
