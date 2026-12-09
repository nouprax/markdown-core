//! The projections of the ledger and the snapshot that the server answers
//! with (`docs/architecture/language-server.md` §4). Each reads one
//! document and writes nothing.

use crate::document::Document;
use crate::facts::{
    destination_text, whole, DefinitionFact, FlagCode, LinkFact, SemanticToken, Shown,
};
use crate::ledger::{All, Index, Meets, Part, With};
use crate::position::{line_end, to_position, to_range, Position};
use markdown_core::ast::{Bounds, Destination, Kind};
use markdown_core::session::{
    normalize_label, Class, OwnerId, Partner, ResolvedRef, Snapshot, SourceText, Token, Unit,
    UnresolvedReference,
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
    let mut flags: Vec<(Bounds, FlagCode, Option<String>)> =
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
            Some(reference.key),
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
                        label.unwrap_or_default()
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
    // The code span or formula that the shares so far hold of, until its
    // last share makes it whole.
    let mut raw: Option<Kind> = None;
    for (base, fact) in each(document, Index::Headings, |facts| &facts.headings) {
        let held = fact.start <= fact.end;
        let bounds = Bounds::new(base + fact.start, base + fact.end.max(fact.start));
        let heading = match out.last_mut() {
            Some(last) if fact.continued => {
                if held {
                    last.bounds.end = last.bounds.end.max(bounds.end);
                }
                last
            }
            _ => {
                raw = None;
                out.push(Heading {
                    level: fact.level,
                    bounds,
                    section: 0,
                    text: String::new(),
                });
                out.last_mut().expect("a heading")
            }
        };
        for shown in &fact.text {
            match shown {
                Shown::Text(text) => heading.text.push_str(text),
                Shown::Raw { kind, open, close } => {
                    match raw.as_mut() {
                        Some(was) if !open => {
                            was.fuse_raw(kind, *close);
                        }
                        _ => raw = Some(kind.clone()),
                    }
                    if *close {
                        if let Some(Kind::Code { literal } | Kind::Formula { literal, .. }) =
                            raw.take()
                        {
                            heading.text.push_str(&literal);
                        }
                    }
                }
            }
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
/// (RFC 3986 §2): a `%` that starts an escape already there (two hex
/// digits after it) stays, and any other is encoded.
fn encoded(text: &str) -> String {
    let bytes = text.as_bytes();
    let escape = |at: usize| {
        bytes.get(at + 1).is_some_and(u8::is_ascii_hexdigit)
            && bytes.get(at + 2).is_some_and(u8::is_ascii_hexdigit)
    };
    let mut out = String::with_capacity(text.len());
    for (at, &byte) in bytes.iter().enumerate() {
        if byte.is_ascii_alphanumeric()
            || b"-._~:/?#[]@!$&'()*+,;=".contains(&byte)
            || (byte == b'%' && escape(at))
        {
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

/// The hover of a link, an embed or a reference definition at `byte`,
/// read from the ledger. The range is that of the whole link: a link that
/// goes on past the part at `byte` is followed through the parts before
/// and after it to where it opens and closes (`O(log P + K)` for a link of
/// `K` parts).
pub fn hover(document: &Document, byte: usize, unit: Unit) -> Option<Value> {
    let snapshot = document.snapshot();
    let tile = snapshot.tile_at_byte(byte)?;
    let parts = parts_at(
        document,
        tile,
        byte.checked_sub(snapshot.tile_bounds_at(tile)?.start)?,
    );
    let found = around(
        parts.iter().flat_map(|part| {
            let links = part
                .part
                .facts
                .links
                .iter()
                .enumerate()
                .map(|(index, fact)| {
                    let bounds = Bounds::new(part.start + fact.start, part.start + fact.end);
                    (bounds, Hovered::Link(part.clone(), index))
                });
            let definitions = part.part.facts.definitions.iter().map(|fact| {
                let bounds = Bounds::new(part.start + fact.start, part.start + fact.end);
                (bounds, Hovered::Definition(bounds, fact))
            });
            links.chain(definitions)
        }),
        byte,
    )?;
    let (bounds, dest, caption) = match found.1 {
        Hovered::Link(at, index) => {
            let fact = &at.part.facts.links[index];
            let (dest, caption) = resolved(snapshot, &fact.destination, fact.title.as_ref())
                .unwrap_or_else(|| (destination_text(&fact.destination), fact.title.clone()));
            (link_bounds(document, &at, index), dest, caption)
        }
        Hovered::Definition(bounds, fact) => (bounds, fact.destination.clone(), fact.title.clone()),
    };
    let mut value = format!("`{dest}`");
    if let Some(caption) = caption {
        value.push_str("\n\n");
        value.push_str(&caption);
    }
    Some(json!({
        "contents": { "kind": "markdown", "value": value },
        "range": range(snapshot.source_text(), bounds, unit),
    }))
}

/// What a hover is of: the share of a link in a part, by its place in
/// the links of the part, or a definition with its absolute bounds.
enum Hovered<'a> {
    Link(At<'a>, usize),
    Definition(Bounds, &'a DefinitionFact),
}

/// A part of the ledger where it is: its tile and its absolute start.
#[derive(Clone)]
struct At<'a> {
    tile: usize,
    start: usize,
    part: &'a Part,
}

/// The parts of `tile` that meet `at`, relative to the tile, ends included.
fn parts_at(document: &Document, tile: usize, at: usize) -> Vec<At<'_>> {
    let snapshot = document.snapshot();
    let (Some(owner), Some(bounds)) = (snapshot.tile_owner_at(tile), snapshot.tile_bounds_at(tile))
    else {
        return vec![];
    };
    document
        .ledger
        .parts(owner, &Meets(at, at))
        .into_iter()
        .map(|(start, part)| At {
            tile,
            start: bounds.start + start,
            part,
        })
        .collect()
}

/// The part before `at`: in its tile, or the last of the tile before.
fn part_before<'a>(document: &'a Document, at: &At<'a>) -> Option<At<'a>> {
    let base = document.snapshot().tile_bounds_at(at.tile)?.start;
    if at.start > base {
        return parts_at(document, at.tile, at.start - base)
            .into_iter()
            .find(|part| part.start < at.start);
    }
    let tile = at.tile.checked_sub(1)?;
    let bounds = document.snapshot().tile_bounds_at(tile)?;
    parts_at(document, tile, bounds.end - bounds.start).pop()
}

/// The part after `at`: in its tile, or the first of the tile after.
fn part_after<'a>(document: &'a Document, at: &At<'a>) -> Option<At<'a>> {
    let end = at.start + at.part.len;
    let bounds = document.snapshot().tile_bounds_at(at.tile)?;
    if end < bounds.end {
        return parts_at(document, at.tile, end - bounds.start)
            .into_iter()
            .find(|part| part.start >= end);
    }
    parts_at(document, at.tile + 1, 0).into_iter().next()
}

/// Which link of `before` each link of `after` that goes on from it joins,
/// by their places in the links of their parts, as [`whole`] joins them:
/// the links that `before` leaves open and those that `after` does not
/// open, outer first, each of the second joining the first of those left
/// of the first that names the same target.
fn joins(before: &[LinkFact], after: &[LinkFact]) -> Vec<(usize, usize)> {
    let left: Vec<usize> = (0..before.len()).filter(|&at| !before[at].close).collect();
    let mut cursor = 0;
    let mut out = vec![];
    for (index, share) in after.iter().enumerate().filter(|(_, share)| !share.open) {
        if let Some(found) = left[cursor..]
            .iter()
            .position(|&at| before[at].destination == share.destination)
        {
            out.push((left[cursor + found], index));
            cursor += found + 1;
        }
    }
    out
}

/// The whole of the link whose share in `at` is its link `index`.
fn link_bounds(document: &Document, at: &At<'_>, index: usize) -> Bounds {
    let fact = &at.part.facts.links[index];
    let mut bounds = Bounds::new(at.start + fact.start, at.start + fact.end);
    let (mut here, mut place) = (at.clone(), index);
    while !here.part.facts.links[place].open {
        let Some(before) = part_before(document, &here) else {
            break;
        };
        let joined = joins(&before.part.facts.links, &here.part.facts.links);
        let Some(&(from, _)) = joined.iter().find(|(_, to)| *to == place) else {
            break;
        };
        bounds.start = before.start + before.part.facts.links[from].start;
        (here, place) = (before, from);
    }
    let (mut here, mut place) = (at.clone(), index);
    while !here.part.facts.links[place].close {
        let Some(after) = part_after(document, &here) else {
            break;
        };
        let joined = joins(&here.part.facts.links, &after.part.facts.links);
        let Some(&(_, to)) = joined.iter().find(|(from, _)| *from == place) else {
            break;
        };
        bounds.end = after.start + after.part.facts.links[to].end;
        (here, place) = (after, to);
    }
    bounds
}

/// The item of `items` (bounds, item) around `at`, and whether it holds
/// `at`: the innermost one that holds it (a reference image can be inside
/// a reference link), or else the innermost one that ends at it. Two links
/// can touch, and the byte where one ends is the first byte of the other.
/// Items come outer first (facts are read in tree order), so of two with
/// the same bounds, which happens when both are clipped to a part inside
/// them, the later is the inner.
fn around<T>(items: impl IntoIterator<Item = (Bounds, T)>, at: usize) -> Option<(bool, T)> {
    let mut inner: Option<(usize, T)> = None;
    let mut ending: Option<(usize, T)> = None;
    for (bounds, item) in items {
        let width = bounds.end - bounds.start;
        let slot = if bounds.start <= at && at < bounds.end {
            &mut inner
        } else if bounds.end == at {
            &mut ending
        } else {
            continue;
        };
        if slot.as_ref().is_none_or(|(was, _)| width <= *was) {
            *slot = Some((width, item));
        }
    }
    inner
        .map(|(_, item)| (true, item))
        .or_else(|| ending.map(|(_, item)| (false, item)))
}

/// The label of the innermost reference link around `byte`: the resolved
/// one from the ledger, the unresolved one from the core, which reads the
/// part at `byte` and the brackets around it. A tile with no bracket of
/// its own can be in the label of one (`[a][` on a line before, `]` on a
/// line after), so every tile asks. A link that holds `byte` is around it
/// before one that only ends at it. Links nest and never cross, so when
/// both are around `byte` in the same way the one that starts later is
/// the inner: where the resolved one opens in its part, the starts tell;
/// where it goes on from a part before and the unresolved one starts
/// before that part too, the resolved links that go on through the part
/// at `byte` are those around it that go on past their part, and the
/// resolved one is inner exactly when all of those that it is in do.
fn label_at(document: &Document, byte: usize) -> Option<String> {
    let snapshot = document.snapshot();
    let tile = snapshot.tile_at_byte(byte)?;
    let resolved = around(
        linked(document, tile, byte).map(|share| (share.bounds, share)),
        byte,
    );
    let open = snapshot
        .unresolved_at(tile, Bounds::new(byte, byte))
        .into_iter()
        .map(|found| (found.whole, (found.whole, found.key)));
    let bare = around(open, byte);
    match (resolved, bare) {
        (Some((_, share)), None) => Some(share.label),
        (None, Some((_, (_, key)))) => Some(key),
        (Some((holds, share)), Some((bare_holds, (whole, bare)))) => {
            let inner = if holds != bare_holds {
                holds
            } else if share.open {
                share.bounds.start > whole.start
            } else if whole.start >= share.part {
                false
            } else {
                // How deep the resolved one is in those that go on to the
                // part at `byte`, and how much of them hold the first byte
                // of the unresolved one.
                let here = linked(document, tile, byte)
                    .filter(|other| {
                        other.part == share.part
                            && !other.open
                            && other.bounds.start <= byte
                            && (byte < other.bounds.end || (!holds && other.bounds.end == byte))
                    })
                    .count();
                let start = whole.start;
                let first = snapshot.tile_at_byte(start)?;
                let there = linked(document, first, start)
                    .filter(|other| {
                        !other.close
                            && (!other.open || other.bounds.start < start)
                            && start < other.bounds.end
                    })
                    .count();
                there < here
            };
            Some(if inner { share.label } else { bare })
        }
        (None, None) => None,
    }
}

/// The share in a part of a resolved reference link ([`linked`]).
struct Linked {
    /// The absolute start of the part.
    part: usize,
    /// The absolute bounds of the share.
    bounds: Bounds,
    open: bool,
    close: bool,
    label: String,
}

/// The resolved reference links of the parts of `tile` that meet `byte`,
/// each as its share in the part.
fn linked(document: &Document, tile: usize, byte: usize) -> impl Iterator<Item = Linked> + '_ {
    let snapshot = document.snapshot();
    let base = snapshot
        .tile_bounds_at(tile)
        .map_or(0, |bounds| bounds.start);
    let parts = snapshot.tile_owner_at(tile).map_or_else(Vec::new, |owner| {
        let at = byte.saturating_sub(base);
        document.ledger.parts(owner, &Meets(at, at))
    });
    parts.into_iter().flat_map(move |(start, part)| {
        part.facts.labels.iter().map(move |label| Linked {
            part: base + start,
            bounds: Bounds::new(base + start + label.start, base + start + label.end),
            open: label.open,
            close: label.close,
            label: label.label.clone(),
        })
    })
}

/// Every unresolved reference of the document, in source order: the core
/// tells those of the run of tiles that the brackets of a tile with an
/// `Unresolved` bracket span, and the tiles of that run are passed, so
/// that each bracket is read once.
fn unresolved(document: &Document) -> Vec<UnresolvedReference> {
    let snapshot = document.snapshot();
    let mut out = Vec::new();
    let mut passed = 0;
    for (tile, ..) in ordered(snapshot, document.ledger.owners(Index::Brackets)) {
        if tile < passed {
            continue;
        }
        let (run, found) = snapshot.unresolved_around(tile);
        passed = run.end;
        out.extend(found);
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
                .find(|fact| normalize_label(&fact.label) == target.label)
                .map(|fact| Bounds::new(base + at + fact.start, base + at + fact.end))
        });
    found.or_else(|| snapshot.tile_bounds_at(tile))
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

/// The label that `byte` is a usage or a definition of, normalized: a
/// usage whose label nothing defines has one too.
fn label_key_at(document: &Document, byte: usize) -> Option<String> {
    if let Some(label) = label_at(document, byte) {
        return Some(normalize_label(&label));
    }
    let snapshot = document.snapshot();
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
    Some(normalize_label(label.1))
}

/// The usages of the label at, or defined at, `byte`: those of the
/// definition that it names, or, where nothing defines it, the other
/// references with that label. Labels are told apart by the core's own
/// normalization (`session::normalize_label`), as definitions are matched.
pub fn references(
    document: &Document,
    uri: &str,
    byte: usize,
    declaration: bool,
    unit: Unit,
) -> Vec<Value> {
    let snapshot = document.snapshot();
    let text = snapshot.source_text();
    let Some(key) = label_key_at(document, byte) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    if declaration {
        let target = snapshot.resolve_reference(&key);
        if let Some(bounds) = target.and_then(|target| definition_of(document, &target)) {
            out.push(json!({ "uri": uri, "range": range(text, bounds, unit) }));
        }
    }
    // A link longer than a part is read as a share in each: one usage.
    let mut found: Vec<Bounds> = whole(each(document, Index::Labels, |facts| &facts.labels))
        .into_iter()
        .filter(|(_, label)| normalize_label(&label.label) == key)
        .map(|(bounds, _)| bounds)
        .collect();
    found.extend(
        unresolved(document)
            .into_iter()
            .filter(|reference| reference.key == key)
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

/// The delimiter at `byte` and the one it pairs with: the core reads the
/// part that holds each, never the whole tile (`Snapshot::partner_at`).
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
            let (_, other) = snapshot.partner_at(tile, here.start)?;
            Some((here, other.bounds))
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
