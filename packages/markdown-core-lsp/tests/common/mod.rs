//! A client that drives the server in process, the adversarial shapes, and
//! a seeded generator of edits.

#![allow(dead_code)]

use markdown_core_lsp::Server;
use serde_json::{json, Value};

pub const URI: &str = "file:///notes/doc.md";

/// The encoding of positions the client asks for.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Encoding {
    Utf8,
    Utf16,
}

/// A client with its own copy of the text, which computes positions on its
/// own (not through the session).
pub struct Client {
    pub server: Server,
    pub encoding: Encoding,
    pub text: String,
    pub version: i64,
    next: i64,
    /// Notifications the server sent, in order.
    pub sent: Vec<Value>,
}

impl Client {
    pub fn new(encoding: Encoding, options: Value) -> Self {
        let mut client = Self {
            server: Server::default(),
            encoding,
            text: String::new(),
            version: 0,
            next: 0,
            sent: Vec::new(),
        };
        let encodings = match encoding {
            Encoding::Utf8 => json!(["utf-8", "utf-16"]),
            Encoding::Utf16 => json!(["utf-16"]),
        };
        let answer = client.request(
            "initialize",
            json!({
                "capabilities": { "general": { "positionEncodings": encodings } },
                "initializationOptions": options,
            }),
        );
        let expected = match encoding {
            Encoding::Utf8 => "utf-8",
            Encoding::Utf16 => "utf-16",
        };
        assert_eq!(
            answer["result"]["capabilities"]["positionEncoding"],
            expected
        );
        client.notify("initialized", json!({}));
        client
    }

    pub fn request(&mut self, method: &str, params: Value) -> Value {
        self.next += 1;
        let id = self.next;
        let mut out = self
            .server
            .handle(&json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }));
        let answer = out.pop().expect("an answer");
        assert_eq!(answer["id"], id);
        self.sent.extend(out);
        answer
    }

    pub fn result(&mut self, method: &str, params: Value) -> Value {
        let answer = self.request(method, params);
        assert!(answer.get("error").is_none(), "{method}: {answer}");
        answer["result"].clone()
    }

    pub fn notify(&mut self, method: &str, params: Value) {
        let out = self
            .server
            .handle(&json!({ "jsonrpc": "2.0", "method": method, "params": params }));
        self.sent.extend(out);
    }

    pub fn open(&mut self, text: &str) {
        self.text = text.to_owned();
        self.version = 1;
        self.notify(
            "textDocument/didOpen",
            json!({ "textDocument": { "uri": URI, "languageId": "markdown", "version": 1, "text": text } }),
        );
    }

    /// The position of byte `byte` of the client's text, which is not
    /// between the `\r` and the `\n` of one break.
    pub fn position(&self, byte: usize) -> Value {
        let bytes = self.text.as_bytes();
        let (mut line, mut start, mut index) = (0, 0, 0);
        while index < byte {
            let width = match bytes[index] {
                b'\r' if bytes.get(index + 1) == Some(&b'\n') => 2,
                b'\r' | b'\n' => 1,
                _ => {
                    index += 1;
                    continue;
                }
            };
            index += width;
            line += 1;
            start = index;
        }
        assert!(index == byte, "a position inside a break");
        let column = &self.text[start..byte];
        let character = match self.encoding {
            Encoding::Utf8 => column.len(),
            Encoding::Utf16 => column.encode_utf16().count(),
        };
        json!({ "line": line, "character": character })
    }

    /// Replace bytes `start..end` of the text with `insert`.
    pub fn change(&mut self, start: usize, end: usize, insert: &str) {
        let range = json!({ "start": self.position(start), "end": self.position(end) });
        self.text.replace_range(start..end, insert);
        self.version += 1;
        self.notify(
            "textDocument/didChange",
            json!({
                "textDocument": { "uri": URI, "version": self.version },
                "contentChanges": [{ "range": range, "text": insert }],
            }),
        );
        assert!(
            !self
                .sent
                .iter()
                .any(|message| message["method"] == "window/showMessage"),
            "the server refused a change: {:?}",
            self.sent
        );
    }

    /// The last diagnostics the server published.
    pub fn diagnostics(&self) -> Value {
        self.sent
            .iter()
            .rev()
            .find(|message| message["method"] == "textDocument/publishDiagnostics")
            .map(|message| message["params"]["diagnostics"].clone())
            .expect("diagnostics were published")
    }

    pub fn doc(&self) -> Value {
        json!({ "uri": URI })
    }
}

/// A seeded generator (xorshift).
pub struct Seeded(pub u64);

impl Seeded {
    pub fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    pub fn below(&mut self, bound: usize) -> usize {
        usize::try_from(self.next() % (bound as u64)).expect("fits")
    }
}

/// Snippets that make and break syntax.
pub const SNIPPETS: &[&str] = &[
    "a",
    "b c",
    " ",
    "\n",
    "\n\n",
    "\r\n",
    "\r",
    "*",
    "**",
    "_",
    "~~",
    "`",
    "```\n",
    "$$",
    "#",
    "# ",
    "> ",
    "- ",
    "1. ",
    "| ",
    "|",
    "[",
    "]",
    "(",
    ")",
    "![",
    "](http://e.com)",
    "[r]",
    "[x][r]",
    "[r]: /r\n",
    "[^1]",
    "<",
    ">",
    "\\",
    "é",
    "😀",
    "文字",
    "{#id}",
    ":::",
    "    ",
    "\t",
    "---\n",
];

/// The char boundary at or before `at`, and not inside a `\r\n` break.
pub fn boundary(text: &str, mut at: usize) -> usize {
    while !text.is_char_boundary(at) {
        at -= 1;
    }
    if at > 0 && text[..at].ends_with('\r') && text[at..].starts_with('\n') {
        at -= 1;
    }
    at
}

/// One random edit of `client`'s text.
pub fn random_edit(client: &mut Client, seeded: &mut Seeded) {
    let len = client.text.len();
    let start = boundary(&client.text, seeded.below(len + 1));
    let kind = seeded.below(3);
    let end = if kind == 0 {
        start
    } else {
        boundary(&client.text, (start + seeded.below(12)).min(len)).max(start)
    };
    let insert = if kind == 1 {
        String::new()
    } else {
        SNIPPETS[seeded.below(SNIPPETS.len())].to_owned()
    };
    client.change(start, end, &insert);
}

/// The adversarial shapes, `n` units long.
pub fn shapes(n: usize) -> Vec<(&'static str, String)> {
    let mut out = Vec::new();
    let repeat = |unit: &dyn Fn(usize) -> String| (0..n).map(unit).collect::<String>();
    out.push((
        "paragraphs",
        repeat(&|i| format!("Para {i} with *em* and `code`.\n\n")),
    ));
    out.push((
        "long-paragraph",
        repeat(&|i| format!("line {i} of **one** paragraph\n")),
    ));
    out.push(("long-line", repeat(&|i| format!("word{i} **b{i}** "))));
    out.push((
        "headings",
        repeat(&|i| format!("{} Head {i}\n\ntext {i}\n\n", "#".repeat(1 + i % 3))),
    ));
    out.push(("tight-list", repeat(&|i| format!("- item {i} *x*\n"))));
    out.push((
        "nested-list",
        repeat(&|i| format!("{}- item {i}\n", "  ".repeat(i % 4))),
    ));
    out.push((
        "callout-blocks",
        repeat(&|i| format!("> quote {i} **s**\n")),
    ));
    out.push((
        "table-rows",
        format!(
            "| a | b |\n|---|---|\n{}",
            repeat(&|i| format!("| {i} | *{i}* |\n"))
        ),
    ));
    out.push((
        "wide-table",
        format!(
            "|{}\n|{}\n|{}\n",
            repeat(&|i| format!(" h{i} |")),
            repeat(&|_| "---|".to_owned()),
            repeat(&|i| format!(" c{i} |"))
        ),
    ));
    out.push((
        "fenced-code",
        format!(
            "```rust\n{}```\n",
            repeat(&|i| format!("let x{i} = {i};\n"))
        ),
    ));
    out.push((
        "footnote-blocks",
        repeat(&|i| format!("Call [^n{i}].\n\n[^n{i}]: Note {i}.\n\n")),
    ));
    out.push((
        "definition-blocks",
        repeat(&|i| format!("Term {i}\n: Body {i}\n\n")),
    ));
    out.push((
        "remote-reference",
        format!(
            "{}[r]: http://r.example \"R\"\n",
            repeat(&|i| format!("See [x{i}][r] and [y][r{i}].\n\n"))
        ),
    ));
    out.push((
        "cjk-paragraphs",
        repeat(&|i| format!("这是**“引号”**文字{i}。\n\n")),
    ));
    out
}
