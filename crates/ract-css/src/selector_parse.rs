//! Parses a selector list into complex selectors, once, at stylesheet parse time.
//!
//! Identifiers and strings are unescaped as they are read, so `.md\:flex` is the class `md:flex`, and `#id` inside
//! an attribute is never an id. A selector that does not parse, or names a pseudo-class this engine does not know,
//! is dropped: it never matches.

use serde::{Deserialize, Serialize};

use crate::selector_match::ElementState;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum Comb {
    Descendant,
    Child,
    Adjacent,
    General,
}

/// The pseudo-element a complex selector targets. `Other` (`::selection`, `::-webkit-scrollbar`, ...) styles nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum PseudoKind {
    Before,
    After,
    Placeholder,
    Other,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct Compound {
    pub simples: Vec<Simple>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) enum Simple {
    /// A lowercase type name. The universal selector adds no simple.
    Type(String),
    Id(String),
    Class(String),
    Attr(AttrSel),
    Pseudo(Pseudo),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum AttrOp {
    Exists,
    Equals,
    Includes,
    DashMatch,
    Prefix,
    Suffix,
    Substring,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct AttrSel {
    pub name: String,
    pub op: AttrOp,
    pub value: String,
    pub case_insensitive: bool,
}

/// An `An+B` pattern.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Nth {
    pub a: i32,
    pub b: i32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) enum Pseudo {
    /// `:nth-child(An+B [of S])`. The optional list is `S`.
    NthChild(Nth, Option<Vec<Complex>>),
    NthLastChild(Nth, Option<Vec<Complex>>),
    NthOfType(Nth),
    NthLastOfType(Nth),
    OnlyChild,
    OnlyOfType,
    Empty,
    Root,
    /// `:visited` and `:target`: valid, and never matched.
    Never,
    Not(Vec<Complex>),
    Is(Vec<Complex>),
    Where(Vec<Complex>),
    /// Relative selectors: each entry has its leading combinator, which is a descendant when none is written.
    Has(Vec<(Comb, Complex)>),
    Hover,
    Active,
    Focus,
    FocusWithin,
    Checked,
    Disabled,
    Enabled,
    PlaceholderShown,
    AnyLink,
    ReadOnly,
    ReadWrite,
    Required,
    Optional,
    Indeterminate,
    /// `:lang(a, b)`: each language tag, lowercase.
    Lang(Vec<String>),
    /// `:dir(ltr)` is false and `:dir(rtl)` is true.
    Dir(bool),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct Complex {
    /// The rightmost compound, which the element itself must match.
    pub subject: Compound,
    /// Right to left. Each entry relates the element matched so far to the compound on its left.
    pub rest: Vec<(Comb, Compound)>,
    pub pseudo: Option<PseudoKind>,
    /// Packed with [`pack`]: ids, then classes and attributes, then types.
    pub specificity: u32,
}

/// Packs (ids, classes, types) into one number that orders like the Selectors specificity tuple.
pub(crate) fn pack(ids: u32, classes: u32, types: u32) -> u32 {
    (ids.min(1023) << 20) | (classes.min(1023) << 10) | types.min(1023)
}

pub(crate) fn unpack(packed: u32) -> (u32, u32, u32) {
    ((packed >> 20) & 1023, (packed >> 10) & 1023, packed & 1023)
}

type Spec = (u32, u32, u32);

fn add(a: Spec, b: Spec) -> Spec {
    (a.0 + b.0, a.1 + b.1, a.2 + b.2)
}

fn max_spec<'a>(list: impl Iterator<Item = &'a Complex>) -> Spec {
    list.map(|c| unpack(c.specificity)).max().unwrap_or((0, 0, 0))
}

fn simple_spec(simple: &Simple) -> Spec {
    match simple {
        Simple::Id(_) => (1, 0, 0),
        Simple::Class(_) | Simple::Attr(_) => (0, 1, 0),
        Simple::Type(_) => (0, 0, 1),
        Simple::Pseudo(pseudo) => pseudo_spec(pseudo),
    }
}

fn pseudo_spec(pseudo: &Pseudo) -> Spec {
    match pseudo {
        Pseudo::Where(_) => (0, 0, 0),
        Pseudo::Is(list) | Pseudo::Not(list) => max_spec(list.iter()),
        Pseudo::Has(list) => max_spec(list.iter().map(|(_, complex)| complex)),
        Pseudo::NthChild(_, of) | Pseudo::NthLastChild(_, of) => {
            add((0, 1, 0), of.as_deref().map_or((0, 0, 0), |list| max_spec(list.iter())))
        }
        _ => (0, 1, 0),
    }
}

fn compound_spec(compound: &Compound) -> Spec {
    compound.simples.iter().fold((0, 0, 0), |acc, simple| add(acc, simple_spec(simple)))
}

/// Parses a selector list. Selectors that fail to parse are left out.
pub(crate) fn parse_selector_list(text: &str) -> Vec<Complex> {
    Parser::new(text).list(false, false).unwrap_or_default()
}

/// Whether the selector names a state pseudo-class (hover, focus, ...) anywhere, so its match can depend on it.
pub(crate) fn state_deps(complex: &Complex) -> ElementState {
    let mut deps = ElementState::default();
    let compounds = std::iter::once(&complex.subject).chain(complex.rest.iter().map(|(_, compound)| compound));
    for compound in compounds {
        for simple in &compound.simples {
            if let Simple::Pseudo(pseudo) = simple {
                deps = deps | pseudo_deps(pseudo);
            }
        }
    }
    deps
}

fn pseudo_deps(pseudo: &Pseudo) -> ElementState {
    let fold = |list: &[Complex]| list.iter().fold(ElementState::default(), |acc, c| acc | state_deps(c));
    match pseudo {
        Pseudo::Hover => ElementState::HOVER,
        Pseudo::Active => ElementState::ACTIVE,
        Pseudo::Focus => ElementState::FOCUS,
        Pseudo::FocusWithin => ElementState::FOCUS_WITHIN | ElementState::FOCUS,
        Pseudo::Not(list) | Pseudo::Is(list) | Pseudo::Where(list) => fold(list),
        Pseudo::NthChild(_, Some(list)) | Pseudo::NthLastChild(_, Some(list)) => fold(list),
        Pseudo::Has(list) => list.iter().fold(ElementState::default(), |acc, (_, c)| acc | state_deps(c)),
        _ => ElementState::default(),
    }
}

type Parsed<T> = Result<T, ()>;

struct Parser {
    chars: Vec<char>,
    pos: usize,
}

impl Parser {
    fn new(text: &str) -> Self {
        Self { chars: text.chars().collect(), pos: 0 }
    }

    fn peek(&self) -> Option<char> {
        self.chars.get(self.pos).copied()
    }

    fn peek_at(&self, offset: usize) -> Option<char> {
        self.chars.get(self.pos + offset).copied()
    }

    fn bump(&mut self) -> Option<char> {
        let c = self.peek();
        if c.is_some() {
            self.pos += 1;
        }
        c
    }

    fn expect(&mut self, want: char) -> Parsed<()> {
        if self.peek() == Some(want) {
            self.pos += 1;
            Ok(())
        } else {
            Err(())
        }
    }

    fn skip_ws(&mut self) -> bool {
        let start = self.pos;
        while self.peek().is_some_and(|c| c.is_ascii_whitespace()) {
            self.pos += 1;
        }
        self.pos > start
    }

    /// A comma-separated list. Inside `:not` and `:has` (`strict`) any bad item fails the list; elsewhere bad items
    /// are dropped. A nested list ends before its `)`.
    fn list(&mut self, nested: bool, strict: bool) -> Parsed<Vec<Complex>> {
        let mut out = Vec::new();
        loop {
            self.skip_ws();
            let item = self.complex(nested);
            self.skip_ws();
            let ends_cleanly = matches!(self.peek(), None | Some(','))
                || (nested && self.peek() == Some(')'));
            match item {
                Ok(complex) if ends_cleanly => out.push(complex),
                _ if strict => return Err(()),
                _ => self.skip_item(nested),
            }
            match self.peek() {
                Some(',') => self.pos += 1,
                _ => return Ok(out),
            }
        }
    }

    /// Skips the rest of a bad item, up to the next top-level comma, or to a nested list's `)`.
    fn skip_item(&mut self, nested: bool) {
        let mut depth = 0usize;
        while let Some(c) = self.peek() {
            match c {
                '\\' => {
                    self.pos = (self.pos + 2).min(self.chars.len());
                    continue;
                }
                '"' | '\'' => {
                    self.pos += 1;
                    let _ = self.string_body(c);
                    continue;
                }
                '(' | '[' => depth += 1,
                ')' | ']' if depth > 0 => depth -= 1,
                ')' if nested => return,
                ',' if depth == 0 => return,
                _ => {}
            }
            self.pos += 1;
        }
    }

    fn complex(&mut self, nested: bool) -> Parsed<Complex> {
        let (mut last, mut last_pseudo) = self.compound()?;
        let mut lefts: Vec<(Comb, Compound)> = Vec::new();
        loop {
            let had_ws = self.skip_ws();
            let comb = match self.peek() {
                None | Some(',') => break,
                Some(')') if nested => break,
                Some(c @ ('>' | '+' | '~')) => {
                    self.pos += 1;
                    self.skip_ws();
                    match c {
                        '>' => Comb::Child,
                        '+' => Comb::Adjacent,
                        _ => Comb::General,
                    }
                }
                Some(_) if had_ws => Comb::Descendant,
                Some(_) => return Err(()),
            };
            // A pseudo-element ends the selector, so nothing can follow it.
            if last_pseudo.is_some() {
                return Err(());
            }
            let (next, pseudo) = self.compound()?;
            lefts.push((comb, last));
            last = next;
            last_pseudo = pseudo;
        }
        let rest: Vec<(Comb, Compound)> = lefts.into_iter().rev().collect();
        let mut spec = compound_spec(&last);
        for (_, compound) in &rest {
            spec = add(spec, compound_spec(compound));
        }
        if last_pseudo.is_some() {
            spec = add(spec, (0, 0, 1));
        }
        Ok(Complex {
            subject: last,
            rest,
            pseudo: last_pseudo,
            specificity: pack(spec.0, spec.1, spec.2),
        })
    }

    fn compound(&mut self) -> Parsed<(Compound, Option<PseudoKind>)> {
        let mut simples = Vec::new();
        let mut any = false;
        let mut pseudo = None;
        match self.peek() {
            Some('*') => {
                self.pos += 1;
                any = true;
            }
            Some(c) if is_name_start(c) || c == '\\' => {
                let name = self.read_name(false)?;
                simples.push(Simple::Type(name.to_ascii_lowercase()));
                any = true;
            }
            _ => {}
        }
        while let Some(c) = self.peek() {
            match c {
                '#' => {
                    self.pos += 1;
                    simples.push(Simple::Id(self.read_name(true)?));
                }
                '.' => {
                    self.pos += 1;
                    simples.push(Simple::Class(self.read_name(false)?));
                }
                '[' => {
                    self.pos += 1;
                    simples.push(Simple::Attr(self.attribute()?));
                }
                ':' => {
                    self.pos += 1;
                    let element = self.peek() == Some(':');
                    if element {
                        self.pos += 1;
                    }
                    let name = self.read_name(false)?.to_ascii_lowercase();
                    let open = self.peek() == Some('(');
                    // Legacy single-colon forms of the first pseudo-elements are pseudo-elements too.
                    if element || (!open && matches!(name.as_str(), "before" | "after" | "first-line" | "first-letter")) {
                        if pseudo.is_some() {
                            return Err(());
                        }
                        pseudo = Some(pseudo_element_kind(&name));
                        any = true;
                        if open {
                            self.pos += 1;
                            self.raw_args()?;
                        }
                        break;
                    }
                    simples.push(Simple::Pseudo(self.pseudo_class(&name)?));
                }
                _ => break,
            }
            any = true;
        }
        if !any {
            return Err(());
        }
        // Pushed one at a time, so the list holds room for four; the sheet keeps every compound for its lifetime.
        simples.shrink_to_fit();
        Ok((Compound { simples }, pseudo))
    }

    fn pseudo_class(&mut self, name: &str) -> Parsed<Pseudo> {
        if self.peek() == Some('(') {
            self.pos += 1;
            return match name {
                "not" => {
                    let list = self.list(true, true)?;
                    self.expect(')')?;
                    if list.is_empty() || list.iter().any(|c| c.pseudo.is_some()) {
                        return Err(());
                    }
                    Ok(Pseudo::Not(list))
                }
                "is" | "matches" | "-webkit-any" | "-moz-any" => {
                    let list = self.list(true, false)?;
                    self.expect(')')?;
                    Ok(Pseudo::Is(list))
                }
                "where" => {
                    let list = self.list(true, false)?;
                    self.expect(')')?;
                    Ok(Pseudo::Where(list))
                }
                "has" => {
                    let list = self.relative_list()?;
                    self.expect(')')?;
                    Ok(Pseudo::Has(list))
                }
                "nth-child" | "nth-last-child" => {
                    let raw = self.raw_args()?;
                    let (nth, of) = parse_nth_args(&raw).ok_or(())?;
                    Ok(if name == "nth-child" {
                        Pseudo::NthChild(nth, of)
                    } else {
                        Pseudo::NthLastChild(nth, of)
                    })
                }
                "nth-of-type" | "nth-last-of-type" => {
                    let raw = self.raw_args()?;
                    let nth = parse_anb(&raw).ok_or(())?;
                    Ok(if name == "nth-of-type" {
                        Pseudo::NthOfType(nth)
                    } else {
                        Pseudo::NthLastOfType(nth)
                    })
                }
                "lang" => {
                    let raw = self.raw_args()?;
                    let mut tags = Vec::new();
                    for part in raw.split(',') {
                        let tag = part.trim().trim_matches(|c| c == '"' || c == '\'').to_ascii_lowercase();
                        if tag.is_empty() {
                            return Err(());
                        }
                        tags.push(tag);
                    }
                    Ok(Pseudo::Lang(tags))
                }
                "dir" => {
                    let raw = self.raw_args()?;
                    match raw.trim().to_ascii_lowercase().as_str() {
                        "ltr" => Ok(Pseudo::Dir(false)),
                        "rtl" => Ok(Pseudo::Dir(true)),
                        _ => Err(()),
                    }
                }
                _ => Err(()),
            };
        }
        Ok(match name {
            "first-child" => Pseudo::NthChild(Nth { a: 0, b: 1 }, None),
            "last-child" => Pseudo::NthLastChild(Nth { a: 0, b: 1 }, None),
            "only-child" => Pseudo::OnlyChild,
            "first-of-type" => Pseudo::NthOfType(Nth { a: 0, b: 1 }),
            "last-of-type" => Pseudo::NthLastOfType(Nth { a: 0, b: 1 }),
            "only-of-type" => Pseudo::OnlyOfType,
            "empty" => Pseudo::Empty,
            "root" => Pseudo::Root,
            "hover" => Pseudo::Hover,
            "active" => Pseudo::Active,
            "focus" | "focus-visible" => Pseudo::Focus,
            "focus-within" => Pseudo::FocusWithin,
            "checked" => Pseudo::Checked,
            "disabled" => Pseudo::Disabled,
            "enabled" => Pseudo::Enabled,
            "placeholder-shown" => Pseudo::PlaceholderShown,
            "link" | "any-link" => Pseudo::AnyLink,
            "visited" | "target" => Pseudo::Never,
            "read-only" => Pseudo::ReadOnly,
            "read-write" => Pseudo::ReadWrite,
            "required" => Pseudo::Required,
            "optional" => Pseudo::Optional,
            "indeterminate" => Pseudo::Indeterminate,
            _ => return Err(()),
        })
    }

    /// The items of `:has(...)`, each with its leading combinator.
    fn relative_list(&mut self) -> Parsed<Vec<(Comb, Complex)>> {
        let mut out = Vec::new();
        loop {
            self.skip_ws();
            let comb = match self.peek() {
                Some('>') => Comb::Child,
                Some('+') => Comb::Adjacent,
                Some('~') => Comb::General,
                _ => Comb::Descendant,
            };
            if comb != Comb::Descendant {
                self.pos += 1;
            }
            self.skip_ws();
            let complex = self.complex(true)?;
            if complex.pseudo.is_some() {
                return Err(());
            }
            out.push((comb, complex));
            if self.peek() == Some(',') {
                self.pos += 1;
            } else {
                return Ok(out);
            }
        }
    }

    /// The text up to the `)` that closes a functional pseudo, which is consumed.
    fn raw_args(&mut self) -> Parsed<String> {
        let start = self.pos;
        let mut depth = 0usize;
        while let Some(c) = self.peek() {
            match c {
                '\\' => {
                    self.pos = (self.pos + 2).min(self.chars.len());
                    continue;
                }
                '"' | '\'' => {
                    self.pos += 1;
                    self.string_body(c)?;
                    continue;
                }
                '(' => depth += 1,
                ')' if depth == 0 => {
                    let text: String = self.chars[start..self.pos].iter().collect();
                    self.pos += 1;
                    return Ok(text);
                }
                ')' => depth -= 1,
                _ => {}
            }
            self.pos += 1;
        }
        Err(())
    }

    fn attribute(&mut self) -> Parsed<AttrSel> {
        self.skip_ws();
        let name = self.read_name(false)?.to_ascii_lowercase();
        self.skip_ws();
        let op = match self.peek() {
            Some(']') => {
                self.pos += 1;
                return Ok(AttrSel { name, op: AttrOp::Exists, value: String::new(), case_insensitive: false });
            }
            Some('=') => {
                self.pos += 1;
                AttrOp::Equals
            }
            Some(c) if self.peek_at(1) == Some('=') => {
                let op = match c {
                    '~' => AttrOp::Includes,
                    '|' => AttrOp::DashMatch,
                    '^' => AttrOp::Prefix,
                    '$' => AttrOp::Suffix,
                    '*' => AttrOp::Substring,
                    _ => return Err(()),
                };
                self.pos += 2;
                op
            }
            _ => return Err(()),
        };
        self.skip_ws();
        let value = match self.peek() {
            Some(quote @ ('"' | '\'')) => {
                self.pos += 1;
                self.string_body(quote)?
            }
            _ => {
                let mut value = String::new();
                while let Some(c) = self.peek() {
                    if c.is_ascii_whitespace() || c == ']' {
                        break;
                    }
                    if c == '\\' {
                        self.pos += 1;
                        value.push(self.escape()?);
                    } else {
                        value.push(c);
                        self.pos += 1;
                    }
                }
                if value.is_empty() {
                    return Err(());
                }
                value
            }
        };
        self.skip_ws();
        let mut case_insensitive = false;
        if let Some(flag @ ('i' | 'I' | 's' | 'S')) = self.peek() {
            case_insensitive = flag == 'i' || flag == 'I';
            self.pos += 1;
            self.skip_ws();
        }
        self.expect(']')?;
        Ok(AttrSel { name, op, value, case_insensitive })
    }

    /// A quoted string's body, after the opening quote, through the closing one.
    fn string_body(&mut self, quote: char) -> Parsed<String> {
        let mut out = String::new();
        loop {
            match self.bump() {
                None => return Err(()),
                Some(c) if c == quote => return Ok(out),
                Some('\\') => {
                    if self.peek() == Some('\n') {
                        self.pos += 1;
                        continue;
                    }
                    out.push(self.escape()?);
                }
                Some(c) => out.push(c),
            }
        }
    }

    /// An escape's value, after its backslash: one to six hex digits with an optional space, or the character itself.
    fn escape(&mut self) -> Parsed<char> {
        let mut hex = String::new();
        while hex.len() < 6 {
            match self.peek() {
                Some(c) if c.is_ascii_hexdigit() => {
                    hex.push(c);
                    self.pos += 1;
                }
                _ => break,
            }
        }
        if !hex.is_empty() {
            if self.peek().is_some_and(|c| c.is_ascii_whitespace()) {
                self.pos += 1;
            }
            let code = u32::from_str_radix(&hex, 16).map_err(|_| ())?;
            return Ok(match char::from_u32(code) {
                Some(c) if code != 0 => c,
                _ => '\u{FFFD}',
            });
        }
        match self.bump() {
            Some(c) if c != '\n' => Ok(c),
            _ => Err(()),
        }
    }

    /// A CSS identifier. A leading digit is allowed only for ids, which may start with one.
    fn read_name(&mut self, digit_ok: bool) -> Parsed<String> {
        let mut out = String::new();
        while let Some(c) = self.peek() {
            if c == '\\' {
                self.pos += 1;
                out.push(self.escape()?);
                continue;
            }
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' || !c.is_ascii() {
                if out.is_empty() && !digit_ok && c.is_ascii_digit() {
                    return Err(());
                }
                out.push(c);
                self.pos += 1;
            } else {
                break;
            }
        }
        if out.is_empty() {
            Err(())
        } else {
            Ok(out)
        }
    }
}

fn is_name_start(c: char) -> bool {
    c.is_ascii_alphabetic() || c == '_' || c == '-' || !c.is_ascii()
}

fn pseudo_element_kind(name: &str) -> PseudoKind {
    match name {
        "before" => PseudoKind::Before,
        "after" => PseudoKind::After,
        "placeholder" | "-webkit-input-placeholder" | "-moz-placeholder" | "-ms-input-placeholder" => {
            PseudoKind::Placeholder
        }
        _ => PseudoKind::Other,
    }
}

/// Parses the arguments of `nth-child`: an `An+B` pattern, then an optional `of S`.
fn parse_nth_args(raw: &str) -> Option<(Nth, Option<Vec<Complex>>)> {
    let bytes = raw.as_bytes();
    let of_at = (1..bytes.len().saturating_sub(2)).find(|&i| {
        bytes[i - 1].is_ascii_whitespace()
            && bytes[i..i + 2].eq_ignore_ascii_case(b"of")
            && bytes[i + 2].is_ascii_whitespace()
    });
    match of_at {
        Some(at) => {
            let nth = parse_anb(&raw[..at])?;
            let list = Parser::new(&raw[at + 2..]).list(false, true).ok()?;
            if list.is_empty() {
                return None;
            }
            Some((nth, Some(list)))
        }
        None => Some((parse_anb(raw)?, None)),
    }
}

/// Parses `An+B`, `odd`, `even` or a plain integer, with optional whitespace.
pub(crate) fn parse_anb(text: &str) -> Option<Nth> {
    let s: String = text.chars().filter(|c| !c.is_whitespace()).collect::<String>().to_ascii_lowercase();
    match s.as_str() {
        "odd" => return Some(Nth { a: 2, b: 1 }),
        "even" => return Some(Nth { a: 2, b: 0 }),
        _ => {}
    }
    match s.find('n') {
        Some(n_at) => {
            let a = match &s[..n_at] {
                "" | "+" => 1,
                "-" => -1,
                digits => digits.parse::<i32>().ok()?,
            };
            let rest = &s[n_at + 1..];
            let b = if rest.is_empty() { 0 } else { rest.parse::<i32>().ok()? };
            Some(Nth { a, b })
        }
        None => s.parse::<i32>().ok().map(|b| Nth { a: 0, b }),
    }
}
