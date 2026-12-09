//! S4: the protocol over framed streams, the lifecycle, and each request
//! (`docs/architecture/language-server.md` §4, §7).

mod common;

use common::{Client, Encoding, URI};
use markdown_core_lsp::ledger::All;
use markdown_core_lsp::{serve, transport};
use serde_json::{json, Value};
use std::io::Cursor;

fn framed(messages: &[Value]) -> Vec<u8> {
    let mut out = Vec::new();
    for message in messages {
        transport::write(&mut out, message).expect("writes");
    }
    out
}

fn unframed(bytes: Vec<u8>) -> Vec<Value> {
    let mut input = Cursor::new(bytes);
    let mut out = Vec::new();
    while let Some(message) = transport::read(&mut input).expect("reads") {
        out.push(message);
    }
    out
}

#[test]
fn the_lifecycle_runs_over_framed_streams() {
    let input = framed(&[
        json!({ "jsonrpc": "2.0", "id": 1, "method": "textDocument/hover", "params": {} }),
        json!({ "jsonrpc": "2.0", "id": 2, "method": "initialize", "params": { "capabilities": {} } }),
        json!({ "jsonrpc": "2.0", "method": "initialized", "params": {} }),
        json!({ "jsonrpc": "2.0", "id": 3, "method": "no/such", "params": { "textDocument": { "uri": URI } } }),
        json!({ "jsonrpc": "2.0", "id": 4, "method": "textDocument/hover", "params": { "textDocument": { "uri": URI } } }),
        json!({ "jsonrpc": "2.0", "id": 5, "method": "shutdown" }),
        json!({ "jsonrpc": "2.0", "id": 6, "method": "textDocument/hover", "params": {} }),
        json!({ "jsonrpc": "2.0", "method": "exit" }),
    ]);
    let mut output = Vec::new();
    let code = serve(&mut Cursor::new(input), &mut output).expect("serves");
    assert_eq!(code, 0);
    let out = unframed(output);
    let error = |index: usize| out[index]["error"]["code"].as_i64();
    assert_eq!(error(0), Some(-32002));
    assert_eq!(
        out[1]["result"]["capabilities"]["positionEncoding"],
        "utf-16"
    );
    assert_eq!(error(2), Some(-32601));
    assert_eq!(error(3), Some(-32602));
    assert_eq!(out[4]["result"], Value::Null);
    assert_eq!(error(5), Some(-32600));
    assert_eq!(out.len(), 6);
}

#[test]
fn exit_without_shutdown_is_an_error() {
    let input = framed(&[json!({ "jsonrpc": "2.0", "method": "exit" })]);
    let mut output = Vec::new();
    assert_eq!(
        serve(&mut Cursor::new(input), &mut output).expect("serves"),
        1
    );
}

const DOC: &str = "# Title\n\nSee [the site][site] and [nothing][none], **bold\n\n## Part *one*\n\n```rust\nfn main() {}\n```\n\n> quote [inline](https://example.com \"Example\")\n> and more\n\n[site]: ./site.md \"The site\"\n";

fn at(client: &Client, needle: &str, offset: usize) -> Value {
    let byte = client.text.find(needle).expect("the needle") + offset;
    json!({ "textDocument": client.doc(), "position": client.position(byte) })
}

#[test]
fn every_request_answers_from_the_document() {
    let mut client = Client::new(Encoding::Utf8, json!({}));
    client.open(DOC);

    let codes: Vec<String> = client
        .diagnostics()
        .as_array()
        .expect("a list")
        .iter()
        .map(|each| each["code"].as_str().expect("a code").to_owned())
        .collect();
    assert_eq!(codes, ["unresolved-reference", "unclosed-delimiter"]);

    let symbols = client.result(
        "textDocument/documentSymbol",
        json!({ "textDocument": client.doc() }),
    );
    assert_eq!(symbols[0]["name"], "Title");
    assert_eq!(symbols[0]["children"][0]["name"], "Part one");
    assert_eq!(symbols[0]["range"]["end"]["line"], 14);

    let folds = client.result(
        "textDocument/foldingRange",
        json!({ "textDocument": client.doc() }),
    );
    let folds: Vec<(u64, u64)> = folds
        .as_array()
        .expect("a list")
        .iter()
        .map(|each| {
            (
                each["startLine"].as_u64().expect("a line"),
                each["endLine"].as_u64().expect("a line"),
            )
        })
        .collect();
    assert!(folds.contains(&(0, 13)), "{folds:?}");
    assert!(folds.contains(&(6, 8)), "{folds:?}");
    assert!(folds.contains(&(10, 11)), "{folds:?}");

    let links = client.result(
        "textDocument/documentLink",
        json!({ "textDocument": client.doc() }),
    );
    let targets: Vec<&str> = links
        .as_array()
        .expect("a list")
        .iter()
        .map(|each| each["target"].as_str().expect("a target"))
        .collect();
    assert_eq!(targets, ["file:///notes/site.md", "https://example.com"]);

    let hover = client.result("textDocument/hover", at(&client, "inline", 1));
    assert_eq!(
        hover["contents"]["value"],
        "`https://example.com`\n\nExample"
    );

    let definition = client.result("textDocument/definition", at(&client, "[site]", 2));
    assert_eq!(definition["range"]["start"]["line"], 13);

    let mut params = at(&client, "[site]:", 1);
    params["context"] = json!({ "includeDeclaration": true });
    let references = client.result("textDocument/references", params);
    let lines: Vec<u64> = references
        .as_array()
        .expect("a list")
        .iter()
        .map(|each| each["range"]["start"]["line"].as_u64().expect("a line"))
        .collect();
    assert_eq!(lines, [13, 2]);

    let highlights = client.result("textDocument/documentHighlight", at(&client, "*one*", 0));
    assert_eq!(highlights.as_array().expect("a list").len(), 2);
    let fence = client.result("textDocument/linkedEditingRange", at(&client, "```rust", 1));
    let ranges = fence["ranges"].as_array().expect("ranges");
    assert_eq!(ranges[0]["start"]["line"], 6);
    assert_eq!(ranges[1]["start"]["line"], 8);

    let full = client.result(
        "textDocument/semanticTokens/full",
        json!({ "textDocument": client.doc() }),
    );
    let data = full["data"].as_array().expect("data").len();
    assert!(data > 0 && data.is_multiple_of(5));
    let range = client.result(
        "textDocument/semanticTokens/range",
        json!({ "textDocument": client.doc(), "range": { "start": { "line": 4, "character": 0 }, "end": { "line": 5, "character": 0 } } }),
    );
    assert_eq!(range["data"].as_array().expect("data").len(), 5 * 5);

    // A change, then the tokens as a delta of the last answer.
    let byte = client.text.find("bold").expect("bold");
    client.change(byte + 4, byte + 4, "**");
    let delta = client.result(
        "textDocument/semanticTokens/full/delta",
        json!({ "textDocument": client.doc(), "previousResultId": full["resultId"] }),
    );
    let edits = delta["edits"].as_array().expect("edits");
    assert_eq!(edits.len(), 1);
    let codes: Vec<String> = client
        .diagnostics()
        .as_array()
        .expect("a list")
        .iter()
        .map(|each| each["code"].as_str().expect("a code").to_owned())
        .collect();
    assert_eq!(codes, ["unresolved-reference"]);
}

#[test]
fn the_profile_is_configured_and_switched() {
    let mut client = Client::new(
        Encoding::Utf16,
        json!({ "profile": { "base": "commonmark" } }),
    );
    client.open("| a |\n|---|\n| b |\n");
    let tokens = |client: &mut Client| {
        client.result(
            "textDocument/semanticTokens/full",
            json!({ "textDocument": client.doc() }),
        )["data"]
            .as_array()
            .expect("data")
            .len()
    };
    assert_eq!(tokens(&mut client), 0, "no tables in CommonMark");
    client.notify(
        "workspace/didChangeConfiguration",
        json!({ "settings": { "markdownCore": { "profile": { "base": "commonmark", "enable": ["Tables"] } } } }),
    );
    assert!(tokens(&mut client) > 0, "tables once enabled");
    let refused = client.request("initialize", json!({ "capabilities": {} }));
    assert_eq!(refused["error"]["code"], -32600);
    let mut bad = Client::new(Encoding::Utf16, json!({}));
    bad.notify(
        "workspace/didChangeConfiguration",
        json!({ "settings": { "markdownCore": { "profile": { "enable": ["NoSuch"] } } } }),
    );
    assert_eq!(
        bad.sent.last().expect("a message")["method"],
        "window/showMessage"
    );
}

#[test]
fn a_link_target_keeps_its_query_and_fragment() {
    let mut client = Client::new(Encoding::Utf8, json!({}));
    client.open("[x](./a/../file.md?next=a/../b#s/../t)\n");
    let links = client.result(
        "textDocument/documentLink",
        json!({ "textDocument": client.doc() }),
    );
    assert_eq!(
        links[0]["target"],
        "file:///notes/file.md?next=a/../b#s/../t"
    );
}

/// The unresolved references of `client`'s document, as start and end
/// characters on line 0.
fn unresolved(client: &Client) -> Vec<(u64, u64)> {
    client
        .diagnostics()
        .as_array()
        .expect("a list")
        .iter()
        .filter(|each| each["code"] == "unresolved-reference")
        .map(|each| {
            (
                each["range"]["start"]["character"]
                    .as_u64()
                    .expect("a character"),
                each["range"]["end"]["character"]
                    .as_u64()
                    .expect("a character"),
            )
        })
        .collect()
}

#[test]
fn an_unresolved_reference_is_reported_whatever_parts_it_spans() {
    let text = format!("[{}][missing]\n", "word ".repeat(500));
    let mut client = Client::new(Encoding::Utf8, json!({}));
    client.open(&text);
    let parts = {
        let document = client.server.document(URI).expect("open");
        let owner = document.snapshot().tile_owner_at(0).expect("a tile");
        document.ledger.parts(owner, &All).len()
    };
    assert!(parts > 1, "the reference spans parts");
    let end = u64::try_from(text.len() - 1).expect("short");
    assert_eq!(unresolved(&client), [(0, end)]);
    // Typing inside the text reads one part again: the reference is still
    // one, and grows by the byte.
    client.change(1200, 1200, "x");
    assert_eq!(unresolved(&client), [(0, end + 1)]);
    let hover = client.result(
        "textDocument/definition",
        json!({ "textDocument": client.doc(), "position": client.position(3) }),
    );
    assert!(hover.is_null(), "nothing defines it: {hover}");
}

#[test]
fn a_link_whose_share_starts_with_emphasis_is_one_usage() {
    let words = "word ".repeat(300);
    let text = format!("[{words}\n*world* {words}][a]\n\n[a]: /u\n");
    let mut client = Client::new(Encoding::Utf8, json!({}));
    client.open(&text);
    let definition = text.rfind("[a]").expect("a definition");
    let usages = client.result(
        "textDocument/references",
        json!({
            "textDocument": client.doc(),
            "position": client.position(definition + 1),
            "context": { "includeDeclaration": false },
        }),
    );
    assert_eq!(usages.as_array().expect("a list").len(), 1, "{usages}");
    assert_eq!(usages[0]["range"]["start"]["line"], 0);
    assert_eq!(usages[0]["range"]["end"]["line"], 1);
    let links = client.result(
        "textDocument/documentLink",
        json!({ "textDocument": client.doc() }),
    );
    assert_eq!(links.as_array().expect("a list").len(), 1, "{links}");
}

#[test]
fn a_network_path_link_keeps_its_authority() {
    let mut client = Client::new(Encoding::Utf8, json!({}));
    client.open("[x](//example.com/a/../b?q=c/../d)\n");
    let links = client.result(
        "textDocument/documentLink",
        json!({ "textDocument": client.doc() }),
    );
    assert_eq!(links[0]["target"], "file://example.com/b?q=c/../d");
}

#[test]
fn a_link_longer_than_a_part_is_one_usage_and_one_link() {
    let text = format!("[{}][site]\n\n[site]: ./file.md\n", "word ".repeat(500));
    let mut client = Client::new(Encoding::Utf8, json!({}));
    client.open(&text);
    let parts = {
        let document = client.server.document(URI).expect("open");
        let owner = document.snapshot().tile_owner_at(0).expect("a tile");
        document.ledger.parts(owner, &All).len()
    };
    assert!(parts > 1, "the link spans parts");
    let definition = text.rfind("[site]").expect("a definition");
    let usages = client.result(
        "textDocument/references",
        json!({
            "textDocument": client.doc(),
            "position": client.position(definition + 2),
            "context": { "includeDeclaration": false },
        }),
    );
    let end = u64::try_from(text.find('\n').expect("a line")).expect("short");
    let ranges: Vec<(u64, u64)> = usages
        .as_array()
        .expect("a list")
        .iter()
        .map(|each| {
            (
                each["range"]["start"]["character"]
                    .as_u64()
                    .expect("a character"),
                each["range"]["end"]["character"]
                    .as_u64()
                    .expect("a character"),
            )
        })
        .collect();
    assert_eq!(ranges, [(0, end)]);
    let links = client.result(
        "textDocument/documentLink",
        json!({ "textDocument": client.doc() }),
    );
    assert_eq!(links.as_array().expect("a list").len(), 1, "{links}");
    assert_eq!(links[0]["range"]["end"]["character"], end);
}

#[test]
fn shortcuts_are_not_references_and_adjacent_pairs_are() {
    let text = format!("{}\n\n[a][b] [c][] [d][e][f]\n", "[a] ".repeat(400));
    let mut client = Client::new(Encoding::Utf8, json!({}));
    client.open(&text);
    let lines: Vec<u64> = client
        .diagnostics()
        .as_array()
        .expect("a list")
        .iter()
        .filter(|each| each["code"] == "unresolved-reference")
        .map(|each| {
            each["range"]["start"]["character"]
                .as_u64()
                .expect("a character")
        })
        .collect();
    // `[a][b]`, `[c][]`, `[d][e]`, and `[e][f]`: a definition of `f`
    // alone makes a link of `[e][f]`, as `[d][e]` is then none.
    assert_eq!(lines, [0, 7, 13, 16]);
}

#[test]
fn an_image_after_a_pair_is_no_label_of_a_reference() {
    let mut client = Client::new(Encoding::Utf8, json!({}));
    client.open("[a]![missing] [b][c]\n");
    let starts: Vec<u64> = client
        .diagnostics()
        .as_array()
        .expect("a list")
        .iter()
        .filter(|each| each["code"] == "unresolved-reference")
        .map(|each| {
            each["range"]["start"]["character"]
                .as_u64()
                .expect("a character")
        })
        .collect();
    // `[a]` and `![missing]` are shortcuts; only `[b][c]` is a reference.
    assert_eq!(starts, [14]);
}

#[test]
fn a_reference_around_a_reference_is_no_reference() {
    let mut client = Client::new(Encoding::Utf8, json!({}));
    client.open("[[a][b]][b] ![[a][b]][c]\n");
    let ranges: Vec<(u64, u64)> = client
        .diagnostics()
        .as_array()
        .expect("a list")
        .iter()
        .filter(|each| each["code"] == "unresolved-reference")
        .map(|each| {
            let at = |end: &str| {
                each["range"][end]["character"]
                    .as_u64()
                    .expect("a character")
            };
            (at("start"), at("end"))
        })
        .collect();
    // The inner `[a][b]` is formed first, so the brackets around it are no
    // link text; an image description may hold it.
    assert_eq!(ranges, [(1, 7), (12, 24), (14, 20)]);
}

#[test]
fn a_reference_image_in_a_reference_link_is_found_inside_a_long_text() {
    let words = "word ".repeat(1000);
    let text = format!("[![{words}][img]][outer]\n\n[img]: /i\n[outer]: /o\n");
    let mut client = Client::new(Encoding::Utf8, json!({}));
    client.open(&text);
    let found = client.result(
        "textDocument/definition",
        json!({ "textDocument": client.doc(), "position": client.position(2500) }),
    );
    let img = text.matches('\n').count() - 2;
    assert_eq!(found["range"]["start"]["line"], img, "{found}");
}

#[test]
fn a_missing_image_in_a_defined_link_is_the_label_inside_a_long_text() {
    let words = "word ".repeat(1000);
    let image = format!("![{words}][missing_img]");
    let text = format!("[{image}][defined_outer]\n\n[defined_outer]: /o\n");
    let mut client = Client::new(Encoding::Utf8, json!({}));
    client.open(&text);
    let position = json!({ "textDocument": client.doc(), "position": client.position(2500) });
    let found = client.result("textDocument/definition", position.clone());
    assert!(
        found.is_null(),
        "the image is innermost and undefined: {found}"
    );
    let mut params = position;
    params["context"] = json!({ "includeDeclaration": true });
    let usages = client.result("textDocument/references", params);
    let ranges: Vec<(u64, u64)> = usages
        .as_array()
        .expect("a list")
        .iter()
        .map(|each| {
            let at = |end: &str| each["range"][end]["character"].as_u64().expect("a number");
            (at("start"), at("end"))
        })
        .collect();
    let end = u64::try_from(1 + image.len()).expect("short");
    assert_eq!(ranges, [(1, end)], "the usages of missing_img");
}

#[test]
fn a_defined_link_in_a_missing_image_in_a_link_of_the_same_label_is_its_own() {
    let words = "word ".repeat(1000);
    for (text, near) in [
        (
            "[![before ![hit][defined] after][missing_img]][defined]\n\n[defined]: https://example.com\n"
                .to_owned(),
            "hit",
        ),
        // The defined image goes on from a part before, and so does the
        // missing one around it.
        (
            format!("[![before ![hit {words}x][defined] after][missing_img]][defined]\n\n[defined]: https://example.com\n"),
            "x]",
        ),
    ] {
        let mut client = Client::new(Encoding::Utf8, json!({}));
        client.open(&text);
        let at = text.find(near).expect("the byte");
        let found = client.result(
            "textDocument/definition",
            json!({ "textDocument": client.doc(), "position": client.position(at) }),
        );
        assert_eq!(found["range"]["start"]["line"], 2, "{found}");
    }
}

#[test]
fn a_link_on_lines_of_a_quote_is_one_link_and_one_usage() {
    let text = format!(
        "> [a {}\n> b][def]\n\n[def]: https://example.com\n",
        "word ".repeat(250)
    );
    let mut client = Client::new(Encoding::Utf8, json!({}));
    client.open(&text);
    let links = client.result(
        "textDocument/documentLink",
        json!({ "textDocument": client.doc() }),
    );
    assert_eq!(links.as_array().expect("a list").len(), 1, "{links}");
    let definition = text.rfind("[def]").expect("a definition");
    let usages = client.result(
        "textDocument/references",
        json!({
            "textDocument": client.doc(),
            "position": client.position(definition + 1),
            "context": { "includeDeclaration": false },
        }),
    );
    assert_eq!(usages.as_array().expect("a list").len(), 1, "{usages}");
    assert_eq!(usages[0]["range"]["start"]["line"], 0);
    assert_eq!(usages[0]["range"]["end"]["line"], 1);
}

#[test]
fn a_line_in_the_label_of_a_reference_is_of_that_reference() {
    let text = "[a][\nz\n]\n";
    let mut client = Client::new(Encoding::Utf8, json!({}));
    client.open(text);
    let at = text.find('z').expect("a label");
    let mut params = json!({ "textDocument": client.doc(), "position": client.position(at) });
    params["context"] = json!({ "includeDeclaration": true });
    let usages = client.result("textDocument/references", params);
    let lines: Vec<(u64, u64)> = usages
        .as_array()
        .expect("a list")
        .iter()
        .map(|each| {
            let at = |end: &str| each["range"][end]["line"].as_u64().expect("a number");
            (at("start"), at("end"))
        })
        .collect();
    assert_eq!(lines, [(0, 2)], "the usage of z: {usages}");
}

#[test]
fn a_reference_whose_brackets_span_lines_is_reported_once() {
    let mut client = Client::new(Encoding::Utf8, json!({}));
    client.open("[hello][mis\nsing]\n\n[one\ntwo\nthree][x] [y]\n");
    let ranges: Vec<(u64, u64, u64, u64)> = client
        .diagnostics()
        .as_array()
        .expect("a list")
        .iter()
        .filter(|each| each["code"] == "unresolved-reference")
        .map(|each| {
            let at = |end: &str, field: &str| each["range"][end][field].as_u64().expect("a number");
            (
                at("start", "line"),
                at("start", "character"),
                at("end", "line"),
                at("end", "character"),
            )
        })
        .collect();
    assert_eq!(ranges, [(0, 0, 1, 5), (3, 0, 5, 9)]);
}

#[test]
fn a_query_only_link_targets_the_document() {
    let mut client = Client::new(Encoding::Utf8, json!({}));
    client.open("[x](?view=raw)\n");
    let links = client.result(
        "textDocument/documentLink",
        json!({ "textDocument": client.doc() }),
    );
    assert_eq!(links[0]["target"], "file:///notes/doc.md?view=raw");
}

#[test]
fn a_heading_is_named_by_the_text_it_shows() {
    let mut client = Client::new(Encoding::Utf8, json!({}));
    client.open("# [Home](https://example.com \"T\") and ![alt](i.png) [r][d]\n\n[d]: /u\n");
    let symbols = client.result(
        "textDocument/documentSymbol",
        json!({ "textDocument": client.doc() }),
    );
    assert_eq!(symbols[0]["name"], "Home and alt r");
}

#[test]
fn bracketed_text_whose_label_cannot_be_defined_is_not_reported() {
    let mut client = Client::new(Encoding::Utf8, json!({}));
    client.open(
        "[a][b[c]] and [d][ ] and [e][f\\[g] and [h][i[j]][k] [l [m](/n)][o] ![p [q](/r)][s]\n",
    );
    // `[i[j]][k]` is a reference: the pair that could not be a label is
    // the text of the next one.
    assert_eq!(unresolved(&client), [(25, 34), (42, 51), (67, 82)]);
}

#[test]
fn a_heading_name_reads_escapes_entities_and_code() {
    let mut client = Client::new(Encoding::Utf8, json!({}));
    client.open("# hello \\* &amp; `x` world\n");
    let symbols = client.result(
        "textDocument/documentSymbol",
        json!({ "textDocument": client.doc() }),
    );
    assert_eq!(symbols[0]["name"], "hello * & x world");
}

#[test]
fn a_heading_name_holds_its_topics() {
    for (text, name) in [
        ("# #world\n", "#world"),
        ("# hello #world\n", "hello #world"),
    ] {
        let mut client = Client::new(Encoding::Utf8, json!({}));
        client.open(text);
        let symbols = client.result(
            "textDocument/documentSymbol",
            json!({ "textDocument": client.doc() }),
        );
        assert_eq!(symbols[0]["name"], name, "{text:?}");
    }
}

#[test]
fn a_link_target_is_a_uri() {
    let mut client = Client::new(Encoding::Utf8, json!({}));
    client.open(
        "[x](<my file.md>) [y](<https://example.com/a b%20c>) [z](./é.md) [w](100%.md) [v](a%2g%4)\n",
    );
    let links = client.result(
        "textDocument/documentLink",
        json!({ "textDocument": client.doc() }),
    );
    let targets: Vec<&str> = links
        .as_array()
        .expect("a list")
        .iter()
        .map(|each| each["target"].as_str().expect("a target"))
        .collect();
    assert_eq!(
        targets,
        [
            "file:///notes/my%20file.md",
            "https://example.com/a%20b%20c",
            "file:///notes/%C3%A9.md",
            "file:///notes/100%25.md",
            "file:///notes/a%252g%254"
        ]
    );
}

#[test]
fn touching_links_and_definitions_in_one_tile_are_told_apart() {
    let text = "[one][a][two][b]\n\n[a]: ./a\n[b]: ./b\n";
    let mut client = Client::new(Encoding::Utf8, json!({}));
    client.open(text);
    let defined = |client: &mut Client, byte: usize| {
        let found = client.result(
            "textDocument/definition",
            json!({ "textDocument": client.doc(), "position": client.position(byte) }),
        );
        found["range"]["start"]["line"].as_u64().expect("a line")
    };
    // Byte 8 is the `[` of `[two][b]`, where `[one][a]` ends.
    assert_eq!(defined(&mut client, 8), 3);
    assert_eq!(defined(&mut client, 1), 2);
    let usages = |client: &mut Client, byte: usize| {
        let found = client.result(
            "textDocument/references",
            json!({
                "textDocument": client.doc(),
                "position": client.position(byte),
                "context": { "includeDeclaration": true },
            }),
        );
        found
            .as_array()
            .expect("a list")
            .iter()
            .map(|each| {
                (
                    each["range"]["start"]["line"].as_u64().expect("a line"),
                    each["range"]["start"]["character"]
                        .as_u64()
                        .expect("a character"),
                )
            })
            .collect::<Vec<_>>()
    };
    let b = text.find("[b]:").expect("a definition");
    assert_eq!(usages(&mut client, b + 1), [(3, 0), (0, 8)]);
    let a = text.find("[a]:").expect("a definition");
    assert_eq!(usages(&mut client, a + 1), [(2, 0), (0, 0)]);
}

#[test]
fn a_cross_link_names_a_heading_by_what_it_shows() {
    let mut client = Client::new(Encoding::Utf8, json!({}));
    client.open("# [[page|alias]] and [[other]]\n");
    let symbols = client.result(
        "textDocument/documentSymbol",
        json!({ "textDocument": client.doc() }),
    );
    assert_eq!(symbols[0]["name"], "alias and other");
}

#[test]
fn the_innermost_reference_at_a_position_is_the_one_meant() {
    let text = "[![alt][img]][outer]\n\n[img]: /i\n[outer]: /o\n";
    let mut client = Client::new(Encoding::Utf8, json!({}));
    client.open(text);
    let defined = |client: &mut Client, byte: usize| {
        let found = client.result(
            "textDocument/definition",
            json!({ "textDocument": client.doc(), "position": client.position(byte) }),
        );
        found["range"]["start"]["line"].as_u64().expect("a line")
    };
    assert_eq!(defined(&mut client, text.find("img").expect("img")), 2);
    assert_eq!(defined(&mut client, text.find("outer").expect("outer")), 3);
}

#[test]
fn nested_links_longer_than_a_part_keep_their_nesting() {
    let text = format!("[![{}][same]][same]\n\n[same]: /a\n", "word ".repeat(500));
    let mut client = Client::new(Encoding::Utf8, json!({}));
    client.open(&text);
    let links = client.result(
        "textDocument/documentLink",
        json!({ "textDocument": client.doc() }),
    );
    let mut ranges: Vec<(u64, u64)> = links
        .as_array()
        .expect("a list")
        .iter()
        .map(|each| {
            (
                each["range"]["start"]["character"]
                    .as_u64()
                    .expect("a character"),
                each["range"]["end"]["character"]
                    .as_u64()
                    .expect("a character"),
            )
        })
        .collect();
    ranges.sort_unstable();
    let line = u64::try_from(text.find('\n').expect("a line")).expect("short");
    assert_eq!(ranges, [(0, line), (1, line - 7)]);
}

#[test]
fn unresolved_references_are_those_the_parser_reads() {
    let far = "word ".repeat(300);
    // Brackets around a link that is in another part hold no reference.
    let mut client = Client::new(Encoding::Utf8, json!({}));
    client.open(&format!(
        "[start {far} [inner](https://example.com) {far} end][undef]\n"
    ));
    assert_eq!(unresolved(&client), []);
    // An inline note walls off the link in it.
    let mut client = Client::new(Encoding::Utf8, json!({}));
    client.open("[a ^[[inner](https://example.com)]][undef]\n");
    assert_eq!(unresolved(&client), [(0, 42)]);
    // A blank inline note is no link text.
    let mut client = Client::new(Encoding::Utf8, json!({}));
    client.open("^[   ][undef]\n");
    assert_eq!(unresolved(&client), []);
}

/// What a position in a reference is in: a link that holds the position
/// is meant before one that only ends at it, on one line as on many.
#[test]
fn a_link_that_holds_a_position_is_meant_before_one_that_ends_at_it() {
    let text = "![[a][undef]][defined]\n\n[defined]: https://example.com\n";
    let mut client = Client::new(Encoding::Utf8, json!({}));
    client.open(text);
    let found = client.result(
        "textDocument/definition",
        json!({ "textDocument": client.doc(), "position": client.position(12) }),
    );
    assert_eq!(found["range"]["start"]["line"], 2, "{found}");
    let pad = "word ".repeat(300);
    for text in [
        "[![a][defined]][undef]\n\n[defined]: https://example.com\n".to_owned(),
        format!("[![a {pad}\nb][defined]][undef]\n\n[defined]: https://example.com\n"),
    ] {
        let mut client = Client::new(Encoding::Utf8, json!({}));
        client.open(&text);
        let at = text.find("][undef]").expect("the end of the label");
        let found = client.result(
            "textDocument/definition",
            json!({ "textDocument": client.doc(), "position": client.position(at) }),
        );
        assert!(found.is_null(), "{text:?}: {found}");
        let used = client.result(
            "textDocument/references",
            json!({
                "textDocument": client.doc(),
                "position": client.position(at),
                "context": { "includeDeclaration": false },
            }),
        );
        let used = used.as_array().expect("a list");
        assert_eq!(used.len(), 1, "{text:?}: {used:?}");
        assert_eq!(used[0]["range"]["start"]["character"], 0, "{text:?}");
    }
}

fn codes(client: &Client) -> Vec<String> {
    client
        .diagnostics()
        .as_array()
        .expect("a list")
        .iter()
        .map(|each| each["code"].as_str().expect("a code").to_owned())
        .collect()
}

/// The opening fence of a block that no fence closes is one unclosed
/// fence, and no unclosed delimiter beside it.
#[test]
fn an_unclosed_fence_is_reported_once() {
    for text in ["$$\n", "$$\nx\n", "```rust\nx\n", ":::note\n"] {
        let mut client = Client::new(Encoding::Utf8, json!({}));
        client.open(text);
        assert_eq!(codes(&client), ["unclosed-fence"], "{text:?}");
    }
}

/// The range of a heading is from its opener to the end of what it owns:
/// no container prefix before it and no blank line after it, however long
/// it is.
#[test]
fn a_heading_range_is_the_heading_alone() {
    let long = "word ".repeat(300);
    for (text, end) in [
        ("> # Short\n\n\nNext\n".to_owned(), (0, 9)),
        (format!("> # {long}\n\n\nNext\n"), (0, 4 + long.len() - 1)),
        ("> First\n> Second\n> ===\n\n\nNext\n".to_owned(), (2, 5)),
        ("> # word1 word2 word3   \n".to_owned(), (0, 21)),
        ("> #   \n\n\n".to_owned(), (0, 3)),
        ("> One\n> ===   \n".to_owned(), (1, 5)),
    ] {
        let mut client = Client::new(Encoding::Utf8, json!({}));
        client.open(&text);
        let symbols = client.result(
            "textDocument/documentSymbol",
            json!({ "textDocument": client.doc() }),
        );
        let range = &symbols[0]["selectionRange"];
        assert_eq!(
            range["start"],
            json!({ "line": 0, "character": 2 }),
            "{text:?}"
        );
        assert_eq!(
            range["end"],
            json!({ "line": end.0, "character": end.1 }),
            "{text:?}"
        );
    }
}

/// A code span or a formula that a cut parts shows as one read whole: the
/// padding comes off its ends once.
#[test]
fn a_heading_name_holds_a_long_code_span_as_a_whole_one() {
    let long = "word ".repeat(300);
    for (open, close) in [("`", "`"), ("$$", "$$")] {
        let text = format!("# pre {open} {long}{close} post\n");
        let mut client = Client::new(Encoding::Utf8, json!({}));
        client.open(&text);
        let symbols = client.result(
            "textDocument/documentSymbol",
            json!({ "textDocument": client.doc() }),
        );
        assert_eq!(
            symbols[0]["name"],
            format!("pre {} post", long.trim_end()),
            "{open}"
        );
    }
}

/// The range of a hover is the whole link, however much parts and lines
/// it spans.
#[test]
fn a_hover_is_over_the_whole_link() {
    let long = "word ".repeat(500);
    let line = "word ".repeat(300);
    for text in [
        format!("[{long}](https://example.com)\n"),
        format!("[{line}\nsecond](https://example.com)\n"),
        format!("> [{line}\n> second](https://example.com)\n"),
        "a [b](https://example.com) c\n".to_owned(),
    ] {
        let mut client = Client::new(Encoding::Utf8, json!({}));
        client.open(&text);
        let start = text.find('[').expect("a link");
        let end = text.find(".com)").expect("a target") + 5;
        let expected = (client.position(start), client.position(end));
        for at in [
            start,
            start + 1,
            text.find("word")
                .map_or(start + 2, |at| at + 600)
                .min(end - 1),
            end - 2,
        ] {
            let found = client.result(
                "textDocument/hover",
                json!({ "textDocument": client.doc(), "position": client.position(at) }),
            );
            assert_eq!(found["contents"]["value"], "`https://example.com`");
            assert_eq!(
                (
                    found["range"]["start"].clone(),
                    found["range"]["end"].clone()
                ),
                expected,
                "{at} in {:?}",
                &text[..20]
            );
        }
    }
}

/// Headers that end without a length, input that ends in them, a header
/// line with no `:`, and a length past the most are no message.
#[test]
fn headers_without_a_length_are_invalid() {
    for bytes in [
        &b"Content-Type: x\r\n\r\n{}"[..],
        &b"\r\n{}"[..],
        &b"Content-Length: 2\r\n"[..],
        &b"Content-Type: x"[..],
        &b"Content-Length 2\r\n\r\n{}"[..],
        &b"garbage\r\nContent-Length: 2\r\n\r\n{}"[..],
        &b"Content-Length: 99999999999\r\n\r\n{}"[..],
        &b"Content-Length: 18446744073709551615\r\n\r\n{}"[..],
    ] {
        let mut input = Cursor::new(bytes.to_vec());
        let error = transport::read(&mut input).expect_err("no message");
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidData, "{bytes:?}");
    }
    let mut input = Cursor::new(Vec::new());
    assert!(transport::read(&mut input).expect("reads").is_none());
}
