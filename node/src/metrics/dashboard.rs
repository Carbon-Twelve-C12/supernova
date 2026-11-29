//! Embedded Node Operations Console HTML.
//!
//! Serves the self-contained obsidian neo-terminal dashboard stored in
//! `node/src/static/dashboard.html` with zero external CDN dependencies
//! (safe for air-gapped and private operator deployments).

/// Embedded HTML for the Supernova Node Operations Console.
pub const DASHBOARD_HTML: &str = include_str!("../static/dashboard.html");

/// Return the embedded Node Operations Console HTML document.
pub fn dashboard_html() -> &'static str {
    DASHBOARD_HTML
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_dashboard_is_non_empty_html() {
        let html = dashboard_html();
        assert!(!html.is_empty());
        assert!(html.contains("<!DOCTYPE html>") || html.contains("<html"));
    }
}
