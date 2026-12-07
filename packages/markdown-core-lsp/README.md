# markdown-core-lsp

A language server for Markdown Core over stdio (LSP 3.17), built only from the
public interface of the Rust core (`packages/markdown-core-rs`): every edit
goes through the incremental session, and the server keeps what it read of
each part of each tile from one revision to the next by the session's diff
alone. The design, the interface it uses and the gaps in that interface are in
[`docs/architecture/language-server.md`](../../docs/architecture/language-server.md).

## Build and run

```sh
cargo build --release --locked --manifest-path packages/markdown-core-lsp/Cargo.toml
packages/markdown-core-lsp/target/release/markdown-core-lsp
```

The server reads framed JSON-RPC messages on stdin and writes them on stdout.

## Features

Incremental sync, semantic tokens (full, delta, range), diagnostics
(unresolved references, unclosed fences, unclosed and unmatched delimiters),
document symbols (headings), folding ranges, document links, hover,
definition and references of link references, document highlights and linked
editing of paired delimiters.

## Settings

The dialect is the Markdown Core profile unless the client names another, in
`initializationOptions` or in `workspace/didChangeConfiguration` under
`markdownCore`:

```json
{ "profile": { "base": "commonmark", "enable": ["Tables", "Strikethrough"], "disable": [] } }
```

`base` is `core` or `commonmark`; features are named as in
`docs/specs/features.json` or given by their code.

## Tests

```sh
cargo test --locked --manifest-path packages/markdown-core-lsp/Cargo.toml
```
