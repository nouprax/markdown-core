//! A language server for Markdown Core, built only from the parser's public
//! incremental session (`docs/architecture/language-server.md`).

#![deny(clippy::pedantic)]
#![allow(clippy::missing_panics_doc)]
#![allow(clippy::must_use_candidate)]
#![allow(clippy::too_many_lines)]

pub mod document;
pub mod facts;
pub mod features;
pub mod ledger;
pub mod position;
pub mod server;
pub mod transport;

pub use server::Server;

use std::io::{self, BufRead, Write};

/// Serve messages from `input` to `output` until `exit`, or until the input
/// ends: the exit code.
///
/// # Errors
///
/// An I/O error of either stream, or a message that is not framed JSON.
pub fn serve(input: &mut impl BufRead, output: &mut impl Write) -> io::Result<i32> {
    let mut server = Server::default();
    while let Some(message) = transport::read(input)? {
        for out in server.handle(&message) {
            transport::write(output, &out)?;
        }
        if let Some(code) = server.exit {
            return Ok(code);
        }
    }
    Ok(1)
}
