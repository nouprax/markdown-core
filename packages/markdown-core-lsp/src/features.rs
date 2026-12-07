//! The projections of the ledger and the snapshot that the server answers
//! with (`docs/architecture/language-server.md` §4). Each reads one
//! document and writes nothing.

use crate::document::Document;
use crate::facts::{
    destination_text, references as paired, whole, Bracket, FlagCode, Reference, SemanticToken,
};
use crate::ledger::{All, Index, Meets, With};
use crate::position::{line_end, to_position, to_range, Position};
use markdown_core::ast::{Bounds, Destination, Kind, Node};
use markdown_core::session::{
    Class, OwnerId, Partner, ResolvedRef, Snapshot, SourceText, Token, Unit,
};
use serde_json::{json, Value};

/// An LSP range of byte `bounds`.
pub fn range(text: SourceText<'_>, bounds: Bounds, unit: Unit) -> Value {
    let (start, end) = to_range(text, bounds, unit);
    json!({ "start": position(start), "end": position(end) })
}

fn position(position: Position) -> Value {
    json!({ "line": position.line, "character": position.character })
}

/// The tiles of `owners`, with their index and start, in source order.
fn ordered(
    snapshot: &Snapshot,
    owners: impl Iterator<Item = OwnerId>,
) -> Vec<(usize, usize, OwnerId)> {
    let mut tiles: Vec<(usize, usize, OwnerId)> = owners
        .filter_map(|owner| {
            let tile = snapshot.tile_index_of(owner)?;
            Some((tile, snapshot.tile_bounds_at(tile)?.start, owner))
        })
        .collect();
    tiles.sort_unstable();
    tiles
}

/// Each item of the parts of the tiles of `index`, with the absolute start
/// of its part, in source order.
fn each<'a, T>(
    document: &'a Document,
    index: Index,
    items: impl Fn(&'a crate::facts::Facts) -> &'a [T],
) -> Vec<(usize, &'a T)> {
    let snapshot = document.snapshot();
    let mut out = Vec::new();
    for (_, start, owner) in ordered(snapshot, document.ledger.owners(index)) {
        for (at, part) in document.ledger.parts(owner, &With(index)) {
            for item in items(&part.facts) {
                out.push((start + at, item));
            }
        }
    }
    out
}

// Semantic tokens.

/// The semantic tokens of the document, or of the tiles that meet `within`,
/// encoded as LSP 3.17 asks (five integers a token, relative).
pub fn semantic_tokens(document: &Document, unit: Unit, within: Option<Bounds>) -> Vec<u32> {
    let snapshot = document.snapshot();
    let text = snapshot.source_text();
    let tiles = match within {
        Some(bounds) => match (
            snapshot.tile_at_byte(bounds.start),
            snapshot.tile_at_byte(bounds.end),
        ) {
            (Some(first), Some(last)) => first..last + 1,
            _ => 0..0,
        },
        None => 0..snapshot.tile_count(),
    };
    let mut tokens: Vec<SemanticToken> = Vec::new();
    for tile in tiles {
        let owner = snapshot.tile_owner_at(tile).expect("a tile has an owner");
        let base = snapshot
            .tile_bounds_at(tile)
            .expect("a tile has bounds")
            .start;
        let parts = match within {
            Some(bounds) => document.ledger.parts(
                owner,
                &Meets(
                    bounds.start.saturating_sub(base),
                    bounds.end.saturating_sub(base),
                ),
            ),
            None => document.ledger.parts(owner, &All),
        };
        for (at, part) in parts {
            for token in &part.facts.tokens {
                let start = base + at + token.start;
                let end = base + at + token.end;
                if within.is_some_and(|bounds| end <= bounds.start || start >= bounds.end) {
                    continue;
                }
                // Tokens of one kind that touch are one: a cut between two
                // parts is not in the answer.
                match tokens.last_mut() {
                    Some(last)
                        if last.end == start
                            && last.category == token.category
                            && last.modifiers == token.modifiers =>
                    {
                        last.end = end;
                    }
                    _ => tokens.push(SemanticToken {
                        start,
                        end,
                        ..*token
                    }),
                }
            }
        }
    }
    encode(text, unit, &tokens)
}

fn encode(text: SourceText<'_>, unit: Unit, tokens: &[SemanticToken]) -> Vec<u32> {
    let narrow = |value: usize| u32::try_from(value).expect("a position past u32");
    let mut data = Vec::with_capacity(tokens.len() * 5);
    let (mut last_line, mut last_character) = (0, 0);
    for token in tokens {
        let mut start = token.start;
        let mut line = text.line_at(start).expect("a token is in the text");
        // A token never spans a line: it is split at each break.
        while start < token.end {
            let stop = token.end.min(line_end(text, line));
            if stop > start {
                let at = to_position(text, start, unit);
                let length = text.to_unit(stop, unit).expect("a token end")
                    - text.to_unit(start, unit).expect("a token start");
                let delta_line = at.line - last_line;
                let delta_character = if delta_line == 0 {
                    at.character - last_character
                } else {
                    at.character
                };
                data.extend([
                    narrow(delta_line),
                    narrow(delta_character),
                    narrow(length),
                    token.category.0,
                    token.modifiers,
                ]);
                (last_line, last_character) = (at.line, at.character);
            }
            line += 1;
            if line >= text.line_count() {
                break;
            }
            start = text
                .line_start(line)
                .expect("a line of the text")
                .max(start);
        }
    }
    data
}

/// The edits that turn `old` into `new`: one, from their common prefix to
/// their common suffix, in whole tokens.
pub fn token_edits(old: &[u32], new: &[u32]) -> Vec<Value> {
    let prefix = old.iter().zip(new).take_while(|(a, b)| a == b).count() / 5 * 5;
    let room = old.len().min(new.len()) - prefix;
    let suffix = old
        .iter()
        .rev()
        .zip(new.iter().rev())
        .take(room)
        .take_while(|(a, b)| a == b)
        .count()
        / 5
        * 5;
    if prefix == old.len() && prefix == new.len() {
        return Vec::new();
    }
    vec![json!({
        "start": prefix,
        "deleteCount": old.len() - suffix - prefix,
        "data": &new[prefix..new.len() - suffix],
    })]
}

// Diagnostics.

/// The diagnostics of the document.
pub fn diagnostics(document: &Document, unit: Unit) -> Vec<Value> {
    let snapshot = document.snapshot();
    let text = snapshot.source_text();
    let mut flags: Vec<(Bounds, FlagCode, Option<Bounds>)> =
        each(document, Index::Flags, |facts| &facts.flags)
            .into_iter()
            .map(|(base, flag)| {
                (
                    Bounds::new(base + flag.start, base + flag.end),
                    flag.code,
                    None,
                )
            })
            .collect();
    flags.extend(unresolved(document).into_iter().map(|reference| {
        (
            reference.whole,
            FlagCode::UnresolvedReference,
            Some(reference.label),
        )
    }));
    flags.sort_unstable_by_key(|(bounds, _, _)| (bounds.start, bounds.end));
    flags
        .into_iter()
        .map(|(bounds, code, label)| {
            let (severity, message) = match code {
                FlagCode::UnresolvedReference => (
                    2,
                    format!(
                        "No definition for the reference \"{}\".",
                        label.map(|label| snapshot.slice(label)).unwrap_or_default()
                    ),
                ),
                FlagCode::UnclosedFence => (2, "No fence closes this block.".to_owned()),
                FlagCode::UnclosedDelimiter => {
                    (4, "This delimiter opens, and nothing closes it.".to_owned())
                }
                FlagCode::UnmatchedDelimiter => {
                    (4, "This delimiter has nothing to pair with.".to_owned())
                }
            };
            json!({
                "range": range(text, bounds, unit),
                "severity": severity,
                "code": code.code(),
                "source": "markdown-core",
                "message": message,
            })
        })
        .collect()
}

// Headings: symbols and sections.

/// A heading with its absolute bounds and the end of its section.
struct Heading {
    level: u8,
    bounds: Bounds,
    section: usize,
    text: String,
}

fn headings(document: &Document) -> Vec<Heading> {
    let mut out: Vec<Heading> = Vec::new();
    for (base, fact) in each(document, Index::Headings, |facts| &facts.headings) {
        let bounds = Bounds::new(base + fact.start, base + fact.end);
        match out.last_mut() {
            Some(last) if fact.continued => {
                last.bounds.end = bounds.end;
                last.text.push_str(&fact.text);
            }
            _ => out.push(Heading {
                level: fact.level,
                bounds,
                section: 0,
                text: fact.text.clone(),
            }),
        }
    }
    let len = document.snapshot().len_bytes();
    // A section ends where the next heading of its level or above starts.
    let mut open: Vec<usize> = Vec::new();
    for index in 0..out.len() {
        while let Some(&last) = open.last() {
            if out[last].level < out[index].level {
                break;
            }
            out[last].section = out[index].bounds.start;
            open.pop();
        }
        open.push(index);
    }
    for index in open {
        out[index].section = len;
    }
    out
}

/// The document symbols: the headings, nested by level.
pub fn symbols(document: &Document, unit: Unit) -> Vec<Value> {
    let text = document.snapshot().source_text();
    let list = headings(document);
    // Build the tree from the innermost: each heading takes the ones after
    // it of a deeper level, until its section ends.
    let mut stack: Vec<(u8, Value)> = Vec::new();
    let mut roots: Vec<Value> = Vec::new();
    let close = |stack: &mut Vec<(u8, Value)>, roots: &mut Vec<Value>| {
        let (_, done) = stack.pop().expect("an open heading");
        match stack.last_mut() {
            Some((_, parent)) => parent["children"]
                .as_array_mut()
                .expect("children")
                .push(done),
            None => roots.push(done),
        }
    };
    for heading in &list {
        while stack
            .last()
            .is_some_and(|(level, _)| *level >= heading.level)
        {
            close(&mut stack, &mut roots);
        }
        let name = heading.text.trim();
        let name = if name.is_empty() {
            "#".repeat(usize::from(heading.level))
        } else {
            name.to_owned()
        };
        stack.push((
            heading.level,
            json!({
                "name": name,
                "detail": format!("H{}", heading.level),
                "kind": 15,
                "range": range(text, Bounds::new(heading.bounds.start, heading.section.max(heading.bounds.end)), unit),
                "selectionRange": range(text, heading.bounds, unit),
                "children": [],
            }),
        ));
    }
    while !stack.is_empty() {
        close(&mut stack, &mut roots);
    }
    roots
}

/// The folding ranges: heading sections, and the containers and fenced
/// blocks of more than one line.
pub fn folding(document: &Document) -> Vec<Value> {
    let snapshot = document.snapshot();
    let text = snapshot.source_text();
    let mut ranges: Vec<(usize, usize)> = Vec::new();
    let lines = |bounds: Bounds| {
        let first = text.line_at(bounds.start).expect("a byte of the text");
        let mut last = text.line_at(bounds.end).expect("a byte of the text");
        // A range that ends at the start of a line ends on the line before.
        if last > first && text.line_start(last).ok() == Some(bounds.end) {
            last -= 1;
        }
        (first, last)
    };
    for heading in headings(document) {
        let (first, last) = lines(Bounds::new(heading.bounds.start, heading.section));
        ranges.push((first, last));
    }
    for (tile, _, owner) in ordered(snapshot, document.ledger.owners(Index::Opens)) {
        for (_, part) in document.ledger.parts(owner, &With(Index::Opens)) {
            for &depth in &part.facts.opens {
                let Some(bounds) = snapshot.container_bounds(tile, depth) else {
                    continue;
                };
                let (first, last) = lines(bounds);
                ranges.push((first, last));
            }
        }
    }
    ranges.retain(|(first, last)| last > first);
    ranges.sort_unstable();
    ranges.dedup();
    ranges
        .into_iter()
        .map(|(first, last)| json!({ "startLine": first, "endLine": last }))
        .collect()
}

// Links.

/// Whether `destination` names its scheme.
fn absolute(destination: &str) -> bool {
    let Some((scheme, _)) = destination.split_once(':') else {
        return false;
    };
    let mut chars = scheme.chars();
    chars.next().is_some_and(|c| c.is_ascii_alphabetic())
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
}

/// `path` without its `.` and `..` segments (RFC 3986 §5.2.4).
fn without_dots(path: &str) -> String {
    let mut out: Vec<&str> = Vec::new();
    let segments: Vec<&str> = path.split('/').collect();
    for (index, segment) in segments.iter().enumerate() {
        let last = index + 1 == segments.len();
        match *segment {
            "." => {
                if last {
                    out.push("");
                }
            }
            ".." => {
                if out.len() > 1 {
                    out.pop();
                }
                if last {
                    out.push("");
                }
            }
            other => out.push(other),
        }
    }
    out.join("/")
}

/// The target of `destination` in the document at `uri`, as a URI: the
/// parser gives a destination decoded (`<my file.md>` is `my file.md`), so
/// what a URI cannot hold is percent-encoded, and escapes already there are
/// kept.
fn target(uri: &str, destination: &str) -> Option<String> {
    joined(uri, destination).map(|target| encoded(&target))
}

/// `text` with each byte that a URI cannot hold as it is percent-encoded
/// (RFC 3986 §2): `%` stays, as it starts an escape already there.
fn encoded(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~:/?#[]@!$&'()*+,;=%".contains(&byte) {
            out.push(char::from(byte));
        } else {
            const HEX: &[u8; 16] = b"0123456789ABCDEF";
            out.push('%');
            out.push(char::from(HEX[usize::from(byte >> 4)]));
            out.push(char::from(HEX[usize::from(byte & 15)]));
        }
    }
    out
}

/// `destination` joined to the document at `uri`.
fn joined(uri: &str, destination: &str) -> Option<String> {
    if destination.is_empty() || destination.starts_with('#') {
        return None;
    }
    if absolute(destination) {
        return Some(destination.to_owned());
    }
    // Where the path of `uri` starts: after its scheme and authority.
    let scheme_end = uri.find("://").map_or(0, |at| at + 3);
    if let Some(network) = destination.strip_prefix("//") {
        // A network-path reference names its own authority: only the
        // scheme of `uri` is kept, and only its path has dot segments.
        let scheme = &uri[..scheme_end.saturating_sub(2)];
        let path_at = network.find(['/', '?', '#']).unwrap_or(network.len());
        let (authority, rest) = network.split_at(path_at);
        let (path, tail) = rest.split_at(rest.find(['?', '#']).unwrap_or(rest.len()));
        let path = if path.is_empty() {
            String::new()
        } else {
            without_dots(path)
        };
        return Some(format!("{scheme}//{authority}{path}{tail}"));
    }
    // The parts of `uri` (RFC 3986 §3): its scheme and authority, then its
    // path; its query and fragment are not part of the base, and a slash in
    // them is no path.
    let base = &uri[..uri[scheme_end..]
        .find(['?', '#'])
        .map_or(uri.len(), |at| scheme_end + at)];
    let path_start = base[scheme_end..]
        .find('/')
        .map_or(base.len(), |at| scheme_end + at);
    let (origin, path) = base.split_at(path_start);
    // Only a path has dot segments: the query and the fragment of the
    // destination are kept as written.
    let (relative, rest) =
        destination.split_at(destination.find(['?', '#']).unwrap_or(destination.len()));
    let joined = if relative.starts_with('/') {
        relative.to_owned()
    } else if relative.is_empty() {
        // Only a query: the document itself (RFC 3986 §5.2.2).
        path.to_owned()
    } else {
        // A base with an authority and an empty path merges as `/`
        // (RFC 3986 §5.2.3).
        let directory = match path.rfind('/') {
            Some(at) => &path[..=at],
            None if scheme_end > 0 => "/",
            None => "",
        };
        format!("{directory}{relative}")
    };
    Some(format!("{origin}{}{rest}", without_dots(&joined)))
}

/// The URL and the title of `destination`: a label is resolved through
/// the definition that names it.
fn resolved(
    snapshot: &Snapshot,
    destination: &Destination,
    title: Option<&String>,
) -> Option<(String, Option<String>)> {
    match destination {
        Destination::Url(url) => Some((url.clone(), title.cloned())),
        Destination::Reference(label) => {
            let found = snapshot.resolve_reference(label)?;
            Some((found.destination, title.cloned().or(found.title)))
        }
        Destination::Cross { .. } => None,
    }
}

/// The document links: links and embeds with a URL or a defined label.
pub fn links(document: &Document, uri: &str, unit: Unit) -> Vec<Value> {
    let snapshot = document.snapshot();
    let text = snapshot.source_text();
    whole(each(document, Index::Links, |facts| &facts.links))
        .into_iter()
        .filter_map(|(bounds, link)| {
            let (url, title) = resolved(snapshot, &link.destination, link.title.as_ref())?;
            let target = target(uri, &url)?;
            let mut value = json!({
                "range": range(text, bounds, unit),
                "target": target,
            });
            if let Some(title) = title {
                value["tooltip"] = json!(title);
            }
            Some(value)
        })
        .collect()
}

// Requests at a position.

/// The innermost node of `nodes` around `byte` that `wanted` takes.
fn innermost<'a>(
    nodes: &'a [Node],
    byte: usize,
    wanted: &impl Fn(&Kind) -> bool,
) -> Option<&'a Node> {
    let mut found = None;
    let mut level: Vec<&Node> = nodes.iter().collect();
    while let Some(node) = level
        .iter()
        .find(|node| node.span.start <= byte && byte < node.span.end.max(node.span.start + 1))
        .copied()
    {
        if wanted(&node.kind) {
            found = Some(node);
        }
        level = node.owned();
    }
    found
}

/// The hover of a link, an embed or a reference definition at `byte`.
pub fn hover(document: &Document, byte: usize, unit: Unit) -> Option<Value> {
    let snapshot = document.snapshot();
    let tile = snapshot.tile_at_byte(byte)?;
    let read = snapshot.tile_nodes_in(tile, Bounds::new(byte, byte))?;
    let found = innermost(&read.nodes, byte, &|kind| {
        matches!(
            kind,
            Kind::Link { .. } | Kind::Embed { .. } | Kind::Reference { .. }
        )
    })?;
    let (dest, caption) = match &found.kind {
        Kind::Link { dest, title, .. } | Kind::Embed { dest, title, .. } => {
            resolved(snapshot, dest, title.as_ref())
                .unwrap_or_else(|| (destination_text(dest), title.clone()))
        }
        Kind::Reference { dest, title, .. } => (destination_text(dest), title.clone()),
        _ => return None,
    };
    let mut value = format!("`{dest}`");
    if let Some(caption) = caption {
        value.push_str("\n\n");
        value.push_str(&caption);
    }
    Some(json!({
        "contents": { "kind": "markdown", "value": value },
        "range": range(snapshot.source_text(), found.span, unit),
    }))
}

/// The item of `items` (bounds, item) around `at`: the innermost one that
/// holds it (a reference image can be inside a reference link), or else one
/// that ends at it. Two links can touch, and the byte where one ends is the
/// first byte of the other. Items come outer first (facts are read in tree
/// order), so of two that hold `at` with the same bounds, which happens when
/// both are clipped to a part inside them, the later is the inner.
fn around<T>(items: impl IntoIterator<Item = (Bounds, T)>, at: usize) -> Option<T> {
    let mut inner: Option<(usize, T)> = None;
    let mut ending = None;
    for (bounds, item) in items {
        let width = bounds.end - bounds.start;
        if bounds.start <= at && at < bounds.end {
            if inner.as_ref().is_none_or(|(was, _)| width <= *was) {
                inner = Some((width, item));
            }
        } else if bounds.end == at && ending.is_none() {
            ending = Some(item);
        }
    }
    inner.map(|(_, item)| item).or(ending)
}

/// The label of the reference link around `byte`, from the ledger.
fn label_at(document: &Document, byte: usize) -> Option<String> {
    let snapshot = document.snapshot();
    let tile = snapshot.tile_at_byte(byte)?;
    let base = snapshot.tile_bounds_at(tile)?.start;
    let owner = snapshot.tile_owner_at(tile)?;
    let at = byte - base;
    let parts = document.ledger.parts(owner, &Meets(at, at));
    let linked = parts.iter().flat_map(|(start, part)| {
        part.facts.labels.iter().map(move |label| {
            (
                Bounds::new(base + start + label.start, base + start + label.end),
                label.label.clone(),
            )
        })
    });
    let open = unresolved_in(document, tile)
        .0
        .into_iter()
        .map(|found| (found.whole, snapshot.slice(found.label)));
    around(linked.chain(open), byte)
}

/// The brackets and link starts of tile `tile`, in absolute bytes, and
/// how many of its closing brackets find no opener in it and how many of its
/// opening brackets no closer.
fn brackets_of(document: &Document, tile: usize) -> (Vec<Bracket>, Vec<usize>, (usize, usize)) {
    let snapshot = document.snapshot();
    let (Some(bounds), Some(owner)) = (snapshot.tile_bounds_at(tile), snapshot.tile_owner_at(tile))
    else {
        return (Vec::new(), Vec::new(), (0, 0));
    };
    let base = bounds.start;
    let parts = document.ledger.parts(owner, &With(Index::Brackets));
    let links_from = parts
        .iter()
        .flat_map(|(at, part)| {
            part.facts
                .links_from
                .iter()
                .map(move |from| base + at + from)
        })
        .collect();
    let brackets: Vec<Bracket> = parts
        .iter()
        .flat_map(|(at, part)| {
            part.facts.brackets.iter().map(move |bracket| Bracket {
                start: base + at + bracket.start,
                end: base + at + bracket.end,
                open: bracket.open,
            })
        })
        .collect();
    let (mut closes, mut opens) = (0, 0);
    for bracket in &brackets {
        if bracket.open {
            opens += 1;
        } else if opens > 0 {
            opens -= 1;
        } else {
            closes += 1;
        }
    }
    (brackets, links_from, (closes, opens))
}

/// The unresolved references whose brackets are in tile `tile`, and the
/// last tile they reach. Brackets the parser marks `Unresolved` are
/// balanced, but a reference can span lines, and a paragraph is a tile a
/// line: tiles before are read while closing brackets lack openers, and
/// tiles after while opening brackets lack closers. That reads as far as
/// the bracket text spans, no farther.
fn unresolved_in(document: &Document, tile: usize) -> (Vec<Reference>, usize) {
    let snapshot = document.snapshot();
    let (mut brackets, mut links_from, (mut closes, mut opens)) = brackets_of(document, tile);
    let (mut first, mut last) = (tile, tile);
    while closes > 0 && first > 0 {
        first -= 1;
        let (before, links, (c, o)) = brackets_of(document, first);
        brackets.splice(0..0, before);
        links_from.splice(0..0, links);
        let met = o.min(closes);
        closes = closes - met + c;
        opens += o - met;
    }
    while opens > 0 && last + 1 < snapshot.tile_count() {
        last += 1;
        let (after, links, (c, o)) = brackets_of(document, last);
        brackets.extend(after);
        links_from.extend(links);
        // Closers past what is open met openers of their own line.
        opens = opens - c.min(opens) + o;
    }
    let found = paired(
        brackets,
        &links_from,
        |at| image_at(snapshot, at),
        |label| label_like(snapshot, label),
    );
    (found, last)
}

/// Whether the opening bracket at `at` opens an image: the delimiter of an
/// image is `![`.
fn image_at(snapshot: &Snapshot, at: usize) -> bool {
    snapshot.slice(Bounds::new(at, at + 1)) == "!"
}

/// Whether `label` can be the label of a definition (`CommonMark` §4.7):
/// not blank, at most 999 characters, and no bracket that no backslash
/// escapes. Two pairs of brackets side by side whose second is no label are
/// text. The text is read in place and only up to the first character that
/// rules it out: nested brackets offer many long candidates.
fn label_like(snapshot: &Snapshot, label: Bounds) -> bool {
    const MOST: usize = 999;
    // A character is at most four bytes.
    if label.end - label.start > 4 * MOST {
        return false;
    }
    let Ok(chunks) = snapshot.source_text().chunks(label) else {
        return false;
    };
    let (mut escaped, mut count, mut blank) = (false, 0, true);
    for c in chunks.flat_map(str::chars) {
        if !escaped && matches!(c, '[' | ']') {
            return false;
        }
        escaped = !escaped && c == '\\';
        blank &= c.is_whitespace();
        count += 1;
        if count > MOST {
            return false;
        }
    }
    !blank
}

/// Every unresolved reference of the document, in source order. A tile
/// that the references of a tile before reached was read with them.
fn unresolved(document: &Document) -> Vec<Reference> {
    let snapshot = document.snapshot();
    let mut out = Vec::new();
    let mut next = 0;
    for (tile, _, _) in ordered(snapshot, document.ledger.owners(Index::Brackets)) {
        if tile < next {
            continue;
        }
        let (found, last) = unresolved_in(document, tile);
        out.extend(found);
        next = last + 1;
    }
    out
}

/// The definition that `target` names, with its absolute bounds: a tile
/// can hold several definitions, so the one whose label resolves to
/// `target` is chosen.
fn definition_of(document: &Document, target: &ResolvedRef) -> Option<Bounds> {
    let snapshot = document.snapshot();
    let tile = snapshot.tile_index_of(target.owner)?;
    let base = snapshot.tile_bounds_at(tile)?.start;
    let found = document
        .ledger
        .parts(target.owner, &With(Index::Definitions))
        .into_iter()
        .find_map(|(at, part)| {
            part.facts
                .definitions
                .iter()
                .find(|fact| names(snapshot, &fact.label, target))
                .map(|fact| Bounds::new(base + at + fact.start, base + at + fact.end))
        });
    found.or_else(|| snapshot.tile_bounds_at(tile))
}

/// Whether `label` resolves to the definition `target`: the same tile and
/// the same normalized label.
fn names(snapshot: &Snapshot, label: &str, target: &ResolvedRef) -> bool {
    snapshot
        .resolve_reference(label)
        .is_some_and(|resolved| resolved.owner == target.owner && resolved.label == target.label)
}

/// Where the definition of the reference at `byte` is.
pub fn definition(document: &Document, uri: &str, byte: usize, unit: Unit) -> Option<Value> {
    let label = label_at(document, byte)?;
    let resolved = document.snapshot().resolve_reference(&label)?;
    let bounds = definition_of(document, &resolved)?;
    Some(json!({
        "uri": uri,
        "range": range(document.snapshot().source_text(), bounds, unit),
    }))
}

/// The definition that `byte` is a usage or a definition of.
fn target_at(document: &Document, byte: usize) -> Option<ResolvedRef> {
    let snapshot = document.snapshot();
    if let Some(label) = label_at(document, byte) {
        return snapshot.resolve_reference(&label);
    }
    let tile = snapshot.tile_at_byte(byte)?;
    let base = snapshot.tile_bounds_at(tile)?.start;
    let owner = snapshot.tile_owner_at(tile)?;
    let at = byte - base;
    let parts = document.ledger.parts(owner, &Meets(at, at));
    let label = around(
        parts.iter().flat_map(|(start, part)| {
            part.facts.definitions.iter().map(move |fact| {
                (
                    Bounds::new(base + start + fact.start, base + start + fact.end),
                    &fact.label,
                )
            })
        }),
        byte,
    )?;
    snapshot.resolve_reference(label)
}

/// The usages of the definition at, or named at, `byte`.
pub fn references(
    document: &Document,
    uri: &str,
    byte: usize,
    declaration: bool,
    unit: Unit,
) -> Vec<Value> {
    let snapshot = document.snapshot();
    let text = snapshot.source_text();
    let Some(target) = target_at(document, byte) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    if declaration {
        if let Some(bounds) = definition_of(document, &target) {
            out.push(json!({ "uri": uri, "range": range(text, bounds, unit) }));
        }
    }
    // A link longer than a part is read as a share in each: one usage.
    let mut found: Vec<Bounds> = whole(each(document, Index::Labels, |facts| &facts.labels))
        .into_iter()
        .filter(|(_, label)| names(snapshot, &label.label, &target))
        .map(|(bounds, _)| bounds)
        .collect();
    // An unresolved reference resolves to nothing, unless the label of one
    // is defined since the tile was read; `resolve_reference` tells.
    found.extend(
        unresolved(document)
            .into_iter()
            .filter(|reference| names(snapshot, &snapshot.slice(reference.label), &target))
            .map(|reference| reference.whole),
    );
    found.sort_unstable_by_key(|bounds| bounds.start);
    out.extend(
        found
            .into_iter()
            .map(|bounds| json!({ "uri": uri, "range": range(text, bounds, unit) })),
    );
    out
}

/// The token at `byte` of `tokens`, preferring the one that starts there.
fn token_at(tokens: &[Token], byte: usize) -> Option<usize> {
    tokens
        .iter()
        .position(|token| token.bounds.start <= byte && byte < token.bounds.end)
        .or_else(|| tokens.iter().position(|token| token.bounds.end == byte))
}

/// The delimiter at `byte` and the one it pairs with.
fn pair_at(snapshot: &Snapshot, byte: usize) -> Option<(Bounds, Bounds)> {
    let tile = snapshot.tile_at_byte(byte)?;
    let tokens = snapshot.tile_tokens_in(tile, Bounds::new(byte, byte))?;
    let index = token_at(&tokens, byte)?;
    let Class::Delimiter(mark) = tokens[index].class else {
        return None;
    };
    let here = tokens[index].bounds;
    match mark.partner? {
        Partner::Local(other) => Some((here, tokens.get(other as usize)?.bounds)),
        Partner::Apart | Partner::Container(_) => {
            // The index of the delimiter among the tokens of its whole
            // tile, which no part read tells (G1).
            let whole = snapshot.tile_tokens(tile)?;
            let index = whole.iter().position(|token| token.bounds == here)?;
            let (far, other) = snapshot.partner_of(tile, u32::try_from(index).ok()?)?;
            let far_tokens = snapshot.tile_tokens(far)?;
            Some((here, far_tokens.get(other as usize)?.bounds))
        }
    }
}

/// The delimiter at `byte` and its partner, as document highlights.
pub fn highlights(document: &Document, byte: usize, unit: Unit) -> Vec<Value> {
    let snapshot = document.snapshot();
    let text = snapshot.source_text();
    let Some((here, there)) = pair_at(snapshot, byte) else {
        return Vec::new();
    };
    let mut pair = [here, there];
    pair.sort_unstable_by_key(|bounds| bounds.start);
    pair.iter()
        .map(|bounds| json!({ "range": range(text, *bounds, unit), "kind": 1 }))
        .collect()
}

/// The delimiter at `byte` and its partner, when the two are the same
/// text: editing one edits the other.
pub fn linked_editing(document: &Document, byte: usize, unit: Unit) -> Option<Value> {
    let snapshot = document.snapshot();
    let (here, there) = pair_at(snapshot, byte)?;
    if here == there || snapshot.slice(here) != snapshot.slice(there) {
        return None;
    }
    let mut pair = [here, there];
    pair.sort_unstable_by_key(|bounds| bounds.start);
    let text = snapshot.source_text();
    Some(
        json!({ "ranges": pair.iter().map(|bounds| range(text, *bounds, unit)).collect::<Vec<_>>() }),
    )
}

#[cfg(test)]
mod tests {
    use super::target;

    #[test]
    fn a_base_with_an_empty_path_or_a_query_merges_as_rfc_3986_says() {
        assert_eq!(
            target("https://example.com", "next.md").as_deref(),
            Some("https://example.com/next.md")
        );
        assert_eq!(
            target("https://example.com?view=/raw", "next.md").as_deref(),
            Some("https://example.com/next.md")
        );
        assert_eq!(
            target("https://example.com/a/doc.md#x/y", "../b.md").as_deref(),
            Some("https://example.com/b.md")
        );
    }
}
