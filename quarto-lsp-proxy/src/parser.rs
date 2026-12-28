use serde_json::Value;
use std::collections::{HashMap, HashSet};
use url::Url;

/// A single fenced code chunk inside a `.qmd` document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodeChunk {
    /// Normalized lowercase language name (e.g. `"python"`, `"r"`, `"julia"`).
    pub lang: String,
    /// First content line (0-based, exclusive of opening fence).
    pub start_line: u32,
    /// One past last content line (0-based, exclusive of closing fence).
    pub end_line: u32,
    /// Leading whitespace width (in UTF-16 code units / ASCII spaces) stripped from the fence.
    pub indent: u32,
}

/// Result of parsing a `.qmd` document into chunks and line-aligned virtual documents.
#[derive(Debug, Clone)]
pub struct ParsedDocument {
    pub chunks: Vec<CodeChunk>,
    /// Map from normalized language name to the line-aligned virtual document text.
    pub virtual_texts: HashMap<String, String>,
    /// Per-language lookup of `(line -> indent)` for lines belonging to a chunk of that language.
    pub line_indents: HashMap<String, HashMap<u32, u32>>,
}

impl ParsedDocument {
    /// Parse a `.qmd` file's text into code chunks and line-aligned virtual documents.
    pub fn parse(text: &str) -> Self {
        let lines: Vec<&str> = text.split('\n').collect();
        let mut chunks = Vec::new();

        struct OpenFence {
            lang: String,
            fence_char: char,
            fence_len: usize,
            indent: usize,
            content_start: usize,
        }

        let mut open: Option<OpenFence> = None;

        for (idx, raw_line) in lines.iter().enumerate() {
            let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);

            if let Some(ref current) = open {
                if is_closing_fence(line, current.fence_char, current.fence_len) {
                    chunks.push(CodeChunk {
                        lang: current.lang.clone(),
                        start_line: current.content_start as u32,
                        end_line: idx as u32,
                        indent: current.indent as u32,
                    });
                    open = None;
                }
            } else if let Some((indent, fence_char, fence_len, info)) = parse_opening_fence(line) {
                if let Some(lang) = extract_language(info) {
                    open = Some(OpenFence {
                        lang,
                        fence_char,
                        fence_len,
                        indent,
                        content_start: idx + 1,
                    });
                }
            }
        }

        // If a fence is left unclosed at EOF, still include its content so typing in a new chunk works.
        if let Some(current) = open {
            chunks.push(CodeChunk {
                lang: current.lang,
                start_line: current.content_start as u32,
                end_line: lines.len() as u32,
                indent: current.indent as u32,
            });
        }

        // Collect all languages present
        let languages: HashSet<String> = chunks.iter().map(|c| c.lang.clone()).collect();
        let mut virtual_texts = HashMap::new();
        let mut line_indents: HashMap<String, HashMap<u32, u32>> = HashMap::new();

        for lang in languages {
            let mut vlines: Vec<String> = vec![String::new(); lines.len()];
            let mut indents = HashMap::new();

            for chunk in chunks.iter().filter(|c| c.lang == lang) {
                for line_idx in chunk.start_line..chunk.end_line {
                    let raw = lines
                        .get(line_idx as usize)
                        .copied()
                        .unwrap_or_default();
                    let clean = raw.strip_suffix('\r').unwrap_or(raw);
                    let stripped = strip_leading_whitespace(clean, chunk.indent as usize);
                    let removed = (clean.len() - stripped.len()) as u32;
                    vlines[line_idx as usize] = stripped.to_string();
                    indents.insert(line_idx, removed);
                }
            }

            virtual_texts.insert(lang.clone(), vlines.join("\n"));
            line_indents.insert(lang, indents);
        }

        Self {
            chunks,
            virtual_texts,
            line_indents,
        }
    }

    /// Find the chunk containing the given 0-based line, if any.
    pub fn chunk_at_line(&self, line: u32) -> Option<&CodeChunk> {
        self.chunks
            .iter()
            .find(|c| line >= c.start_line && line < c.end_line)
    }

    /// Return the indent removed on `line` for `lang` (returns `None` if `line` is not in a chunk of `lang`).
    pub fn indent_for(&self, lang: &str, line: u32) -> Option<u32> {
        self.line_indents.get(lang).and_then(|m| m.get(&line).copied())
    }
}

/// Strip up to `max_bytes` of leading ASCII spaces/tabs from `s`.
fn strip_leading_whitespace(s: &str, max_bytes: usize) -> &str {
    let mut removed = 0;
    for (byte_idx, ch) in s.char_indices() {
        if removed >= max_bytes {
            return &s[byte_idx..];
        }
        if ch == ' ' || ch == '\t' {
            removed += 1;
        } else {
            return &s[byte_idx..];
        }
    }
    ""
}

/// Parse an opening code fence line: optional leading spaces/tabs, 3+ backticks or tildes, info string.
fn parse_opening_fence(line: &str) -> Option<(usize, char, usize, &str)> {
    let trimmed_start = line.trim_start_matches([' ', '\t']);
    let indent = line.len() - trimmed_start.len();

    let first = trimmed_start.chars().next()?;
    if first != '`' && first != '~' {
        return None;
    }

    let fence_len = trimmed_start.chars().take_while(|&c| c == first).count();
    if fence_len < 3 {
        return None;
    }

    let info = &trimmed_start[fence_len..];
    // Per CommonMark, backtick info strings cannot contain backticks.
    if first == '`' && info.contains('`') {
        return None;
    }

    Some((indent, first, fence_len, info.trim()))
}

/// Check if a line closes an open fence.
fn is_closing_fence(line: &str, fence_char: char, min_len: usize) -> bool {
    let trimmed = line.trim_start_matches([' ', '\t']);
    let count = trimmed.chars().take_while(|&c| c == fence_char).count();
    if count < min_len {
        return false;
    }
    trimmed[count..].trim().is_empty()
}

/// Extract a normalized language name from a Quarto `{lang ...}` or Markdown `lang` info string.
pub fn extract_language(info: &str) -> Option<String> {
    let info = info.trim();
    if info.is_empty() {
        return None;
    }

    if let Some(rest) = info.strip_prefix('{') {
        // Quarto executable chunk: `{python}`, `{r label, echo=false}`, `{julia}`
        // Skip Pandoc attribute-only blocks like `{.class #id}`.
        let rest = rest.trim_start();
        if rest.starts_with('.') || rest.starts_with('#') || rest.is_empty() {
            return None;
        }
        let lang: String = rest
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '+' | '#'))
            .collect();
        if lang.is_empty() {
            None
        } else {
            Some(normalize_language(&lang))
        }
    } else {
        // Standard markdown fence: ```python
        let token = info.split_whitespace().next()?;
        if token.starts_with('.') || token.starts_with('#') {
            return None;
        }
        let lang: String = token
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '+' | '#'))
            .collect();
        if lang.is_empty() {
            None
        } else {
            Some(normalize_language(&lang))
        }
    }
}

pub fn normalize_language(raw: &str) -> String {
    match raw.to_ascii_lowercase().as_str() {
        "py" | "python3" => "python".to_string(),
        "r" => "r".to_string(),
        "js" | "ojs" => "javascript".to_string(),
        "ts" => "typescript".to_string(),
        "sh" => "bash".to_string(),
        "tex" => "latex".to_string(),
        other => other.to_string(),
    }
}

/// Default file extension for a language's virtual URI.
pub fn default_extension_for_lang(lang: &str) -> &str {
    match lang {
        "python" => "py",
        "r" => "R",
        "julia" => "jl",
        "javascript" => "js",
        "typescript" => "ts",
        "rust" => "rs",
        "bash" => "sh",
        "sql" => "sql",
        "latex" => "tex",
        other => other,
    }
}

/// Build a deterministic sibling virtual URI for a `.qmd` URI and language.
/// Example: `file:///tmp/doc.qmd` + `python` -> `file:///tmp/.doc.qmd.__quarto_virtual__.py`
pub fn make_virtual_uri(qmd_uri: &str, ext: &str) -> String {
    if let Ok(mut url) = Url::parse(qmd_uri) {
        let last = url
            .path_segments()
            .and_then(|mut s| s.next_back().map(str::to_string))
            .unwrap_or_else(|| "document.qmd".to_string());
        if let Ok(mut segments) = url.path_segments_mut() {
            segments.pop();
            segments.push(&format!(".{last}.__quarto_virtual__.{ext}"));
        } else {
            return format!("{qmd_uri}.__quarto_virtual__.{ext}");
        }
        return url.to_string();
    }
    format!("{qmd_uri}.__quarto_virtual__.{ext}")
}

/// Remap an LSP `Position` JSON object from virtual coordinates back to `.qmd` coordinates.
pub fn remap_position_to_qmd(pos: &mut Value, doc: &ParsedDocument, lang: &str) {
    if let Some(obj) = pos.as_object_mut() {
        if let (Some(line), Some(ch)) = (
            obj.get("line").and_then(Value::as_u64),
            obj.get("character").and_then(Value::as_u64),
        ) {
            let indent = doc.indent_for(lang, line as u32).unwrap_or(0) as u64;
            obj.insert("character".to_string(), Value::from(ch + indent));
        }
    }
}

/// Remap an LSP `Range` JSON object from virtual coordinates back to `.qmd` coordinates.
pub fn remap_range_to_qmd(range: &mut Value, doc: &ParsedDocument, lang: &str) {
    if let Some(obj) = range.as_object_mut() {
        if let Some(start) = obj.get_mut("start") {
            remap_position_to_qmd(start, doc, lang);
        }
        if let Some(end) = obj.get_mut("end") {
            remap_position_to_qmd(end, doc, lang);
        }
    }
}

/// Recursively rewrite any virtual URI references and adjust ranges in LSP responses
/// (works for `Hover`, `CompletionItem`/`CompletionList`, `Location`, `LocationLink`, etc.).
pub fn remap_response_to_qmd(
    value: &mut Value,
    virtual_uri: &str,
    qmd_uri: &str,
    doc: &ParsedDocument,
    lang: &str,
) {
    match value {
        Value::Array(arr) => {
            for item in arr.iter_mut() {
                remap_response_to_qmd(item, virtual_uri, qmd_uri, doc, lang);
            }
        }
        Value::Object(map) => {
            // Rewrite URI fields if they match the virtual URI
            let mut is_other_file = false;
            for uri_key in ["uri", "targetUri"] {
                if let Some(Value::String(s)) = map.get_mut(uri_key) {
                    if s == virtual_uri {
                        *s = qmd_uri.to_string();
                    } else {
                        is_other_file = true;
                    }
                }
            }

            // Only adjust ranges belonging to this virtual document (not external files like site-packages!)
            if !is_other_file {
                for range_key in [
                    "range",
                    "insert",
                    "replace",
                    "targetRange",
                    "targetSelectionRange",
                    "originSelectionRange",
                ] {
                    if let Some(r) = map.get_mut(range_key) {
                        remap_range_to_qmd(r, doc, lang);
                    }
                }
            }

            for (k, v) in map.iter_mut() {
                if matches!(
                    k.as_str(),
                    "range"
                        | "insert"
                        | "replace"
                        | "targetRange"
                        | "targetSelectionRange"
                        | "originSelectionRange"
                        | "uri"
                        | "targetUri"
                ) {
                    continue;
                }
                remap_response_to_qmd(v, virtual_uri, qmd_uri, doc, lang);
            }
        }
        _ => {}
    }
}

/// Filter and remap diagnostics from a child LSP's `textDocument/publishDiagnostics` params.
pub fn remap_diagnostics_to_qmd(
    diagnostics: Vec<Value>,
    virtual_uri: &str,
    qmd_uri: &str,
    doc: &ParsedDocument,
    lang: &str,
) -> Vec<Value> {
    diagnostics
        .into_iter()
        .filter_map(|mut diag| {
            let start_line = diag
                .pointer("/range/start/line")
                .and_then(Value::as_u64)? as u32;
            // Drop diagnostics that landed outside any chunk of this language
            doc.indent_for(lang, start_line)?;
            remap_response_to_qmd(&mut diag, virtual_uri, qmd_uri, doc, lang);
            Some(diag)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_quarto_and_markdown_chunks_with_options() {
        let qmd = "\
---
title: Test
---

# Heading

```{python}
import math
x = math.sqrt(4)
```

Some prose.

```{r my-plot, echo=false}
y <- 1 + 2
```

```{python}
z = x + 1
```
";
        let doc = ParsedDocument::parse(qmd);
        assert_eq!(doc.chunks.len(), 3);
        assert_eq!(doc.chunks[0].lang, "python");
        assert_eq!(doc.chunks[0].start_line, 7);
        assert_eq!(doc.chunks[0].end_line, 9);

        assert_eq!(doc.chunks[1].lang, "r");
        assert_eq!(doc.chunks[1].start_line, 14);
        assert_eq!(doc.chunks[1].end_line, 15);

        assert_eq!(doc.chunks[2].lang, "python");
        assert_eq!(doc.chunks[2].start_line, 18);
        assert_eq!(doc.chunks[2].end_line, 19);

        // Verify line alignment for Python virtual document
        let py = doc.virtual_texts.get("python").unwrap();
        let py_lines: Vec<&str> = py.split('\n').collect();
        assert_eq!(py_lines.len(), qmd.split('\n').count());
        assert_eq!(py_lines[7], "import math");
        assert_eq!(py_lines[8], "x = math.sqrt(4)");
        assert_eq!(py_lines[14], ""); // R line is blanked in Python doc
        assert_eq!(py_lines[18], "z = x + 1");

        // Verify chunk lookup
        assert!(doc.chunk_at_line(5).is_none());
        assert_eq!(doc.chunk_at_line(7).unwrap().lang, "python");
        assert_eq!(doc.chunk_at_line(14).unwrap().lang, "r");
    }

    #[test]
    fn handles_indented_chunks_and_coordinate_remapping() {
        let qmd = "- item\n  ```{python}\n  val = 42\n  ```\n";
        let doc = ParsedDocument::parse(qmd);
        assert_eq!(doc.chunks.len(), 1);
        assert_eq!(doc.chunks[0].indent, 2);

        let py = doc.virtual_texts.get("python").unwrap();
        let py_lines: Vec<&str> = py.split('\n').collect();
        assert_eq!(py_lines[2], "val = 42");
        assert_eq!(doc.indent_for("python", 2), Some(2));

        let qmd_uri = "file:///tmp/test.qmd";
        let virt_uri = make_virtual_uri(qmd_uri, "py");
        assert_eq!(virt_uri, "file:///tmp/.test.qmd.__quarto_virtual__.py");

        let mut loc = json!({
            "uri": virt_uri,
            "range": {
                "start": { "line": 2, "character": 0 },
                "end": { "line": 2, "character": 3 }
            }
        });
        remap_response_to_qmd(&mut loc, &virt_uri, qmd_uri, &doc, "python");
        assert_eq!(loc["uri"], qmd_uri);
        assert_eq!(loc["range"]["start"]["character"], 2);
        assert_eq!(loc["range"]["end"]["character"], 5);
    }

    #[test]
    fn skips_pandoc_attribute_blocks_and_filters_out_of_chunk_diagnostics() {
        let qmd = "```{.callout-note}\nnot code\n```\n```{python}\nx = 1\n```\n";
        let doc = ParsedDocument::parse(qmd);
        assert_eq!(doc.chunks.len(), 1);
        assert_eq!(doc.chunks[0].lang, "python");

        let qmd_uri = "file:///tmp/doc.qmd";
        let virt_uri = make_virtual_uri(qmd_uri, "py");
        let diags = vec![
            json!({
                "range": { "start": { "line": 0, "character": 0 }, "end": { "line": 0, "character": 1 } },
                "message": "outside chunk"
            }),
            json!({
                "range": { "start": { "line": 4, "character": 0 }, "end": { "line": 4, "character": 1 } },
                "message": "inside chunk"
            }),
        ];
        let mapped = remap_diagnostics_to_qmd(diags, &virt_uri, qmd_uri, &doc, "python");
        assert_eq!(mapped.len(), 1);
        assert_eq!(mapped[0]["message"], "inside chunk");
    }

    #[test]
    fn does_not_adjust_ranges_for_external_definition_uris() {
        let qmd = "  ```{python}\n  import os\n  ```\n";
        let doc = ParsedDocument::parse(qmd);
        let qmd_uri = "file:///tmp/doc.qmd";
        let virt_uri = make_virtual_uri(qmd_uri, "py");
        let mut ext_loc = json!({
            "uri": "file:///usr/lib/python3/os.py",
            "range": {
                "start": { "line": 1, "character": 0 },
                "end": { "line": 1, "character": 5 }
            }
        });
        remap_response_to_qmd(&mut ext_loc, &virt_uri, qmd_uri, &doc, "python");
        assert_eq!(ext_loc["uri"], "file:///usr/lib/python3/os.py");
        assert_eq!(ext_loc["range"]["start"]["character"], 0);
    }
}
