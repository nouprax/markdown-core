//! LSP base protocol framing: a `Content-Length` header, a blank line, and
//! a JSON body.

use serde_json::Value;
use std::io::{self, BufRead, Write};

/// The most bytes a body may have: a length past it is no message, not
/// a buffer to allocate.
pub const MAX_CONTENT_BYTES: usize = 128 * 1024 * 1024;

/// Read one message, or none at the end of the input.
///
/// # Errors
///
/// An I/O error, a header line with no `:`, headers that end without a
/// length or that the input ends in, a length past
/// [`MAX_CONTENT_BYTES`], or a body that is not JSON.
pub fn read(input: &mut impl BufRead) -> io::Result<Option<Value>> {
    let invalid = |what: &str| io::Error::new(io::ErrorKind::InvalidData, what.to_owned());
    let mut length = None;
    let mut line = String::new();
    let mut started = false;
    loop {
        line.clear();
        if input.read_line(&mut line)? == 0 {
            if started {
                return Err(invalid("the input ends in the headers of a message"));
            }
            return Ok(None);
        }
        started = true;
        let header = line.trim_end_matches(['\r', '\n']);
        if header.is_empty() {
            if length.is_some() {
                break;
            }
            return Err(invalid("the headers of a message have no Content-Length"));
        }
        let Some((name, value)) = header.split_once(':') else {
            return Err(invalid("a header line of a message has no ':'"));
        };
        if name.trim().eq_ignore_ascii_case("content-length") {
            let size = value
                .trim()
                .parse::<usize>()
                .map_err(|error| invalid(&error.to_string()))?;
            if size > MAX_CONTENT_BYTES {
                return Err(invalid("the Content-Length of a message is past the most"));
            }
            length = Some(size);
        }
    }
    let mut body = vec![0; length.expect("a length was read")];
    input.read_exact(&mut body)?;
    serde_json::from_slice(&body)
        .map(Some)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error.to_string()))
}

/// Write one message.
///
/// # Errors
///
/// An I/O error.
pub fn write(output: &mut impl Write, message: &Value) -> io::Result<()> {
    let body = message.to_string();
    write!(output, "Content-Length: {}\r\n\r\n{body}", body.len())?;
    output.flush()
}
