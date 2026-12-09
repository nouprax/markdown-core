//! `markdown-core-lsp`: the language server over stdio.

use std::io::{self, BufReader};

fn main() {
    let stdin = io::stdin();
    let mut input = BufReader::new(stdin.lock());
    let mut output = io::stdout().lock();
    let code = match markdown_core_lsp::serve(&mut input, &mut output) {
        Ok(code) => code,
        Err(error) => {
            eprintln!("markdown-core-lsp: {error}");
            1
        }
    };
    std::process::exit(code);
}
