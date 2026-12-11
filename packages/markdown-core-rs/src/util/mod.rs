//! Utilities used when processing markdown.

pub mod char;
pub mod character_reference;
pub mod constant;
pub mod edit_map;
pub mod infer;
pub mod line;
#[cfg(any(test, feature = "kernel-harness"))]
pub mod parts;
pub mod properties;
pub mod row;
pub mod skip;
pub mod slice;
#[rustfmt::skip]
pub mod tables;
pub mod classes;
