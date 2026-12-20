//! Chronograph core (G0 skeleton).
#![forbid(unsafe_code)]

/// Crate version, shared with the Python package.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

#[cfg(test)]
mod tests {
    #[test]
    fn version_is_set() {
        assert_eq!(super::VERSION, "0.1.0");
    }
}
