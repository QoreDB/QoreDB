// SPDX-License-Identifier: Apache-2.0

//! The console of the search engines, as its text is split before any driver.

/// Splits a multi-request console buffer into individual console commands. A new
/// command begins at each line starting with an HTTP method keyword, so JSON
/// bodies containing blank lines are never split mid-request.
pub fn split_requests(input: &str) -> Vec<String> {
    let is_method_line = |line: &str| {
        let mut parts = line.trim_start().split_whitespace();
        matches!(
            parts.next().unwrap_or("").to_ascii_uppercase().as_str(),
            "GET" | "POST" | "PUT" | "DELETE" | "HEAD"
        )
    };

    let mut blocks: Vec<String> = Vec::new();
    let mut current = String::new();
    for line in input.lines() {
        if is_method_line(line) && !current.trim().is_empty() {
            blocks.push(current.trim_end().to_string());
            current = String::new();
        }
        current.push_str(line);
        current.push('\n');
    }
    if !current.trim().is_empty() {
        blocks.push(current.trim_end().to_string());
    }
    blocks
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_requests_splits_on_method_lines() {
        let input = "GET /a/_search\n{\n  \"query\": {\n\n    \"match_all\": {}\n  }\n}\nPOST /b/_doc\n{\"x\":1}\nGET /_cat/indices";
        let blocks = split_requests(input);
        assert_eq!(blocks.len(), 3);
        assert!(blocks[0].starts_with("GET /a/_search"));
        // A blank line *inside* a JSON body must not split the request.
        assert!(blocks[0].contains("match_all"));
        assert!(blocks[1].starts_with("POST /b/_doc"));
        assert!(blocks[2].starts_with("GET /_cat/indices"));
    }

    #[test]
    fn split_requests_single_block() {
        assert_eq!(split_requests("GET /_cat/indices").len(), 1);
        assert_eq!(split_requests("SELECT * FROM books").len(), 1);
    }
}
