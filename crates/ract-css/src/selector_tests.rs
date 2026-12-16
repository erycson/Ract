//! Selector and cascade tests over a small in-memory tree that implements `SelectorElement`.

use aura_layout::{Align, DisplayMode, Style};

use crate::selector_match::{matches_complex, ElementState, MatchEnv, SelectorElement};
use crate::selector_parse::{pack, parse_anb, parse_selector_list, unpack, Comb, Pseudo, PseudoKind, Simple};
use crate::{matches_media_query, CompiledSelector, CssStylesheet};

struct Node {
    tag: String,
    attrs: Vec<(String, String)>,
    parent: Option<usize>,
    children: Vec<usize>,
    text: bool,
    state: ElementState,
}

#[derive(Default)]
struct Tree {
    nodes: Vec<Node>,
}

impl Tree {
    /// Adds a node under `parent`. A `data-n` attribute names it in the test table.
    fn add(&mut self, parent: Option<usize>, tag: &str, attrs: &[(&str, &str)], text: bool) -> usize {
        let index = self.nodes.len();
        self.nodes.push(Node {
            tag: tag.to_string(),
            attrs: attrs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(),
            parent,
            children: Vec::new(),
            text,
            state: ElementState::default(),
        });
        if let Some(p) = parent {
            self.nodes[p].children.push(index);
        }
        index
    }

    fn at(&self, i: usize) -> N<'_> {
        N { tree: self, i }
    }

    fn name_of(&self, i: usize) -> &str {
        self.nodes[i].attrs.iter().find(|(k, _)| k == "data-n").map_or("", |(_, v)| v.as_str())
    }
}

#[derive(Clone, Copy)]
struct N<'a> {
    tree: &'a Tree,
    i: usize,
}

impl SelectorElement for N<'_> {
    fn tag(&self) -> &str {
        &self.tree.nodes[self.i].tag
    }

    fn id(&self) -> Option<&str> {
        self.attr("id")
    }

    fn class_names(&self) -> &str {
        self.attr("class").unwrap_or("")
    }

    fn attr(&self, name: &str) -> Option<&str> {
        self.tree.nodes[self.i].attrs.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str())
    }

    fn parent(&self) -> Option<Self> {
        self.tree.nodes[self.i].parent.map(|i| N { tree: self.tree, i })
    }

    fn prev_sibling(&self) -> Option<Self> {
        let parent = self.tree.nodes[self.i].parent?;
        let siblings = &self.tree.nodes[parent].children;
        let at = siblings.iter().position(|&c| c == self.i)?;
        (at > 0).then(|| N { tree: self.tree, i: siblings[at - 1] })
    }

    fn next_sibling(&self) -> Option<Self> {
        let parent = self.tree.nodes[self.i].parent?;
        let siblings = &self.tree.nodes[parent].children;
        let at = siblings.iter().position(|&c| c == self.i)?;
        siblings.get(at + 1).map(|&i| N { tree: self.tree, i })
    }

    fn first_child(&self) -> Option<Self> {
        self.tree.nodes[self.i].children.first().map(|&i| N { tree: self.tree, i })
    }

    fn state(&self) -> ElementState {
        self.tree.nodes[self.i].state
    }

    fn is_root(&self) -> bool {
        self.tree.nodes[self.i].parent.is_none()
    }

    fn has_text_or_element_children(&self) -> bool {
        let node = &self.tree.nodes[self.i];
        node.text || !node.children.is_empty()
    }

    fn is_same(&self, other: &Self) -> bool {
        std::ptr::eq(self.tree, other.tree) && self.i == other.i
    }
}

/// The page every selector case runs against. Names come from `data-n`, in document order.
///
/// html > body(app dark) > [nav#top.bar > [a1.link.active[href][lang=en-US], a2.link],
///   main.content.wide[dir=rtl] > [section.card[lang=en] > [h1.title, p1.lead, p2, inp, chk, dis, ta, box0.box, box1.box],
///   ul > [li1.item, li2.item.special, li3.item, li4.item], footer.footer.md:flex],
///   hov.hovered (hovered)]
fn page() -> Tree {
    let mut t = Tree::default();
    let html = t.add(None, "html", &[("data-n", "html")], false);
    let body = t.add(Some(html), "body", &[("data-n", "body"), ("class", "app dark")], false);
    let nav = t.add(Some(body), "nav", &[("data-n", "nav"), ("id", "top"), ("class", "bar")], false);
    t.add(Some(nav), "a", &[("data-n", "a1"), ("class", "link active"), ("href", "/x"), ("lang", "en-US")], true);
    t.add(Some(nav), "a", &[("data-n", "a2"), ("class", "link")], true);
    let main = t.add(Some(body), "main", &[("data-n", "main"), ("class", "content wide"), ("dir", "rtl")], false);
    let sec = t.add(Some(main), "section", &[("data-n", "sec"), ("class", "card"), ("lang", "en")], false);
    t.add(Some(sec), "h1", &[("data-n", "h1"), ("class", "title")], true);
    t.add(Some(sec), "p", &[("data-n", "p1"), ("class", "lead")], false);
    t.add(Some(sec), "p", &[("data-n", "p2")], true);
    t.add(Some(sec), "input", &[("data-n", "inp"), ("type", "text"), ("placeholder", "name")], false);
    t.add(Some(sec), "input", &[("data-n", "chk"), ("type", "checkbox"), ("checked", "true")], false);
    t.add(Some(sec), "input", &[("data-n", "dis"), ("type", "TEXT"), ("disabled", "true")], false);
    t.add(Some(sec), "textarea", &[("data-n", "ta"), ("readonly", "true")], false);
    t.add(Some(sec), "div", &[("data-n", "box0"), ("class", "box")], false);
    t.add(Some(sec), "div", &[("data-n", "box1"), ("class", "box")], true);
    let ul = t.add(Some(main), "ul", &[("data-n", "ul")], false);
    t.add(Some(ul), "li", &[("data-n", "li1"), ("class", "item")], true);
    t.add(Some(ul), "li", &[("data-n", "li2"), ("class", "item special")], true);
    t.add(Some(ul), "li", &[("data-n", "li3"), ("class", "item")], true);
    t.add(Some(ul), "li", &[("data-n", "li4"), ("class", "item")], true);
    t.add(Some(main), "footer", &[("data-n", "footer"), ("class", "footer md:flex")], false);
    let hov = t.add(Some(body), "div", &[("data-n", "hov"), ("class", "hovered")], false);
    t.nodes[hov].state = ElementState::HOVER;
    t
}

/// The names of the page's elements that the selector matches, in document order.
fn matching(tree: &Tree, selector: &str) -> Vec<String> {
    let list = parse_selector_list(selector);
    (0..tree.nodes.len())
        .filter(|&i| {
            let node = tree.at(i);
            let env: MatchEnv<'_, N<'_>> = MatchEnv::plain();
            list.iter().any(|complex| matches_complex(&env, &node, complex))
        })
        .map(|i| tree.name_of(i).to_string())
        .collect()
}

#[test]
fn selector_table_matches_expected_elements() {
    let tree = page();
    let cases: &[(&str, &[&str])] = &[
        ("div", &["box0", "box1", "hov"]),
        (".link", &["a1", "a2"]),
        ("a.link.active", &["a1"]),
        ("#top", &["nav"]),
        ("nav a", &["a1", "a2"]),
        ("nav > a", &["a1", "a2"]),
        ("main > section", &["sec"]),
        ("section > h1", &["h1"]),
        (".card .title", &["h1"]),
        (".card > p", &["p1", "p2"]),
        ("p + p", &["p2"]),
        ("p ~ p", &["p2"]),
        ("h1 + p", &["p1"]),
        ("h1 ~ input", &["inp", "chk", "dis"]),
        ("h1 ~ input[type=checkbox]", &["chk"]),
        ("input:checked", &["chk"]),
        ("input:checked + input", &["dis"]),
        ("input:disabled", &["dis"]),
        ("input:enabled", &["inp", "chk"]),
        ("div:disabled", &[]),
        ("input:placeholder-shown", &["inp"]),
        ("textarea:read-only", &["ta"]),
        ("input:read-write", &["inp"]),
        ("a:link", &["a1"]),
        ("a:any-link", &["a1"]),
        ("a:visited", &[]),
        ("a:target", &[]),
        ("li:first-child", &["li1"]),
        ("li:last-child", &["li4"]),
        ("li:only-child", &[]),
        ("li:nth-child(2)", &["li2"]),
        ("li:nth-child(odd)", &["li1", "li3"]),
        ("li:nth-child(even)", &["li2", "li4"]),
        ("li:nth-child(2n+1)", &["li1", "li3"]),
        ("li:nth-child(-n+2)", &["li1", "li2"]),
        ("li:nth-child( 3n + 1 )", &["li1", "li4"]),
        ("li:nth-last-child(1)", &["li4"]),
        ("li:nth-last-child(2)", &["li3"]),
        ("li:nth-child(2 of .special)", &[]),
        ("li:nth-child(1 of .special)", &["li2"]),
        ("li:nth-child(1 of .item)", &["li1"]),
        ("li:nth-last-child(1 of .item)", &["li4"]),
        ("div:first-of-type", &["box0", "hov"]),
        ("div:last-of-type", &["box1", "hov"]),
        ("div:only-of-type", &["hov"]),
        ("p:empty", &["p1"]),
        ("div:empty", &["box0", "hov"]),
        (":root", &["html"]),
        ("html:root", &["html"]),
        ("body:root", &[]),
        ("a:not(.active)", &["a2"]),
        ("a:not([href])", &["a2"]),
        ("li:not(.special)", &["li1", "li3", "li4"]),
        (":is(a, p)", &["a1", "a2", "p1", "p2"]),
        (":where(.item, .link)", &["a1", "a2", "li1", "li2", "li3", "li4"]),
        ("li:is(.special, .x)", &["li2"]),
        ("section:has(> h1)", &["sec"]),
        ("section:has(> ul)", &[]),
        ("main:has(ul)", &["main"]),
        ("div:has(p)", &[]),
        ("body:has(.hovered)", &["body"]),
        ("nav:has(+ main)", &["nav"]),
        ("nav:has(+ body)", &[]),
        ("nav:has(~ main)", &["nav"]),
        ("ul:has(~ footer)", &["ul"]),
        ("li:has(~ li)", &["li1", "li2", "li3"]),
        ("section:has(.title)", &["sec"]),
        ("p:has(+ p)", &["p1"]),
        ("[lang|=en]", &["a1", "sec"]),
        ("[lang|=en-US]", &["a1"]),
        ("[class~=special]", &["li2"]),
        ("[class^=bo]", &["box0", "box1"]),
        ("[class$=ed]", &["hov"]),
        ("[class*=ontent]", &["main"]),
        ("a[href='/x']", &["a1"]),
        ("a[href=\"/x\"]", &["a1"]),
        ("input[type=text i]", &["inp", "dis"]),
        ("input[type=TEXT]", &["dis"]),
        ("input[disabled]", &["dis"]),
        ("input[type=\"checkbox\" i]", &["chk"]),
        ("*.link", &["a1", "a2"]),
        ("li.item.special", &["li2"]),
        ("ul > li + li", &["li2", "li3", "li4"]),
        ("ul li:first-child", &["li1"]),
        ("body > nav ~ main", &["main"]),
        ("nav ~ div", &["hov"]),
        (".md\\:flex", &["footer"]),
        ("div:hover", &["hov"]),
        ("*:hover", &["hov"]),
        ("div:focus", &[]),
        ("li:hover", &[]),
        ("section:not(:hover)", &["sec"]),
        ("p:unknown", &[]),
        ("p:-webkit-autofill", &[]),
        ("li:nth-child()", &[]),
        ("a:not()", &[]),
        ("a:nth-child(n of)", &[]),
        ("a:has()", &[]),
        ("a[href", &[]),
        ("a:lang(en)", &["a1"]),
        ("p:lang(en)", &["p1", "p2"]),
        ("nav:lang(en)", &[]),
        ("main:dir(rtl)", &["main"]),
        ("section:dir(rtl)", &["sec"]),
        ("nav:dir(ltr)", &["nav"]),
        ("section:dir(ltr)", &[]),
    ];
    let mut failures = Vec::new();
    for (selector, want) in cases {
        let got = matching(&tree, selector);
        let want: Vec<String> = want.iter().map(|s| s.to_string()).collect();
        if got != want {
            failures.push(format!("{selector}: got {got:?}, want {want:?}"));
        }
    }
    assert!(failures.is_empty(), "{} selector cases failed:\n{}", failures.len(), failures.join("\n"));
    assert!(cases.len() >= 60, "the table has {} cases", cases.len());
}

#[test]
fn an_plus_b_patterns_parse_and_match() {
    let cases = [
        ("odd", 2, 1),
        ("even", 2, 0),
        ("3", 0, 3),
        ("-n+3", -1, 3),
        ("2n+1", 2, 1),
        ("2n + 1", 2, 1),
        ("+n", 1, 0),
        ("n", 1, 0),
        ("-2n-1", -2, -1),
        ("  - n  +  3 ", -1, 3),
    ];
    for (text, a, b) in cases {
        let nth = parse_anb(text).unwrap_or_else(|| panic!("{text} should parse"));
        assert_eq!((nth.a, nth.b), (a, b), "{text}");
    }
    assert!(parse_anb("2n+").is_none());
    assert!(parse_anb("x").is_none());
    // -n+3 matches the first three positions only.
    let nth = parse_anb("-n+3").unwrap();
    let hits: Vec<i32> = (1..=6).filter(|&p| (nth.a == 0 && p == nth.b) || (nth.a != 0 && (p - nth.b) % nth.a == 0 && (p - nth.b) / nth.a >= 0)).collect();
    assert_eq!(hits, vec![1, 2, 3]);
}

#[test]
fn parsed_shapes_cover_pseudo_elements_and_escapes() {
    let before = parse_selector_list("p::before");
    assert_eq!(before.len(), 1);
    assert_eq!(before[0].pseudo, Some(PseudoKind::Before));
    let legacy = parse_selector_list("p:after");
    assert_eq!(legacy[0].pseudo, Some(PseudoKind::After));
    let placeholder = parse_selector_list("input::-webkit-input-placeholder");
    assert_eq!(placeholder[0].pseudo, Some(PseudoKind::Placeholder));
    let selection = parse_selector_list("p::selection");
    assert_eq!(selection[0].pseudo, Some(PseudoKind::Other));
    assert!(parse_selector_list("::before p").is_empty(), "a pseudo-element must end the selector");
    let escaped = parse_selector_list(".py-2\\.5");
    assert_eq!(escaped.len(), 1);
    assert!(matches!(escaped[0].subject.simples.as_slice(), [Simple::Class(c)] if c == "py-2.5"));
    let descendant = parse_selector_list("a b");
    assert_eq!(descendant[0].rest[0].0, Comb::Descendant);
    let sel_list = parse_selector_list("a, .b ,  #c");
    assert_eq!(sel_list.len(), 3, "a selector list splits at top-level commas");
    let with_commas = parse_selector_list(":is(.a, .b), [x=\"p,q\"]");
    assert_eq!(with_commas.len(), 2, "commas inside parens and quotes do not split");
    let of = parse_selector_list("li:nth-child(2 of .x)");
    assert!(matches!(&of[0].subject.simples[1], Simple::Pseudo(Pseudo::NthChild(_, Some(list))) if list.len() == 1));
}

#[test]
fn specificity_follows_selectors_level_4() {
    let spec = |sel: &str| {
        let list = parse_selector_list(sel);
        assert_eq!(list.len(), 1, "{sel}");
        unpack(list[0].specificity)
    };
    assert_eq!(spec("#a .b div"), (1, 1, 1));
    assert_eq!(spec("a:is(.x, #y)"), (1, 0, 1), ":is takes its most specific argument");
    assert_eq!(spec("a:where(#y)"), (0, 0, 1), ":where is zero");
    assert_eq!(spec(".a:not(.a, #b)"), (1, 1, 0), ":not takes its most specific argument");
    assert_eq!(spec("li:nth-child(2 of .x)"), (0, 2, 1), "nth-child of S adds S");
    assert_eq!(spec("p::before"), (0, 0, 2), "a pseudo-element counts as a type");
    assert_eq!(spec("*"), (0, 0, 0));
    assert_eq!(spec("a[href]"), (0, 1, 1));
    assert_eq!(spec("p:has(> #x)"), (1, 0, 1));
    assert!(pack(1, 0, 0) > pack(0, 1023, 1023), "ids outrank any number of classes");
}

/// Index of the page element whose `data-n` is `name`.
fn named(tree: &Tree, name: &str) -> usize {
    (0..tree.nodes.len()).find(|&i| tree.name_of(i) == name).expect("a named element of the page")
}

fn gap_of(sheet: &CssStylesheet, tree: &Tree, name: &str) -> f32 {
    let i = (0..tree.nodes.len()).find(|&i| tree.name_of(i) == name).expect("named node");
    sheet.resolve_element(&tree.at(i), Style::default()).gap
}

/// Elements that repeat a locals chain share its scope, and a chain with other locals still gets its own variables.
#[test]
fn elements_that_share_a_locals_chain_share_its_scope() {
    let mut tree = Tree::default();
    let alpha = tree.add(None, "div", &[("class", "alpha")], false);
    let a = tree.add(Some(alpha), "div", &[("class", "box")], false);
    let c = tree.add(Some(alpha), "div", &[("class", "box")], false);
    let beta = tree.add(None, "div", &[("class", "beta")], false);
    let b = tree.add(Some(beta), "div", &[("class", "box")], false);
    let sheet = CssStylesheet::parse(".alpha { --accent: 3px; } .beta { --accent: 9px; } .box { gap: var(--accent); }");
    let gap = |i: usize| sheet.resolve_element(&tree.at(i), Style::default()).gap;
    assert_eq!(gap(a), 3.0);
    assert_eq!(gap(b), 9.0, "another chain gets its own variables");
    assert_eq!(gap(c), 3.0, "a sibling on the same chain takes the shared scope");
    assert_eq!(gap(a), 3.0, "a repeat of the first element is unchanged");
}

#[test]
fn id_rule_beats_a_later_class_rule() {
    let tree = page();
    let sheet = CssStylesheet::parse("#top { gap: 8px; } .bar { gap: 2px; }");
    assert_eq!(gap_of(&sheet, &tree, "nav"), 8.0);
    let reversed = CssStylesheet::parse(".bar { gap: 2px; } #top { gap: 8px; }");
    assert_eq!(gap_of(&reversed, &tree, "nav"), 8.0);
}

#[test]
fn a_later_rule_of_equal_specificity_wins() {
    let tree = page();
    let sheet = CssStylesheet::parse(".link { gap: 1px; } .active { gap: 2px; }");
    assert_eq!(gap_of(&sheet, &tree, "a1"), 2.0);
    let reversed = CssStylesheet::parse(".active { gap: 2px; } .link { gap: 1px; }");
    assert_eq!(gap_of(&reversed, &tree, "a1"), 1.0, "the later rule, .link, wins");
}

#[test]
fn where_loses_to_a_type_selector_whatever_the_order() {
    let tree = page();
    let first = CssStylesheet::parse(":where(.box) { gap: 2px; } div { gap: 1px; }");
    assert_eq!(gap_of(&first, &tree, "box0"), 1.0);
    let last = CssStylesheet::parse("div { gap: 1px; } :where(.box) { gap: 2px; }");
    assert_eq!(gap_of(&last, &tree, "box0"), 1.0);
}

#[test]
fn important_beats_a_more_specific_normal_rule() {
    let tree = page();
    let sheet = CssStylesheet::parse(".bar { gap: 3px !important; } #top { gap: 8px; }");
    assert_eq!(gap_of(&sheet, &tree, "nav"), 3.0);
}

#[test]
fn unlayered_rules_beat_layered_ones_and_later_layers_beat_earlier() {
    let tree = page();
    let unlayered = CssStylesheet::parse("@layer a { .bar { gap: 1px; } } .bar { gap: 2px; }");
    assert_eq!(gap_of(&unlayered, &tree, "nav"), 2.0);
    let layered_wins_important = CssStylesheet::parse("@layer a { .bar { gap: 1px !important; } } .bar { gap: 2px; }");
    assert_eq!(gap_of(&layered_wins_important, &tree, "nav"), 1.0);
    let later_layer = CssStylesheet::parse("@layer a, b; @layer a { .bar { gap: 1px; } } @layer b { .bar { gap: 2px; } }");
    assert_eq!(gap_of(&later_layer, &tree, "nav"), 2.0);
    let earlier_important = CssStylesheet::parse(
        "@layer a, b; @layer a { .bar { gap: 1px !important; } } @layer b { .bar { gap: 2px !important; } }",
    );
    assert_eq!(gap_of(&earlier_important, &tree, "nav"), 1.0, "important declarations reverse layer order");
}

#[test]
fn a_rule_right_after_a_layer_statement_is_kept() {
    let tree = page();
    let sheet = CssStylesheet::parse("@layer a, b;\n.bar { gap: 4px; }");
    assert_eq!(gap_of(&sheet, &tree, "nav"), 4.0);
}

#[test]
fn media_queries_follow_the_viewport_and_resizes() {
    let tree = page();
    let css = ":root { --gap: 2px; } @media (max-width: 600px) { :root { --gap: 9px; } } .bar { gap: var(--gap); }";
    let mut sheet = CssStylesheet::parse_at(css, (1280.0, 800.0));
    assert_eq!(gap_of(&sheet, &tree, "nav"), 2.0);
    sheet.set_viewport((500.0, 800.0));
    assert_eq!(gap_of(&sheet, &tree, "nav"), 9.0, "a :root var inside a width query follows the resize");
    // A resize that keeps the breakpoint on the same side keeps the answer.
    sheet.set_viewport((420.0, 700.0));
    assert_eq!(gap_of(&sheet, &tree, "nav"), 9.0);
    sheet.set_viewport((1280.0, 800.0));
    assert_eq!(gap_of(&sheet, &tree, "nav"), 2.0);
}

#[test]
fn a_resize_reparses_only_when_a_media_query_changes_its_answer() {
    let css = "@media (max-width: 600px) { .bar { gap: 9px; } }";
    let sheet = CssStylesheet::parse_at(css, (1280.0, 800.0));
    assert!(!sheet.viewport_changes_rules((1200.0, 700.0)), "no query changes its answer");
    assert!(sheet.viewport_changes_rules((500.0, 800.0)), "the breakpoint is crossed");
    assert!(!sheet.viewport_changes_rules((1280.0, 800.0)), "the same size changes nothing");
}

#[test]
fn media_features_answer_for_a_desktop_with_a_mouse() {
    let vp = (1280.0, 800.0);
    let yes = [
        "",
        "all",
        "screen",
        "not print",
        "only screen and (min-width: 768px)",
        "(hover)",
        "(hover: hover) and (pointer: fine)",
        "(prefers-reduced-motion: no-preference)",
        "not (forced-colors)",
        "(prefers-color-scheme: light)",
        "(orientation: landscape)",
        "screen and (orientation: landscape)",
        "(min-width:30em)",
        "(max-height: 900px)",
        "print, (min-width: 1px)",
        "(-webkit-min-device-pixel-ratio:0)",
        "not all and (monochrome)",
    ];
    for q in yes {
        assert!(matches_media_query(q, vp), "should match: {q}");
    }
    let no = [
        "print",
        "not screen",
        "tv",
        "(unknown-feature: 1)",
        "(prefers-reduced-motion: reduce)",
        "(prefers-reduced-motion)",
        "(prefers-contrast: more)",
        "(forced-colors: active)",
        "(forced-colors)",
        "(hover: none)",
        "(pointer: coarse)",
        "(hover:none),(pointer:coarse)",
        "(prefers-color-scheme: dark)",
        "(max-width: 700px)",
        "(max-height: 700px)",
        "(orientation: portrait)",
        "screen and (prefers-color-scheme:dark) and (prefers-contrast:more)",
    ];
    for q in no {
        assert!(!matches_media_query(q, vp), "should not match: {q}");
    }
    assert!(matches_media_query("(orientation: portrait)", (600.0, 800.0)));
    assert!(matches_media_query("(max-width: 900px)", (800.0, 600.0)));
}

#[test]
fn reduced_motion_rule_does_not_apply_to_a_normal_desktop() {
    let tree = page();
    let sheet = CssStylesheet::parse("@media (prefers-reduced-motion: reduce) { .bar { gap: 9px !important; } } .bar { gap: 5px; }");
    assert_eq!(gap_of(&sheet, &tree, "nav"), 5.0);
}

#[test]
fn hover_variant_forces_the_state_on_one_element_only() {
    let tree = page();
    let sheet = CssStylesheet::parse("div:hover { gap: 5px; } section:hover .box { gap: 6px; }");
    let box0 = tree.at(named(&tree, "box0"));
    assert_eq!(sheet.resolve_element(&box0, Style::default()).gap, 0.0, "a plain resolve does not hover");
    // The forced state lands on box0 itself. Its ancestor section is not forced, so the descendant rule stays out.
    let variant = sheet.resolve_state(&box0, &Style::default(), ElementState::HOVER).expect("a hover rule matches");
    assert_eq!(variant.gap, 5.0);
    // A forced state that no hover rule names gives no variant, so the normal style stands.
    assert!(sheet.resolve_state(&tree.at(named(&tree, "p1")), &Style::default(), ElementState::HOVER).is_none());
}

#[test]
fn within_hover_variant_applies_only_while_an_ancestor_is_hovered() {
    let tree = page();
    // The card is the anchor. box0 takes the card rule from above, but its own `:hover` needs box0 itself.
    let sheet = CssStylesheet::parse(".card:hover .box { gap: 6px; } .box:hover { flex-grow: 2; }");
    let box0 = tree.at(named(&tree, "box0"));
    let base = sheet.resolve_element(&box0, Style::default());
    let hover = sheet.resolve_hover(&box0, &base);
    let within = hover.within.expect("the card rule reaches box0 from above");
    assert_eq!((within.gap, within.flex_grow), (6.0, 0.0), "only the card is hovered, so .box:hover stays out");
    let hovered = hover.hovered.expect("box0 names its own hover");
    assert_eq!((hovered.gap, hovered.flex_grow), (6.0, 2.0), "box0 hovered takes both rules");
    assert!(!hover.anchor, "box0 is no card");

    let card = tree.at(named(&tree, "sec"));
    let card_hover = sheet.resolve_hover(&card, &sheet.resolve_element(&card, Style::default()));
    assert!(card_hover.anchor, "the card matches the anchor .card:hover");
    assert!(card_hover.hovered.is_none() && card_hover.within.is_none(), "no rule styles the card itself");

    // A sheet with no ancestor rule keeps the within variant and the anchor out, and still has the own hover.
    let plain = CssStylesheet::parse(".box:hover { flex-grow: 2; }").resolve_hover(&box0, &base);
    assert!(plain.within.is_none() && !plain.anchor);
    assert!(plain.hovered.is_some());
}

#[test]
fn unknown_and_never_matching_selectors_do_not_style_anything() {
    let tree = page();
    let sheet = CssStylesheet::parse("p:unknown { gap: 7px; } a:visited { gap: 7px; } p::selection { gap: 7px; }");
    for name in ["p1", "a1", "p2"] {
        assert_eq!(gap_of(&sheet, &tree, name), 0.0, "{name}");
    }
}

#[test]
fn a_pseudo_element_rule_styles_only_the_pseudo_element() {
    let tree = page();
    let sheet = CssStylesheet::parse(r#"p::before { content: ""; gap: 7px; }"#);
    let style = sheet.resolve_element(&tree.at(named(&tree, "p1")), Style::default());
    assert_eq!(style.gap, 0.0, "the element keeps its own style");
    assert_eq!(style.before_style.as_ref().map(|s| s.gap), Some(7.0));
}

#[test]
fn ancestor_scoped_custom_properties_reach_descendants() {
    let tree = page();
    let css = ".bar { --gapv: 11px; } .link { gap: var(--gapv); }";
    let sheet = CssStylesheet::parse(css);
    assert_eq!(gap_of(&sheet, &tree, "a1"), 11.0, "a1 is inside nav, which declares the variable");
}

/// Distinct class names in the stylesheet, in order of first appearance.
fn bundle_classes(css: &str) -> Vec<String> {
    let mut seen: std::collections::HashSet<&str> = std::collections::HashSet::new();
    let mut out = Vec::new();
    let bytes = css.as_bytes();
    for i in 0..bytes.len() {
        if bytes[i] != b'.' || !bytes.get(i + 1).is_some_and(|b| b.is_ascii_alphabetic()) {
            continue;
        }
        let end = css[i + 1..]
            .find(|c: char| !(c.is_ascii_alphanumeric() || c == '-' || c == '_'))
            .map_or(css.len(), |e| i + 1 + e);
        let name = &css[i + 1..end];
        if seen.insert(name) {
            out.push(name.to_string());
        }
    }
    out
}

/// Element bundle benchmark: 3000 elements, 12 deep, each with two bundle classes, resolved in one pass
/// repeated. Ignored by default; run with
/// `cargo test -p ract-css --release --target-dir target-wt -- --ignored --nocapture resolve_benchmark`.
#[test]
#[ignore]
fn resolve_benchmark_on_element_bundle() {
    let css = std::fs::read_to_string("D:/projetos/ract/apps/element-web/apps/web/dist-ract/bundle.css")
        .expect("the element bundle css");
    let started = std::time::Instant::now();
    let sheet = CssStylesheet::parse(&css);
    eprintln!("parse: {:?} for {} rules", started.elapsed(), sheet.rules.len());
    let classes = bundle_classes(&css);
    let mut tree = Tree::default();
    let tags = ["div", "span", "a", "button", "li"];
    let mut count = 0;
    while count < 3000 {
        let mut parent = None;
        for depth in 0..12 {
            let first = &classes[(count * 7 + depth * 3) % classes.len()];
            let second = &classes[(count * 13 + depth * 5 + 1) % classes.len()];
            let class = format!("{first} {second}");
            parent = Some(tree.add(parent, tags[(count + depth) % tags.len()], &[("class", class.as_str())], false));
            count += 1;
        }
    }
    const PASSES: usize = 20;
    let started = std::time::Instant::now();
    let mut checksum = 0.0f32;
    for _ in 0..PASSES {
        for i in 0..tree.nodes.len() {
            checksum += sheet.resolve_element(&tree.at(i), Style::default()).gap;
        }
    }
    let per_element = started.elapsed() / (PASSES * tree.nodes.len()) as u32;
    eprintln!("resolve: {per_element:?} per element over {} elements (checksum {checksum})", tree.nodes.len());
    let started = std::time::Instant::now();
    let mut hover_variants = 0usize;
    for _ in 0..PASSES {
        for i in 0..tree.nodes.len() {
            let el = tree.at(i);
            let base = sheet.resolve_element(&el, Style::default());
            hover_variants += sheet.resolve_state(&el, &base, ElementState::HOVER).is_some() as usize;
        }
    }
    let pair = started.elapsed() / (PASSES * tree.nodes.len()) as u32;
    eprintln!("resolve + hover: {pair:?} per element (hover variants {hover_variants})");
}

/// The JS runtime's selector table from ract-dom's tests, over the same markup with the Rust engine. Counts exclude
/// the root, as querySelectorAll does. runtime.js is unchanged. The one entry where they disagree is
/// `div:nth-child(2)`: the second div is the second child, so CSS gives 1 where the JS table expects 0.
#[test]
fn js_selector_table_agrees_with_the_rust_engine() {
    let mut tree = Tree::default();
    let html = tree.add(None, "html", &[], false);
    let body = tree.add(Some(html), "body", &[], false);
    let root = tree.add(Some(body), "section", &[("data-n", "root"), ("class", "root")], false);
    tree.add(Some(root), "div", &[("data-n", "a"), ("class", "a")], false);
    tree.add(Some(root), "div", &[("data-n", "b"), ("class", "b hit")], false);
    let span = tree.add(Some(root), "span", &[("data-n", "c"), ("class", "c")], false);
    tree.add(Some(span), "i", &[("data-n", "i")], false);
    let cases: &[(&str, usize)] = &[
        ("section > div", 2), (".a + .b", 1), (".a ~ span", 1), ("div:first-child", 1),
        ("div:not(.a)", 1), ("[class^=a]", 1), ("[class$=hit]", 1), ("[class*=c]", 1),
        ("[class~=b]", 1), ("[class=\"a\"]", 1), ("[class='a']", 1), ("[class^=\"a\"]", 1), ("[class^='b']", 1),
        (".root > *", 3), ("span:last-child", 1), ("div:last-child", 0),
        ("i:only-child", 1), ("section span i", 1), ("div:hover", 0), ("div:nth-child(2)", 1),
        ("div, span", 3),
    ];
    let mut failures = Vec::new();
    for (selector, want) in cases {
        let got = matching(&tree, selector).iter().filter(|name| !matches!(name.as_str(), "root" | "")).count();
        if got != *want {
            failures.push(format!("{selector}: got {got}, want {want}"));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}


#[test]
fn background_color_leaves_a_background_image_painted() {
    let mut tree = Tree::default();
    let scope = tree.add(None, "div", &[("class", "scope"), ("data-n", "scope")], false);
    tree.add(Some(scope), "div", &[("class", "grad paint"), ("data-n", "dots")], false);
    // The gradient reads its colours from an ancestor's custom properties, so its declaration is applied in the
    // scope pass, after the rule that sets the background colour has been read.
    let sheet = CssStylesheet::parse(
        ".scope { --c: #d9d9d9; --d: #f2f2f2; } .grad { background-image: radial-gradient(var(--c) 1px, #000000 1px); } .paint { background-color: var(--d); }",
    );
    let style = sheet.resolve_element(&tree.at(named(&tree, "dots")), Style::default());
    assert_eq!(style.gradients.len(), 1, "a background-color rule does not remove the gradient");
    assert_eq!(style.background_color, aura_layout::Color::hex("#f2f2f2"));
}

#[test]
fn compiled_selector_names_the_attributes_its_match_reads() {
    let names: std::collections::HashSet<String> =
        CompiledSelector::new("input:disabled, .card[data-x], #main:nth-child(2)").attr_names().into_iter().collect();
    for name in ["class", "id", "disabled", "data-x"] {
        assert!(names.contains(name), "{name} is read by the match");
    }
}

#[test]
fn an_unclosed_quote_in_stray_text_ends_at_its_line() {
    // Stray prose with an apostrophe between two rules: its damage stays on its line, and the rule after it still applies.
    let sheet = CssStylesheet::parse(".a { gap: 1px }\n} it's stray\n.c { gap: 9px }\n.d { gap: 7px; content: 'x' }");
    let mut tree = Tree::default();
    let d = tree.add(None, "div", &[("class", "d")], false);
    assert_eq!(sheet.resolve_element(&tree.at(d), Style::default()).gap, 7.0, "the rule after the stray text still applies");
}

/// The gap of every element of the page, in document order, under `css`.
fn gaps_under(css: &str) -> Vec<f32> {
    let tree = page();
    let sheet = CssStylesheet::parse(css);
    (0..tree.nodes.len()).map(|i| sheet.resolve_element(&tree.at(i), Style::default()).gap).collect()
}

/// A nested sheet styles the page exactly as its flattened spelling does, and the rule it tests is not vacuous.
fn assert_nests_as(nested: &str, flat: &str) {
    let gaps = gaps_under(nested);
    assert_eq!(gaps, gaps_under(flat), "{nested} should style like {flat}");
    assert!(gaps.iter().any(|g| *g != 0.0), "{flat} should style some element of the page");
}

#[test]
fn a_nested_rule_without_an_ampersand_is_a_descendant() {
    assert_nests_as(".content { .title { gap: 4px } }", ".content .title { gap: 4px }");
    assert_nests_as(".content { .card .title { gap: 4px } }", ".content .card .title { gap: 4px }");
}

#[test]
fn an_ampersand_suffix_joins_the_parent_compound() {
    assert_nests_as(".item { &.special { gap: 7px } }", ".item.special { gap: 7px }");
    assert_nests_as(".item { &:first-child { gap: 7px } }", ".item:first-child { gap: 7px }");
}

#[test]
fn an_ampersand_in_the_middle_or_at_the_end_is_replaced_in_place() {
    assert_nests_as(".card { .content & .title { gap: 4px } }", ".content .card .title { gap: 4px }");
    assert_nests_as(".title { .card & { gap: 2px } }", ".card .title { gap: 2px }");
}

#[test]
fn a_leading_combinator_is_relative_to_the_parent() {
    assert_nests_as(".card { > .title { gap: 3px } }", ".card > .title { gap: 3px }");
    assert_nests_as(".lead { + p { gap: 5px } }", ".lead + p { gap: 5px }");
    assert_nests_as(".lead { ~ p { gap: 5px } }", ".lead ~ p { gap: 5px }");
}

#[test]
fn nesting_works_to_any_depth() {
    assert_nests_as(".content { .card { .title { gap: 4px } } }", ".content .card .title { gap: 4px }");
    assert_nests_as(".content { .card { & > .title { gap: 4px } } }", ".content .card > .title { gap: 4px }");
}

#[test]
fn a_parent_list_is_wrapped_in_is_and_takes_its_most_specific_part() {
    // `:is(.card, #top) .title` has the specificity of its most specific part, `#top .title` (1,1,0). So it beats the
    // flat `.card .title:first-child` (0,3,0), which would win if the nested rule kept only the `.card` part (0,2,0).
    let tree = page();
    let sheet = CssStylesheet::parse(".card, #top { .title { gap: 9px } } .card .title:first-child { gap: 2px }");
    assert_eq!(sheet.resolve_element(&tree.at(named(&tree, "h1")), Style::default()).gap, 9.0);
    assert_nests_as(".card, .content { .title { gap: 4px } }", ":is(.card, .content) .title { gap: 4px }");
}

#[test]
fn declarations_stay_with_their_rule_and_keep_source_order() {
    // The nested rule's declarations do not reach `.card`, and `.card` keeps the declarations around it.
    let tree = page();
    let sheet = CssStylesheet::parse(".card { .title { gap: 4px } }");
    assert_eq!(sheet.resolve_element(&tree.at(named(&tree, "sec")), Style::default()).gap, 0.0);
    assert_eq!(sheet.resolve_element(&tree.at(named(&tree, "h1")), Style::default()).gap, 4.0);
    assert_nests_as(".card { .title { gap: 4px } gap: 1px; }", ".card .title { gap: 4px } .card { gap: 1px; }");
    assert_nests_as(".card { .title { gap: 4px } gap: 1px }", ".card .title { gap: 4px } .card { gap: 1px }");
    assert_eq!(gap_of(&CssStylesheet::parse(".card { gap: 3px; & { gap: 2px } }"), &tree, "sec"), 2.0);
    assert_eq!(gap_of(&CssStylesheet::parse(".card { & { gap: 2px } gap: 3px; }"), &tree, "sec"), 3.0);
}

#[test]
fn heroic_sidebar_nesting_leaves_the_sidebar_alone() {
    // The rules of Heroic's sidebar: the align-self and the inner sizes belong to `.currentDownload`, not `.Sidebar`.
    let css = "
.Sidebar {
  .currentDownload {
    font-size: 14px;
    align-self: end;
    .full-size { display: flex; }
    &:hover .gameTitle { color: #ff0000; }
  }
}
#root:has(.HelpContent.open) {
  & a { pointer-events: none; }
  .HelpContent a { pointer-events: all; }
}";
    let mut tree = Tree::default();
    let root = tree.add(None, "div", &[("data-n", "root"), ("id", "root")], false);
    let sidebar = tree.add(Some(root), "aside", &[("data-n", "sidebar"), ("class", "Sidebar")], false);
    let current = tree.add(Some(sidebar), "div", &[("data-n", "current"), ("class", "currentDownload")], false);
    let full = tree.add(Some(current), "div", &[("data-n", "full"), ("class", "full-size")], false);
    let sheet = CssStylesheet::parse(css);
    assert_eq!(sheet.resolve_element(&tree.at(sidebar), Style::default()).align_self, None);
    let current_style = sheet.resolve_element(&tree.at(current), Style::default());
    assert_eq!(current_style.align_self, Some(Align::End));
    assert_eq!(current_style.font_size, 14.0);
    assert_eq!(sheet.resolve_element(&tree.at(full), Style::default()).display, DisplayMode::Flex);
}

#[test]
fn a_nested_media_query_follows_the_viewport() {
    let tree = page();
    let mut sheet = CssStylesheet::parse(".card { @media (min-width: 1000px) { gap: 5px } }");
    assert_eq!(gap_of(&sheet, &tree, "sec"), 5.0, "the page is 1280px wide");
    sheet.set_viewport((500.0, 800.0));
    assert_eq!(gap_of(&sheet, &tree, "sec"), 0.0, "at 500px the query no longer matches");
    sheet.set_viewport((1280.0, 800.0));
    assert_eq!(gap_of(&sheet, &tree, "sec"), 5.0);
    assert_nests_as(
        ".card { @media (min-width: 1000px) { gap: 5px } }",
        "@media (min-width: 1000px) { .card { gap: 5px } }",
    );
}

#[test]
fn a_nested_rule_inside_a_nested_media_query_takes_both_conditions() {
    let tree = page();
    let css = ".content { @media (max-width: 500px) { .title { gap: 3px } } }";
    assert_eq!(gap_of(&CssStylesheet::parse(css), &tree, "h1"), 0.0, "the page is wider than 500px");
    let mut narrow = CssStylesheet::parse(css);
    narrow.set_viewport((500.0, 800.0));
    assert_eq!(gap_of(&narrow, &tree, "h1"), 3.0);
}

#[test]
fn a_nested_layer_ranks_its_declarations_like_a_layer_block() {
    let tree = page();
    let layered = CssStylesheet::parse(".card { @layer base { gap: 5px } } .card { gap: 1px }");
    assert_eq!(gap_of(&layered, &tree, "sec"), 1.0, "unlayered beats a layer");
    assert_nests_as(".card { @layer base { gap: 5px } }", "@layer base { .card { gap: 5px } }");
}

#[test]
fn nested_supports_and_container_rules_do_not_apply_as_at_the_top_level() {
    let tree = page();
    let sheet = CssStylesheet::parse(
        ".card { @container (min-width: 10px) { gap: 5px } @supports (display: grid) { gap: 6px } gap: 2px }",
    );
    assert_eq!(gap_of(&sheet, &tree, "sec"), 2.0, "only the declaration outside the unknown at-rules applies");
    let top = CssStylesheet::parse("@container (min-width: 10px) { .card { gap: 5px } }");
    assert_eq!(gap_of(&top, &tree, "sec"), 0.0);
}

#[test]
fn keyframe_steps_and_font_faces_are_not_nested_rules() {
    let tree = page();
    let sheet = CssStylesheet::parse(
        "@keyframes grow { from { gap: 1px } to { gap: 9px } } \
         @font-face { font-family: Brand; src: url(brand.woff2); } .card { gap: 2px }",
    );
    assert_eq!(gap_of(&sheet, &tree, "sec"), 2.0, "the from and to steps do not style the page");
    assert_eq!(sheet.keyframes["grow"].style.gap, 9.0);
    assert_eq!(sheet.font_faces.len(), 1);
    assert_eq!(sheet.font_faces[0].family, "Brand");
}

#[test]
fn a_selector_list_naming_the_root_sets_the_page_font_through_a_var_fallback() {
    let sheet = CssStylesheet::parse(r#"html,body,button,input{font-family:var(--font-family,"Inter Variable", -apple-system, Arial)}"#);
    assert_eq!(sheet.primary_font_family.as_deref(), Some("Inter Variable, Arial"));
}

#[test]
fn a_font_face_keeps_a_data_url_whose_media_type_has_a_semicolon() {
    let sheet = CssStylesheet::parse("@font-face { font-family: 'Outfit'; src: url(data:font/woff2;base64,AAEC) format('woff2'); }");
    assert_eq!(sheet.font_faces.len(), 1);
    assert_eq!(sheet.font_faces[0].src, "data:font/woff2;base64,AAEC");
}

#[test]
fn font_face_unicode_range_decides_which_faces_cover_a_character() {
    let sheet = CssStylesheet::parse(
        "@font-face { font-family: Inter; src: url(latin.woff2); unicode-range: U+0000-00FF, U+0131, U+2000-206F; } \
         @font-face { font-family: Inter; src: url(cyrillic.woff2); unicode-range: u+0400-045f, U+0301; } \
         @font-face { font-family: Inter; src: url(greek.woff2); unicode-range: u+1f?? } \
         @font-face { font-family: Icons; src: url(icons.woff2); } \
         @font-face { font-family: Odd; src: url(odd.woff2); unicode-range: bogus }",
    );
    let covering = |src: &str, ch: char| sheet.font_faces.iter().find(|f| f.src == src).unwrap().covers(ch);
    assert!(covering("latin.woff2", 'A'), "basic Latin is inside U+0000-00FF");
    assert!(covering("latin.woff2", '\u{2014}'), "a range end is inclusive");
    assert!(!covering("cyrillic.woff2", 'A'), "a Cyrillic subset does not cover Latin");
    assert!(covering("cyrillic.woff2", '\u{0416}'), "a Cyrillic letter is inside U+0400-045F");
    assert!(!covering("greek.woff2", 'A'), "U+1F?? is a wildcard for U+1F00-U+1FFF");
    assert!(covering("icons.woff2", 'A'), "a face with no unicode-range covers every character");
    assert!(covering("odd.woff2", 'A'), "a unicode-range that does not parse covers every character");
}

#[test]
fn body_font_shorthand_names_the_primary_family() {
    let sheet = CssStylesheet::parse(
        ":root { --sans: \"Inter\", sans-serif; } body { color: red; font: 400 15px/1.5 var(--sans)!important; }",
    );
    assert_eq!(sheet.primary_font_family.as_deref(), Some("Inter"));
}

#[test]
fn a_link_with_href_is_underlined_until_an_author_rule_turns_it_off() {
    let mut tree = Tree::default();
    let root = tree.add(None, "div", &[], false);
    tree.add(Some(root), "a", &[("data-n", "link"), ("href", "https://example.com/")], false);
    tree.add(Some(root), "a", &[("data-n", "anchor")], false);
    let underlined = |css: &str, name: &str| {
        let sheet = CssStylesheet::parse(css);
        sheet.resolve_element(&tree.at(named(&tree, name)), Style::default()).text_underline
    };
    assert!(underlined("", "link"), "the user-agent sheet underlines a link");
    assert!(!underlined("", "anchor"), "an a without href keeps its own look");
    assert!(!underlined("a[href] { text-decoration: none }", "link"), "an author none beats the user-agent underline");
}

#[test]
fn an_em_margin_resolves_against_an_inline_font_size_when_one_is_given() {
    let mut tree = Tree::default();
    let root = tree.add(None, "div", &[], false);
    tree.add(Some(root), "h1", &[("data-n", "title")], false);
    let sheet = CssStylesheet::parse("");
    let title = tree.at(named(&tree, "title"));
    let base = Style { font_size: 13.0, ..Style::default() };
    // The user-agent sheet's 2em is 26px under a 13px parent, so its 0.67em margin is in that size.
    let sheet_sized = sheet.resolve_element(&title, base.clone());
    assert_eq!(sheet_sized.font_size, 26.0);
    assert_eq!(sheet_sized.margin.top, aura_layout::Val::Px(0.67 * 26.0));
    // An inline 40px is the final size, so the margin is 0.67em of it, as a browser gives it.
    let inline_sized = sheet.resolve_element_sized(&title, base, Some(40.0));
    assert_eq!(inline_sized.font_size, 40.0);
    assert_eq!(inline_sized.margin.top, aura_layout::Val::Px(0.67 * 40.0));
}
