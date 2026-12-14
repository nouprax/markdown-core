//! JSON-RPC dispatch, the lifecycle of the protocol, and the open documents
//! (`docs/architecture/language-server.md` §2).

use crate::document::Document;
use crate::facts::{TOKEN_MODIFIERS, TOKEN_TYPES};
use crate::features;
use crate::position::{to_byte, Position};
use markdown_core::session::{
    Base, DialectProfile, Feature, FeatureSet, ProfileChoice, ProfileError, SessionError, Unit,
};
use serde_json::{json, Value};
use std::collections::HashMap;

/// JSON-RPC and LSP error codes.
pub mod code {
    pub const INVALID_REQUEST: i64 = -32600;
    pub const METHOD_NOT_FOUND: i64 = -32601;
    pub const INVALID_PARAMS: i64 = -32602;
    pub const SERVER_NOT_INITIALIZED: i64 = -32002;
    pub const REQUEST_FAILED: i64 = -32803;
}

/// Where the server is in the protocol's lifecycle.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Stage {
    Waiting,
    Running,
    ShutDown,
}

/// An error answer.
#[derive(Debug)]
pub struct Failure {
    pub code: i64,
    pub message: String,
}

impl Failure {
    fn params(message: impl Into<String>) -> Self {
        Self {
            code: code::INVALID_PARAMS,
            message: message.into(),
        }
    }
}

type Answer = Result<Value, Failure>;

/// The language server: every open document, by URI.
#[derive(Debug)]
pub struct Server {
    stage: Stage,
    unit: Unit,
    choice: ProfileChoice,
    documents: HashMap<String, Document>,
    results: u64,
    /// The exit code, once `exit` came.
    pub exit: Option<i32>,
}

impl Default for Server {
    fn default() -> Self {
        Self {
            stage: Stage::Waiting,
            unit: Unit::Utf16,
            choice: ProfileChoice::of(Base::Core),
            documents: HashMap::new(),
            results: 0,
            exit: None,
        }
    }
}

/// The feature that `value` names: its name in `docs/specs/features.json`
/// ([`Feature::from_name`]) or its code.
fn feature(value: &Value) -> Result<Feature, Failure> {
    if let Some(code) = value.as_u64() {
        return u16::try_from(code)
            .ok()
            .and_then(Feature::from_code)
            .ok_or_else(|| Failure::params(format!("no feature has the code {code}")));
    }
    let name = value
        .as_str()
        .ok_or_else(|| Failure::params("a feature is a name or a code"))?;
    Feature::from_name(name).ok_or_else(|| Failure::params(format!("no feature is named {name}")))
}

/// The profile choice of `value`: `{ base, enable, disable }`.
fn choice(value: &Value) -> Result<ProfileChoice, Failure> {
    let base = match value.get("base").and_then(Value::as_str) {
        None => Base::Core,
        Some(name) if name.eq_ignore_ascii_case("core") => Base::Core,
        Some(name) if name.eq_ignore_ascii_case("commonmark") => Base::CommonMark,
        Some(name) => return Err(Failure::params(format!("no base is named {name}"))),
    };
    let set = |key: &str| -> Result<FeatureSet, Failure> {
        value
            .get(key)
            .and_then(Value::as_array)
            .map_or(&[][..], Vec::as_slice)
            .iter()
            .map(feature)
            .collect()
    };
    let choice = ProfileChoice {
        base,
        enable: set("enable")?,
        disable: set("disable")?,
    };
    profile(&choice)?;
    Ok(choice)
}

fn profile(choice: &ProfileChoice) -> Result<DialectProfile, Failure> {
    DialectProfile::from_choice(choice)
        .map_err(|error: ProfileError| Failure::params(format!("invalid profile: {error:?}")))
}

fn session_failure(error: &SessionError) -> Failure {
    Failure {
        code: code::REQUEST_FAILED,
        message: format!("the session refused the change: {error:?}"),
    }
}

fn uri_of(params: &Value) -> Result<&str, Failure> {
    params["textDocument"]["uri"]
        .as_str()
        .ok_or_else(|| Failure::params("textDocument.uri is missing"))
}

fn position_of(value: &Value) -> Result<Position, Failure> {
    let field = |name: &str| {
        value[name]
            .as_u64()
            .and_then(|number| usize::try_from(number).ok())
            .ok_or_else(|| Failure::params(format!("position.{name} is missing")))
    };
    Ok(Position {
        line: field("line")?,
        character: field("character")?,
    })
}

impl Server {
    /// Answer one message: the messages to send back, in order.
    pub fn handle(&mut self, message: &Value) -> Vec<Value> {
        let method = message["method"].as_str().unwrap_or_default();
        let params = &message["params"];
        let Some(id) = message.get("id").cloned() else {
            return self.notify(method, params);
        };
        if message.get("method").is_none() {
            // A response to a request of ours: the server sends none.
            return Vec::new();
        }
        let mut out = Vec::new();
        let answer = match (self.stage, method) {
            (Stage::Waiting, "initialize") => self.initialize(params),
            (Stage::Waiting, _) => Err(Failure {
                code: code::SERVER_NOT_INITIALIZED,
                message: "the server is not initialized".to_owned(),
            }),
            (Stage::ShutDown, _) => Err(Failure {
                code: code::INVALID_REQUEST,
                message: "the server is shut down".to_owned(),
            }),
            (Stage::Running, "initialize") => Err(Failure {
                code: code::INVALID_REQUEST,
                message: "the server is initialized".to_owned(),
            }),
            (Stage::Running, "shutdown") => {
                self.stage = Stage::ShutDown;
                Ok(Value::Null)
            }
            (Stage::Running, _) => self.request(method, params),
        };
        out.push(match answer {
            Ok(result) => json!({ "jsonrpc": "2.0", "id": id, "result": result }),
            Err(failure) => json!({
                "jsonrpc": "2.0",
                "id": id,
                "error": { "code": failure.code, "message": failure.message },
            }),
        });
        out
    }

    fn initialize(&mut self, params: &Value) -> Answer {
        let encodings = params["capabilities"]["general"]["positionEncodings"].as_array();
        self.unit = encodings
            .and_then(|list| {
                list.iter().find_map(|one| match one.as_str()? {
                    "utf-8" => Some(Unit::Utf8),
                    "utf-16" => Some(Unit::Utf16),
                    "utf-32" => Some(Unit::Utf32),
                    _ => None,
                })
            })
            .unwrap_or(Unit::Utf16);
        if let Some(options) = params["initializationOptions"].get("profile") {
            self.choice = choice(options)?;
        }
        self.stage = Stage::Running;
        let encoding = match self.unit {
            Unit::Utf8 => "utf-8",
            Unit::Utf16 => "utf-16",
            Unit::Utf32 => "utf-32",
        };
        Ok(json!({
            "capabilities": {
                "positionEncoding": encoding,
                "textDocumentSync": { "openClose": true, "change": 2 },
                "semanticTokensProvider": {
                    "legend": { "tokenTypes": TOKEN_TYPES, "tokenModifiers": TOKEN_MODIFIERS },
                    "range": true,
                    "full": { "delta": true },
                },
                "documentSymbolProvider": true,
                "foldingRangeProvider": true,
                "documentLinkProvider": { "resolveProvider": false },
                "hoverProvider": true,
                "definitionProvider": true,
                "referencesProvider": true,
                "documentHighlightProvider": true,
                "linkedEditingRangeProvider": true,
            },
            "serverInfo": { "name": "markdown-core-lsp", "version": env!("CARGO_PKG_VERSION") },
        }))
    }

    fn notify(&mut self, method: &str, params: &Value) -> Vec<Value> {
        if method == "exit" {
            self.exit = Some(i32::from(self.stage != Stage::ShutDown));
            return Vec::new();
        }
        if self.stage != Stage::Running {
            return Vec::new();
        }
        let done = match method {
            "textDocument/didOpen" => self.open(params),
            "textDocument/didChange" => self.change(params),
            "textDocument/didClose" => self.close(params),
            "workspace/didChangeConfiguration" => self.configure(params),
            _ => return Vec::new(),
        };
        match done {
            Ok(out) => out,
            Err(failure) => vec![json!({
                "jsonrpc": "2.0",
                "method": "window/showMessage",
                "params": { "type": 1, "message": failure.message },
            })],
        }
    }

    fn publish(&self, uri: &str) -> Value {
        let (diagnostics, version) =
            self.documents
                .get(uri)
                .map_or((Vec::new(), None), |document| {
                    (
                        features::diagnostics(document, self.unit),
                        Some(document.version),
                    )
                });
        let mut params = json!({ "uri": uri, "diagnostics": diagnostics });
        if let Some(version) = version {
            params["version"] = json!(version);
        }
        json!({ "jsonrpc": "2.0", "method": "textDocument/publishDiagnostics", "params": params })
    }

    fn open(&mut self, params: &Value) -> Result<Vec<Value>, Failure> {
        let uri = uri_of(params)?.to_owned();
        let text = params["textDocument"]["text"]
            .as_str()
            .ok_or_else(|| Failure::params("textDocument.text is missing"))?;
        let version = params["textDocument"]["version"]
            .as_i64()
            .unwrap_or_default();
        let document = Document::open(text, profile(&self.choice)?, version)
            .map_err(|error| session_failure(&error))?;
        self.documents.insert(uri.clone(), document);
        Ok(vec![self.publish(&uri)])
    }

    fn change(&mut self, params: &Value) -> Result<Vec<Value>, Failure> {
        let uri = uri_of(params)?.to_owned();
        let unit = self.unit;
        let document = self
            .documents
            .get_mut(&uri)
            .ok_or_else(|| Failure::params(format!("{uri} is not open")))?;
        let changes = params["contentChanges"]
            .as_array()
            .ok_or_else(|| Failure::params("contentChanges is missing"))?;
        for change in changes {
            let text = change["text"]
                .as_str()
                .ok_or_else(|| Failure::params("a change has no text"))?;
            let range = match change.get("range") {
                Some(range) => Some((position_of(&range["start"])?, position_of(&range["end"])?)),
                None => None,
            };
            document
                .change(range, text, unit)
                .map_err(|error| session_failure(&error))?;
        }
        if let Some(version) = params["textDocument"]["version"].as_i64() {
            document.version = version;
        }
        Ok(vec![self.publish(&uri)])
    }

    fn close(&mut self, params: &Value) -> Result<Vec<Value>, Failure> {
        let uri = uri_of(params)?.to_owned();
        self.documents.remove(&uri);
        Ok(vec![self.publish(&uri)])
    }

    fn configure(&mut self, params: &Value) -> Result<Vec<Value>, Failure> {
        let Some(options) = params["settings"]["markdownCore"].get("profile") else {
            return Ok(Vec::new());
        };
        let next = choice(options)?;
        if next == self.choice {
            return Ok(Vec::new());
        }
        self.choice = next;
        let mut uris: Vec<String> = self.documents.keys().cloned().collect();
        uris.sort();
        for uri in &uris {
            let document = self.documents.get_mut(uri).expect("an open document");
            document
                .set_profile(profile(&self.choice)?)
                .map_err(|error| session_failure(&error))?;
        }
        Ok(uris.iter().map(|uri| self.publish(uri)).collect())
    }

    fn request(&mut self, method: &str, params: &Value) -> Answer {
        const METHODS: &[&str] = &[
            "textDocument/semanticTokens/full",
            "textDocument/semanticTokens/full/delta",
            "textDocument/semanticTokens/range",
            "textDocument/documentSymbol",
            "textDocument/foldingRange",
            "textDocument/documentLink",
            "textDocument/hover",
            "textDocument/definition",
            "textDocument/references",
            "textDocument/documentHighlight",
            "textDocument/linkedEditingRange",
        ];
        if !METHODS.contains(&method) {
            return Err(Failure {
                code: code::METHOD_NOT_FOUND,
                message: format!("no method {method}"),
            });
        }
        let unit = self.unit;
        let uri = uri_of(params)?.to_owned();
        let document = self
            .documents
            .get_mut(&uri)
            .ok_or_else(|| Failure::params(format!("{uri} is not open")))?;
        let byte = |document: &Document| -> Result<usize, Failure> {
            Ok(to_byte(
                document.snapshot().source_text(),
                position_of(&params["position"])?,
                unit,
            ))
        };
        Ok(match method {
            "textDocument/semanticTokens/full" => {
                let data = features::semantic_tokens(document, unit, None);
                self.results += 1;
                let id = self.results.to_string();
                document.tokens = Some((id.clone(), data.clone()));
                json!({ "resultId": id, "data": data })
            }
            "textDocument/semanticTokens/full/delta" => {
                let data = features::semantic_tokens(document, unit, None);
                self.results += 1;
                let id = self.results.to_string();
                let previous = params["previousResultId"].as_str();
                let answer = match &document.tokens {
                    Some((last, old)) if Some(last.as_str()) == previous => json!({
                        "resultId": id,
                        "edits": features::token_edits(old, &data),
                    }),
                    _ => json!({ "resultId": id, "data": data }),
                };
                document.tokens = Some((id, data));
                answer
            }
            "textDocument/semanticTokens/range" => {
                let text = document.snapshot().source_text();
                let start = to_byte(text, position_of(&params["range"]["start"])?, unit);
                let end = to_byte(text, position_of(&params["range"]["end"])?, unit);
                let within = markdown_core::ast::Bounds::new(start, end.max(start));
                json!({ "data": features::semantic_tokens(document, unit, Some(within)) })
            }
            "textDocument/documentSymbol" => json!(features::symbols(document, unit)),
            "textDocument/foldingRange" => json!(features::folding(document)),
            "textDocument/documentLink" => json!(features::links(document, &uri, unit)),
            "textDocument/hover" => json!(features::hover(document, byte(document)?, unit)),
            "textDocument/definition" => {
                json!(features::definition(document, &uri, byte(document)?, unit))
            }
            "textDocument/references" => {
                let declaration = params["context"]["includeDeclaration"]
                    .as_bool()
                    .unwrap_or(false);
                json!(features::references(
                    document,
                    &uri,
                    byte(document)?,
                    declaration,
                    unit
                ))
            }
            "textDocument/documentHighlight" => {
                json!(features::highlights(document, byte(document)?, unit))
            }
            "textDocument/linkedEditingRange" => {
                json!(features::linked_editing(document, byte(document)?, unit))
            }
            _ => unreachable!("a method of METHODS"),
        })
    }

    /// The open document at `uri`.
    pub fn document(&self, uri: &str) -> Option<&Document> {
        self.documents.get(uri)
    }
}
