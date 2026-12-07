//! The examples of the upstream specifications (`specs/upstream`), rendered
//! to HTML as the specifications' reference renderers do, match their
//! expected HTML, but for the examples a dialect rule
//! (`docs/specs/dialect/*.md`) names as reading otherwise, such as
//! "CommonMark example 12" or "GFM example 198".
//!
//! `UPSTREAM_SHOW=N` prints the first N unexplained differences.

use markdown_core::ast::{Destination, Flow, Kind, Node, Status};
use markdown_core::session::{
    Base, DialectProfile, Feature, FeatureSet, ProfileBuilder, ProfileChoice, Session,
};
use std::{collections::BTreeSet, collections::HashMap, env, fs, path::Path};

const FENCE: &str = "````````````````````````````````";

struct Example {
    number: usize,
    line: usize,
    /// The extension the example belongs to, if any.
    extension: Option<String>,
    markdown: String,
    html: String,
}

/// The examples of a specification text, numbered as the specification
/// numbers them.
fn load(text: &str) -> Vec<Example> {
    let mut examples = vec![];
    let mut state = 0;
    let mut extension = None;
    let mut start = 0;
    let mut markdown = String::new();
    let mut html = String::new();
    for (index, line) in text.split('\n').enumerate() {
        if let Some(rest) = line
            .strip_prefix(FENCE)
            .and_then(|r| r.strip_prefix(" example"))
        {
            state = 1;
            start = index + 1;
            extension = rest.split_whitespace().next().map(str::to_string);
        } else if line == FENCE && state != 0 {
            examples.push(Example {
                number: examples.len() + 1,
                line: start,
                extension: extension.take(),
                markdown: markdown.replace('\u{2192}', "\t"),
                html: html.replace('\u{2192}', "\t"),
            });
            markdown.clear();
            html.clear();
            state = 0;
        } else if state != 0 && line == "." {
            state = 2;
        } else if state == 1 {
            markdown.push_str(line);
            markdown.push('\n');
        } else if state == 2 {
            html.push_str(line);
            html.push('\n');
        }
    }
    examples
}

/// An HTML renderer of the canonical AST that writes what the reference
/// renderers (commonmark.js, cmark-gfm) write for the same tree.
struct Html<'a> {
    out: String,
    /// The first definition of each label, in document order.
    references: HashMap<&'a str, (&'a Destination, Option<&'a str>)>,
    /// GFM's tag filter on raw HTML.
    filter: bool,
    source: &'a str,
    /// Whether the node in hand is inline content.
    inline: bool,
}

const FILTERED: [&str; 9] = [
    "title",
    "textarea",
    "style",
    "xmp",
    "iframe",
    "noembed",
    "noframes",
    "script",
    "plaintext",
];

fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for char in text.chars() {
        match char {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            _ => out.push(char),
        }
    }
    out
}

/// A destination as commonmark.js writes it: percent-encoded outside the
/// URI's reserved and unreserved characters, keeping valid escapes.
fn encode(url: &str) -> String {
    const SAFE: &[u8] = b";/?:@&=+$,-_.!~*'()#";
    let bytes = url.as_bytes();
    let mut out = String::new();
    let mut index = 0;
    while index < bytes.len() {
        let byte = bytes[index];
        if byte == b'%'
            && index + 2 < bytes.len()
            && bytes[index + 1].is_ascii_hexdigit()
            && bytes[index + 2].is_ascii_hexdigit()
        {
            out.push_str(&url[index..index + 3]);
            index += 3;
            continue;
        }
        if byte.is_ascii_alphanumeric() || SAFE.contains(&byte) {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
        index += 1;
    }
    escape(&out)
}

impl<'a> Html<'a> {
    fn new(document: &'a Node, source: &'a str, filter: bool) -> Html<'a> {
        let mut references = HashMap::new();
        let mut stack = vec![document];
        while let Some(node) = stack.pop() {
            if let Kind::Reference { label, dest, title } = &node.kind {
                references
                    .entry(label.as_str())
                    .or_insert((dest, title.as_deref()));
            }
            stack.extend(node.owned().into_iter().rev());
        }
        Html {
            out: String::new(),
            references,
            filter,
            source,
            inline: false,
        }
    }

    fn cr(&mut self) {
        if !self.out.is_empty() && !self.out.ends_with('\n') {
            self.out.push('\n');
        }
    }

    fn raw(&mut self, literal: &str) {
        if !self.filter {
            self.out.push_str(literal);
            return;
        }
        let mut rest = literal;
        while let Some(at) = rest.find('<') {
            self.out.push_str(&rest[..at]);
            let tail = &rest[at + 1..];
            let name = tail.strip_prefix('/').unwrap_or(tail);
            let filtered = FILTERED.iter().any(|tag| {
                name.len() >= tag.len()
                    && name[..tag.len()].eq_ignore_ascii_case(tag)
                    && name[tag.len()..]
                        .chars()
                        .next()
                        .is_none_or(|c| c.is_ascii_whitespace() || c == '>' || c == '/')
            });
            self.out.push_str(if filtered { "&lt;" } else { "<" });
            rest = tail;
        }
        self.out.push_str(rest);
    }

    /// A destination and title, resolving a reference.
    fn resolve(&self, dest: &'a Destination, title: Option<&'a str>) -> (String, Option<&'a str>) {
        match dest {
            Destination::Url(url) => (encode(url), title),
            Destination::Cross { path, anchor } => (
                encode(&match anchor {
                    Some(anchor) => format!("{path}#{anchor}"),
                    None => path.clone(),
                }),
                title,
            ),
            Destination::Reference(label) => match self.references.get(label.as_str()) {
                Some((dest, title)) => self.resolve(dest, *title),
                None => (String::new(), None),
            },
        }
    }

    /// Inline content.
    fn text(&mut self, nodes: &'a [Node]) {
        let inline = std::mem::replace(&mut self.inline, true);
        self.all(nodes, false);
        self.inline = inline;
    }

    fn all(&mut self, nodes: &'a [Node], tight: bool) {
        for node in nodes {
            self.node(node, tight);
        }
    }

    /// `tight` tells a paragraph it is a tight list item's.
    fn node(&mut self, node: &'a Node, tight: bool) {
        match &node.kind {
            Kind::Document { content, .. } => self.all(content, false),
            Kind::Paragraph { content } => {
                if tight {
                    self.text(content);
                } else {
                    self.cr();
                    self.out.push_str("<p>");
                    self.text(content);
                    self.out.push_str("</p>");
                    self.cr();
                }
            }
            Kind::Callout { title, content, .. } => {
                self.cr();
                self.out.push_str("<blockquote>");
                self.cr();
                if let Some(title) = title {
                    self.out.push_str("<p>");
                    self.text(title);
                    self.out.push_str("</p>");
                    self.cr();
                }
                self.all(content, false);
                self.cr();
                self.out.push_str("</blockquote>");
                self.cr();
            }
            Kind::Heading { level, content } => {
                self.cr();
                self.out.push_str(&format!("<h{level}>"));
                self.text(content);
                self.out.push_str(&format!("</h{level}>"));
                self.cr();
            }
            Kind::ThematicBreak => {
                self.cr();
                self.out.push_str("<hr />");
                self.cr();
            }
            Kind::List {
                start,
                tight,
                items,
                ..
            } => {
                self.cr();
                match start {
                    None => self.out.push_str("<ul>"),
                    Some(1) => self.out.push_str("<ol>"),
                    Some(start) => self.out.push_str(&format!("<ol start=\"{start}\">")),
                }
                self.cr();
                self.all(items, *tight);
                self.cr();
                self.out
                    .push_str(if start.is_none() { "</ul>" } else { "</ol>" });
                self.cr();
            }
            Kind::ListItem { status, content } => {
                self.out.push_str("<li>");
                match status {
                    None => {}
                    Some(Status::Open) => self
                        .out
                        .push_str("<input disabled=\"\" type=\"checkbox\"> "),
                    Some(_) => self
                        .out
                        .push_str("<input checked=\"\" disabled=\"\" type=\"checkbox\"> "),
                }
                self.all(content, tight);
                self.out.push_str("</li>");
                self.cr();
            }
            Kind::CodeBlock {
                language, literal, ..
            } => {
                self.cr();
                match language {
                    Some(language) => self.out.push_str(&format!(
                        "<pre><code class=\"language-{}\">",
                        escape(language)
                    )),
                    None => self.out.push_str("<pre><code>"),
                }
                self.out.push_str(&escape(literal));
                self.out.push_str("</code></pre>");
                self.cr();
            }
            Kind::HtmlBlock { literal } => {
                self.cr();
                self.raw(literal);
                self.cr();
            }
            Kind::FormulaBlock { literal } => {
                self.cr();
                self.out
                    .push_str(&format!("<div class=\"math\">{}</div>", escape(literal)));
                self.cr();
            }
            Kind::Table {
                columns,
                head,
                content,
            } => {
                self.cr();
                self.out.push_str("<table>\n<thead>\n");
                for row in head {
                    self.row(row, columns, "th");
                }
                self.out.push_str("</thead>\n");
                if !content.is_empty() {
                    self.out.push_str("<tbody>\n");
                    for row in content {
                        self.row(row, columns, "td");
                    }
                    self.out.push_str("</tbody>\n");
                }
                self.out.push_str("</table>");
                self.cr();
            }
            Kind::Text { literal } => self.out.push_str(&escape(literal)),
            Kind::SoftBreak => self.out.push('\n'),
            Kind::LineBreak => self.out.push_str("<br />\n"),
            Kind::Code { literal } => self
                .out
                .push_str(&format!("<code>{}</code>", escape(literal))),
            Kind::Html { literal } => self.raw(literal),
            Kind::Emphasis { content } => self.wrap("em", content),
            Kind::Strong { content } => self.wrap("strong", content),
            Kind::Strikethrough { content } => self.wrap("del", content),
            Kind::Mark { content } => self.wrap("mark", content),
            Kind::Insertion { content } => self.wrap("ins", content),
            Kind::Span { content } => self.wrap("span", content),
            Kind::Superscript { content } => self.wrap("sup", content),
            Kind::Subscript { content } => self.wrap("sub", content),
            Kind::Link {
                dest,
                title,
                content,
            } => {
                let (href, title) = self.resolve(dest, title.as_deref());
                self.out.push_str(&format!("<a href=\"{href}\""));
                if let Some(title) = title {
                    self.out.push_str(&format!(" title=\"{}\"", escape(title)));
                }
                self.out.push('>');
                self.all(content, false);
                self.out.push_str("</a>");
            }
            Kind::Embed {
                dest,
                title,
                content,
                ..
            } => {
                let (src, title) = self.resolve(dest, title.as_deref());
                let mut alt = String::new();
                plain(content, &mut alt);
                self.out
                    .push_str(&format!("<img src=\"{src}\" alt=\"{}\"", escape(&alt)));
                if let Some(title) = title {
                    self.out.push_str(&format!(" title=\"{}\"", escape(title)));
                }
                self.out.push_str(" />");
            }
            Kind::CrossLink { dest, label } | Kind::CrossEmbed { dest, label, .. } => {
                let (href, _) = self.resolve(dest, None);
                self.out.push_str(&format!(
                    "<a href=\"{href}\">{}</a>",
                    escape(label.as_deref().unwrap_or_default())
                ));
            }
            // An HTML comment is raw HTML upstream, a comment here: it
            // writes its source as raw HTML does, a block one its lines.
            Kind::Comment { .. } if self.source[node.start()..].starts_with("<!--") => {
                if self.inline {
                    self.raw(&self.source[node.start()..node.end()]);
                } else {
                    let line = self.source[..node.start()].trim_end_matches([' ', '\t']);
                    let start = if line.is_empty() || line.ends_with(['\n', '\r']) {
                        line.len()
                    } else {
                        node.start()
                    };
                    let end = self.source[node.end()..]
                        .find(['\n', '\r'])
                        .map_or(self.source.len(), |at| node.end() + at);
                    self.cr();
                    self.raw(&self.source[start..end]);
                    self.cr();
                }
            }
            Kind::Comment { .. } | Kind::Reference { .. } | Kind::Metadata { .. } => {}
            Kind::Formula { literal, .. } => self
                .out
                .push_str(&format!("<span class=\"math\">{}</span>", escape(literal))),
            Kind::Topic { name } => self.out.push_str(&format!("#{}", escape(name))),
            _ => {
                // The rest of the dialect has no upstream rendering; its
                // examples differ whatever is written here.
                self.out
                    .push_str(&format!("<!--{:?}-->", std::mem::discriminant(&node.kind)));
            }
        }
    }

    fn wrap(&mut self, tag: &str, content: &'a [Node]) {
        self.out.push_str(&format!("<{tag}>"));
        self.all(content, false);
        self.out.push_str(&format!("</{tag}>"));
    }

    fn row(&mut self, row: &'a Node, columns: &[Flow], tag: &str) {
        let Kind::TableRow { cells } = &row.kind else {
            return;
        };
        self.out.push_str("<tr>\n");
        for (index, cell) in cells.iter().enumerate() {
            let flow = match columns.get(index) {
                Some(Flow::Left) => " align=\"left\"",
                Some(Flow::Center) => " align=\"center\"",
                Some(Flow::Right) => " align=\"right\"",
                _ => "",
            };
            self.out.push_str(&format!("<{tag}{flow}>"));
            if let Kind::TableCell { content } = &cell.kind {
                self.text(content);
            }
            self.out.push_str(&format!("</{tag}>\n"));
        }
        self.out.push_str("</tr>\n");
    }
}

/// An image description as plain text, as the reference renderers write
/// an `alt`.
fn plain(nodes: &[Node], out: &mut String) {
    for node in nodes {
        match &node.kind {
            Kind::Text { literal } | Kind::Code { literal } => out.push_str(literal),
            Kind::SoftBreak | Kind::LineBreak => out.push('\n'),
            Kind::Html { .. } => {}
            _ => plain(&node.owned().into_iter().cloned().collect::<Vec<_>>(), out),
        }
    }
}

/// The document of `markdown` under `profile`, or as `markdown_core::parse`
/// reads it.
fn read(markdown: &str, profile: Option<&DialectProfile>) -> Node {
    match profile {
        Some(profile) => Session::open(markdown, profile.clone())
            .expect("expected a session")
            .snapshot()
            .materialize_ast(),
        None => markdown_core::parse(markdown),
    }
}

fn render(markdown: &str, filter: bool, profile: Option<&DialectProfile>) -> String {
    let document = read(markdown, profile);
    let mut html = Html::new(&document, markdown, filter);
    html.node(&document, false);
    html.cr();
    if html.out == "\n" {
        html.out.clear();
    }
    html.out
}

/// The examples the dialect modules name as reading otherwise, by suite.
fn named(root: &Path) -> BTreeSet<(String, usize)> {
    let mut named = BTreeSet::new();
    let directory = root.join("docs/specs/dialect");
    for entry in fs::read_dir(&directory).expect("expected the dialect modules") {
        let path = entry.expect("expected a module").path();
        if path.extension().is_none_or(|e| e != "md") {
            continue;
        }
        let text = fs::read_to_string(&path).expect("expected a module");
        let words: Vec<&str> = text
            .split(|c: char| c.is_whitespace() || c == '(' || c == ')')
            .filter(|w| !w.is_empty())
            .collect();
        for (at, word) in words.iter().enumerate() {
            let suite = match *word {
                "CommonMark" => "commonmark",
                "GFM" => "gfm",
                _ => continue,
            };
            if !words.get(at + 1).is_some_and(|w| w.starts_with("example")) {
                continue;
            }
            // "CommonMark example 12", "CommonMark examples 12, 13 and 14".
            for word in &words[at + 2..] {
                let token = word.trim_end_matches([',', '.', ';', ':']);
                if let Ok(number) = token.parse::<usize>() {
                    named.insert((suite.to_string(), number));
                } else if *word != "and" {
                    break;
                }
            }
        }
    }
    named
}

/// The examples of `suite` that do not render as the specification says,
/// with how many there are and how many do.
fn differences(
    root: &Path,
    suite: &str,
    profile: Option<&DialectProfile>,
    show: &mut usize,
    named: &BTreeSet<(String, usize)>,
) -> (BTreeSet<(String, usize)>, usize, usize) {
    let text = fs::read_to_string(root.join(format!("specs/upstream/{suite}/spec.txt")))
        .expect("expected a specification");
    let mut differ = BTreeSet::new();
    let mut total = 0;
    let mut passed = 0;
    for example in load(&text) {
        // The GFM text repeats the CommonMark examples; it adds the
        // examples of its extensions.
        if suite == "gfm" && example.extension.is_none() {
            continue;
        }
        total += 1;
        let actual = render(&example.markdown, suite == "gfm", profile);
        if actual == example.html {
            passed += 1;
            continue;
        }
        differ.insert((suite.to_string(), example.number));
        if *show > 0 && !named.contains(&(suite.to_string(), example.number)) {
            *show -= 1;
            println!(
                "--- {suite} example {} (line {})\n{}--- expected\n{}--- actual\n{}",
                example.number, example.line, example.markdown, example.html, actual
            );
        }
    }
    (differ, total, passed)
}

/// A8.1: the core profile reads the upstream examples as the specifications
/// say, but for the examples a dialect rule names, and each named example
/// does differ. A session under the core profile reads them the same.
#[test]
fn upstream() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut show: usize = env::var("UPSTREAM_SHOW")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(0);
    let named = named(&root);
    let core =
        DialectProfile::from_choice(&ProfileChoice::of(Base::Core)).expect("expected a base");
    for profile in [None, Some(&core)] {
        let mut differ = BTreeSet::new();
        let mut report = String::new();
        for suite in ["commonmark", "gfm"] {
            let (found, total, passed) = differences(&root, suite, profile, &mut show, &named);
            differ.extend(found);
            report.push_str(&format!("{passed:>4}/{total:<4} {suite}\n"));
        }
        let unnamed: Vec<_> = differ.difference(&named).collect();
        let stale: Vec<_> = named.difference(&differ).collect();
        println!("{report}unexplained: {unnamed:?}\nnamed but matching: {stale:?}");
        assert!(
            unnamed.is_empty(),
            "every difference must be a dialect rule"
        );
        assert!(stale.is_empty(), "every named example must still differ");
    }
}

/// A8.1: the CommonMark profile reads each of the 652 examples of the
/// CommonMark specification as it says, with no difference to name.
#[test]
fn commonmark_profile() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut show: usize = env::var("UPSTREAM_SHOW")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(0);
    let profile =
        DialectProfile::from_choice(&ProfileChoice::of(Base::CommonMark)).expect("expected a base");
    let (differ, total, passed) = differences(
        &root,
        "commonmark",
        Some(&profile),
        &mut show,
        &BTreeSet::new(),
    );
    println!("{passed:>4}/{total:<4} commonmark, under the CommonMark profile: {differ:?}");
    assert_eq!(total, 652);
    assert!(differ.is_empty(), "the CommonMark profile is CommonMark");
}

/// A5.2, A5.3: the examples that read otherwise for `LooseFlanks` are
/// CommonMark examples 352, 354, 368, 369, 380 and 392 and no other: with
/// the feature off and the rest of the core profile on, those six read as
/// the specification says, and each other example reads as it does with
/// the feature on.
#[test]
fn loose_flanks() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut features = FeatureSet::core();
    features.remove(Feature::LooseFlanks);
    let strict = ProfileBuilder::with_features(features)
        .build()
        .expect("expected a profile");
    let core = DialectProfile::core();
    let mut show = 0;
    let none = BTreeSet::new();
    for suite in ["commonmark", "gfm"] {
        let (loose, _, _) = differences(&root, suite, Some(&core), &mut show, &none);
        let (firm, _, _) = differences(&root, suite, Some(&strict), &mut show, &none);
        let mut moved: Vec<usize> = loose
            .iter()
            .filter(|one| !firm.contains(one))
            .chain(firm.iter().filter(|one| !loose.contains(one)))
            .map(|(_, number)| *number)
            .collect();
        moved.sort_unstable();
        let expected: &[usize] = if suite == "commonmark" {
            &[352, 354, 368, 369, 380, 392]
        } else {
            &[]
        };
        assert_eq!(moved, expected, "{suite}");
        assert!(firm.is_subset(&loose), "{suite}");
    }
}
