use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use url::Url;

use crate::parser::ParsedDocument;

/// Token type indices matching the `semanticTokensProvider` legend:
/// 0 = "macro", 1 = "string", 2 = "label"
pub const TOKEN_TYPE_MACRO: u32 = 0;
pub const TOKEN_TYPE_STRING: u32 = 1;
pub const TOKEN_TYPE_LABEL: u32 = 2;

pub const SEMANTIC_TOKEN_TYPES: &[&str] = &["macro", "string", "label"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ColSpan {
    pub start: u32,
    pub end: u32,
}

impl ColSpan {
    pub fn len(&self) -> u32 {
        self.end.saturating_sub(self.start)
    }

    pub fn is_empty(&self) -> bool {
        self.start >= self.end
    }

    pub fn contains(&self, col: u32) -> bool {
        col >= self.start && col <= self.end
    }
}

/// A parsed `{{< include path >}}` shortcode on a single line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IncludeDirective {
    pub line: u32,
    pub full: ColSpan,
    pub open: ColSpan,
    pub keyword: ColSpan,
    pub path: ColSpan,
    pub close: ColSpan,
    pub raw_path: String,
}

/// A label definition found in a `.qmd` file (either `#| label: ...` or `{#...}`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LabelDef {
    pub id: String,
    pub uri: String,
    pub line: u32,
    pub start_col: u32,
    pub end_col: u32,
    pub caption: Option<String>,
    pub source_name: String,
}

/// A `@ref` cross-reference occurrence in Markdown prose.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReferenceOccurrence {
    pub line: u32,
    /// Span covering `@id` (including `@`).
    pub span: ColSpan,
    /// Identifier without the leading `@`.
    pub id: String,
}

fn byte_to_utf16_col(line: &str, byte_idx: usize) -> u32 {
    line[..byte_idx].encode_utf16().count() as u32
}

fn utf16_col_to_byte(line: &str, utf16_col: u32) -> usize {
    let mut acc = 0u32;
    for (byte_idx, ch) in line.char_indices() {
        if acc >= utf16_col {
            return byte_idx;
        }
        acc += ch.len_utf16() as u32;
    }
    line.len()
}

fn is_ref_id_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | ':')
}

fn is_email_or_ident_before_at(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-' | '@')
}

/// Compute byte ranges of inline backtick code spans on a single line so we can skip them.
fn inline_code_byte_ranges(line: &str) -> Vec<(usize, usize)> {
    let bytes = line.as_bytes();
    let mut ranges = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'`' {
            let start = i;
            let mut ticks = 0;
            while i < bytes.len() && bytes[i] == b'`' {
                ticks += 1;
                i += 1;
            }
            // Find matching closing run of exact length `ticks`
            let mut j = i;
            let mut found = None;
            while j < bytes.len() {
                if bytes[j] == b'`' {
                    let close_start = j;
                    let mut close_ticks = 0;
                    while j < bytes.len() && bytes[j] == b'`' {
                        close_ticks += 1;
                        j += 1;
                    }
                    if close_ticks == ticks {
                        found = Some(j);
                        break;
                    }
                    let _ = close_start;
                } else {
                    j += 1;
                }
            }
            if let Some(end) = found {
                ranges.push((start, end));
                i = end;
            }
        } else {
            i += 1;
        }
    }
    ranges
}

fn inside_ranges(pos: usize, ranges: &[(usize, usize)]) -> bool {
    ranges.iter().any(|&(s, e)| pos >= s && pos < e)
}

/// Parse all `{{< include <path> >}}` shortcodes outside fenced code chunks.
pub fn parse_includes(text: &str, parsed: &ParsedDocument) -> Vec<IncludeDirective> {
    let mut out = Vec::new();

    for (line_idx, raw_line) in text.split('\n').enumerate() {
        let line_num = line_idx as u32;
        if parsed.chunk_at_line(line_num).is_some() {
            continue;
        }
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        let code_ranges = inline_code_byte_ranges(line);

        let mut search_from = 0;
        while let Some(rel_open) = line[search_from..].find("{{<") {
            let open_start = search_from + rel_open;
            let open_end = open_start + 3;
            search_from = open_end;

            if inside_ranges(open_start, &code_ranges) {
                continue;
            }

            let Some(rel_close) = line[open_end..].find(">}}") else {
                break;
            };
            let close_start = open_end + rel_close;
            let close_end = close_start + 3;
            search_from = close_end;

            let inner = &line[open_end..close_start];
            let ws_before_kw = inner.len() - inner.trim_start().len();
            let after_ws = &inner[ws_before_kw..];
            if !after_ws.starts_with("include") {
                continue;
            }
            let after_kw = &after_ws["include".len()..];
            if after_kw.is_empty() || !after_kw.starts_with(char::is_whitespace) {
                continue;
            }

            let kw_start = open_end + ws_before_kw;
            let kw_end = kw_start + "include".len();

            let ws_before_path = after_kw.len() - after_kw.trim_start().len();
            let path_slice_start = kw_end + ws_before_path;
            let path_tail = &line[path_slice_start..close_start];
            let trimmed_tail = path_tail.trim_end();
            if trimmed_tail.is_empty() {
                continue;
            }

            let (path_byte_start, path_byte_end, raw_path) =
                if let Some(quoted_rest) = trimmed_tail.strip_prefix('"') {
                    if let Some(end_q) = quoted_rest.find('"') {
                        (
                            path_slice_start,
                            path_slice_start + 1 + end_q + 1,
                            quoted_rest[..end_q].to_string(),
                        )
                    } else {
                        continue;
                    }
                } else {
                    let token_len = trimmed_tail
                        .find(char::is_whitespace)
                        .unwrap_or(trimmed_tail.len());
                    (
                        path_slice_start,
                        path_slice_start + token_len,
                        trimmed_tail[..token_len].to_string(),
                    )
                };

            if raw_path.is_empty() {
                continue;
            }

            out.push(IncludeDirective {
                line: line_num,
                full: ColSpan {
                    start: byte_to_utf16_col(line, open_start),
                    end: byte_to_utf16_col(line, close_end),
                },
                open: ColSpan {
                    start: byte_to_utf16_col(line, open_start),
                    end: byte_to_utf16_col(line, open_end),
                },
                keyword: ColSpan {
                    start: byte_to_utf16_col(line, kw_start),
                    end: byte_to_utf16_col(line, kw_end),
                },
                path: ColSpan {
                    start: byte_to_utf16_col(line, path_byte_start),
                    end: byte_to_utf16_col(line, path_byte_end),
                },
                close: ColSpan {
                    start: byte_to_utf16_col(line, close_start),
                    end: byte_to_utf16_col(line, close_end),
                },
                raw_path,
            });
        }
    }

    out
}

/// Resolve a relative or absolute include path against the base `.qmd` file URI.
pub fn resolve_include_uri(base_qmd_uri: &str, raw_path: &str) -> Option<(String, PathBuf)> {
    let base_url = Url::parse(base_qmd_uri).ok()?;
    let base_path = base_url.to_file_path().ok()?;
    let target_path = if Path::new(raw_path).is_absolute() {
        PathBuf::from(raw_path)
    } else {
        base_path.parent()?.join(raw_path)
    };
    let normalized = normalize_path(&target_path);
    let target_url = Url::from_file_path(&normalized).ok()?;
    Some((target_url.to_string(), normalized))
}

fn normalize_path(path: &Path) -> PathBuf {
    let mut stack = Vec::new();
    for comp in path.components() {
        match comp {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                if !matches!(
                    stack.last(),
                    None | Some(std::path::Component::RootDir) | Some(std::path::Component::ParentDir)
                ) {
                    stack.pop();
                } else {
                    stack.push(comp);
                }
            }
            other => stack.push(other),
        }
    }
    stack.iter().collect()
}

fn source_display_name(uri: &str) -> String {
    Url::parse(uri)
        .ok()
        .and_then(|u| u.to_file_path().ok())
        .and_then(|p| p.file_name().map(|n| n.to_string_lossy().to_string()))
        .unwrap_or_else(|| uri.to_string())
}

/// Extract label definitions from a single `.qmd` document:
/// - `#| label: <id>` inside code chunks (with optional `#| fig-cap:` / `#| tbl-cap:` / `#| lst-cap:`)
/// - `{#<id> ...}` attribute blocks in Markdown prose
pub fn parse_labels(uri: &str, text: &str, parsed: &ParsedDocument) -> Vec<LabelDef> {
    let lines: Vec<&str> = text
        .split('\n')
        .map(|l| l.strip_suffix('\r').unwrap_or(l))
        .collect();
    let source_name = source_display_name(uri);
    let mut labels = Vec::new();

    for (line_idx, line) in lines.iter().enumerate() {
        let line_num = line_idx as u32;

        if let Some(chunk) = parsed.chunk_at_line(line_num) {
            // Inside a code chunk: check for `#| label: <id>`
            let trimmed = line.trim_start();
            if let Some(after_hashpipe) = trimmed.strip_prefix("#|") {
                let kv = after_hashpipe.trim_start();
                if let Some(rest) = kv.strip_prefix("label:") {
                    let val_raw = rest.trim();
                    let val_no_comment = val_raw.split(" #").next().unwrap_or(val_raw).trim();
                    let id = val_no_comment
                        .trim_matches('"')
                        .trim_matches('\'')
                        .trim()
                        .to_string();
                    if !id.is_empty() && id.chars().next().is_some_and(|c| c.is_ascii_alphabetic()) {
                        let byte_start = line.find(&id).unwrap_or(0);
                        let start_col = byte_to_utf16_col(line, byte_start);
                        let end_col = byte_to_utf16_col(line, byte_start + id.len());

                        // Look in the chunk's `#|` header lines for a caption
                        let caption = find_chunk_caption(&lines, chunk.start_line, chunk.end_line);

                        labels.push(LabelDef {
                            id,
                            uri: uri.to_string(),
                            line: line_num,
                            start_col,
                            end_col,
                            caption,
                            source_name: source_name.clone(),
                        });
                    }
                }
            }
        } else {
            // Outside code chunks: check for `{#id ...}` attribute syntax
            let code_ranges = inline_code_byte_ranges(line);
            let mut search_from = 0;
            while let Some(rel_brace) = line[search_from..].find('{') {
                let brace_start = search_from + rel_brace;
                search_from = brace_start + 1;

                if inside_ranges(brace_start, &code_ranges) {
                    continue;
                }
                // Skip Quarto shortcodes `{{< ... >}}`
                if line[brace_start..].starts_with("{{<") {
                    continue;
                }
                let Some(rel_close) = line[brace_start + 1..].find('}') else {
                    break;
                };
                let brace_end = brace_start + 1 + rel_close;
                let inner = &line[brace_start + 1..brace_end];

                // Find `#id` tokens inside `{...}`
                let mut pos = 0;
                while let Some(rel_hash) = inner[pos..].find('#') {
                    let hash_idx = pos + rel_hash;
                    let valid_boundary = hash_idx == 0
                        || inner[..hash_idx]
                            .chars()
                            .next_back()
                            .is_some_and(char::is_whitespace);
                    pos = hash_idx + 1;
                    if !valid_boundary {
                        continue;
                    }
                    let id: String = inner[pos..]
                        .chars()
                        .take_while(|&c| is_ref_id_char(c))
                        .collect();
                    if !id.is_empty() && id.chars().next().is_some_and(|c| c.is_ascii_alphabetic()) {
                        let abs_id_start = brace_start + 1 + pos;
                        let start_col = byte_to_utf16_col(line, abs_id_start);
                        let end_col = byte_to_utf16_col(line, abs_id_start + id.len());
                        let caption = extract_inline_caption(line, brace_start);
                        labels.push(LabelDef {
                            id,
                            uri: uri.to_string(),
                            line: line_num,
                            start_col,
                            end_col,
                            caption,
                            source_name: source_name.clone(),
                        });
                    }
                }

                search_from = brace_end + 1;
            }
        }
    }

    labels
}

fn find_chunk_caption(lines: &[&str], start_line: u32, end_line: u32) -> Option<String> {
    for idx in start_line..end_line {
        let line = lines.get(idx as usize)?.trim_start();
        let Some(after) = line.strip_prefix("#|") else {
            break;
        };
        let kv = after.trim_start();
        for key in ["fig-cap:", "tbl-cap:", "lst-cap:"] {
            if let Some(rest) = kv.strip_prefix(key) {
                let cap = rest.trim().trim_matches('"').trim_matches('\'').trim();
                if !cap.is_empty() {
                    return Some(cap.to_string());
                }
            }
        }
    }
    None
}

fn extract_inline_caption(line: &str, brace_start: usize) -> Option<String> {
    let before = line[..brace_start].trim();
    // Image caption: `![My caption](img.png)`
    if let Some(img_start) = before.rfind("![") {
        if let Some(close_bracket) = before[img_start + 2..].find(']') {
            let cap = before[img_start + 2..img_start + 2 + close_bracket].trim();
            if !cap.is_empty() {
                return Some(cap.to_string());
            }
        }
    }
    // Heading: `## Section Title`
    if before.starts_with('#') {
        let title = before.trim_start_matches('#').trim();
        if !title.is_empty() {
            return Some(title.to_string());
        }
    }
    // Table caption: `: Table Title`
    if let Some(rest) = before.strip_prefix(':') {
        let cap = rest.trim();
        if !cap.is_empty() && !cap.starts_with(':') {
            return Some(cap.to_string());
        }
    }
    None
}

/// Recursively collect labels from `root_uri` and all transitively included `.qmd` files.
/// Uses `open_texts` first (unsaved Zed buffers), falling back to reading from disk.
pub fn collect_labels_recursive(
    root_uri: &str,
    root_text: &str,
    root_parsed: &ParsedDocument,
    open_texts: &HashMap<String, String>,
) -> Vec<LabelDef> {
    let mut visited = HashSet::new();
    if let Ok(url) = Url::parse(root_uri) {
        if let Ok(path) = url.to_file_path() {
            visited.insert(normalize_path(&path));
        }
    }

    let mut all_labels = Vec::new();
    collect_labels_inner(
        root_uri,
        root_text,
        root_parsed,
        open_texts,
        &mut visited,
        &mut all_labels,
    );
    all_labels
}

fn collect_labels_inner(
    uri: &str,
    text: &str,
    parsed: &ParsedDocument,
    open_texts: &HashMap<String, String>,
    visited: &mut HashSet<PathBuf>,
    out: &mut Vec<LabelDef>,
) {
    out.extend(parse_labels(uri, text, parsed));

    for inc in parse_includes(text, parsed) {
        let Some((target_uri, target_path)) = resolve_include_uri(uri, &inc.raw_path) else {
            continue;
        };
        let key = fs::canonicalize(&target_path).unwrap_or_else(|_| target_path.clone());
        if !visited.insert(key) {
            continue;
        }

        let target_text = if let Some(open) = open_texts.get(&target_uri) {
            open.clone()
        } else if let Ok(disk) = fs::read_to_string(&target_path) {
            disk
        } else {
            continue;
        };

        let target_parsed = ParsedDocument::parse(&target_text);
        collect_labels_inner(
            &target_uri,
            &target_text,
            &target_parsed,
            open_texts,
            visited,
            out,
        );
    }
}

/// Parse all `@<id>` cross-references in prose (skipping code chunks, inline code, emails, and includes).
pub fn parse_references(text: &str, parsed: &ParsedDocument) -> Vec<ReferenceOccurrence> {
    let includes = parse_includes(text, parsed);
    let mut refs = Vec::new();

    for (line_idx, raw_line) in text.split('\n').enumerate() {
        let line_num = line_idx as u32;
        if parsed.chunk_at_line(line_num).is_some() {
            continue;
        }
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        let code_ranges = inline_code_byte_ranges(line);

        let mut i = 0;
        while let Some(rel_at) = line[i..].find('@') {
            let at_idx = i + rel_at;
            i = at_idx + 1;

            if inside_ranges(at_idx, &code_ranges) {
                continue;
            }
            if at_idx > 0 {
                if let Some(prev) = line[..at_idx].chars().next_back() {
                    if is_email_or_ident_before_at(prev) {
                        continue;
                    }
                }
            }

            let after = &line[at_idx + 1..];
            let id: String = after.chars().take_while(|&c| is_ref_id_char(c)).collect();
            if id.is_empty() || !id.chars().next().is_some_and(|c| c.is_ascii_alphabetic()) {
                continue;
            }

            let start_col = byte_to_utf16_col(line, at_idx);
            let end_col = byte_to_utf16_col(line, at_idx + 1 + id.len());

            // Don't treat `@` inside a `{{< include ... >}}` directive as a reference
            let overlaps_include = includes
                .iter()
                .any(|inc| inc.line == line_num && start_col < inc.full.end && end_col > inc.full.start);
            if overlaps_include {
                continue;
            }

            refs.push(ReferenceOccurrence {
                line: line_num,
                span: ColSpan {
                    start: start_col,
                    end: end_col,
                },
                id,
            });
            i = at_idx + 1 + refs.last().unwrap().id.len();
        }
    }

    refs
}

/// Find the `@ref` occurrence under `(line, character)`, if any.
pub fn reference_at_position(
    text: &str,
    parsed: &ParsedDocument,
    line: u32,
    character: u32,
) -> Option<ReferenceOccurrence> {
    parse_references(text, parsed)
        .into_iter()
        .find(|r| r.line == line && r.span.contains(character))
}

/// Find the label definition (`#| label: <id>` or `{#<id>}`) under `(line, character)`, if any.
pub fn label_at_position(
    uri: &str,
    text: &str,
    parsed: &ParsedDocument,
    line: u32,
    character: u32,
) -> Option<LabelDef> {
    parse_labels(uri, text, parsed)
        .into_iter()
        .find(|l| l.line == line && character >= l.start_col && character <= l.end_col)
}

/// Collect all `.qmd` files in `root_dir` (skipping hidden/build dirs), merged with `open_texts`
/// and any transitively included `.qmd` files from `current_uri`.
fn collect_qmd_documents(
    current_uri: &str,
    current_text: &str,
    current_parsed: &ParsedDocument,
    root_uri: Option<&Value>,
    open_texts: &HashMap<String, String>,
) -> HashMap<String, String> {
    let mut docs = HashMap::new();
    docs.insert(current_uri.to_string(), current_text.to_string());

    for (u, t) in open_texts {
        docs.insert(u.clone(), t.clone());
    }

    // Collect recursively included files from current_uri
    let mut visited = HashSet::new();
    if let Ok(url) = Url::parse(current_uri) {
        if let Ok(path) = url.to_file_path() {
            visited.insert(normalize_path(&path));
        }
    }
    collect_included_texts(current_uri, current_text, current_parsed, open_texts, &mut visited, &mut docs);

    // Also walk workspace root for `.qmd` files (so renaming `#| label: foo` inside an included child
    // file also updates `@foo` references in parent files that include it).
    if let Some(root_str) = root_uri.and_then(Value::as_str) {
        if let Ok(url) = Url::parse(root_str) {
            if let Ok(root_path) = url.to_file_path() {
                walk_qmd_dir(&root_path, open_texts, &mut docs);
            }
        }
    }

    docs
}

fn collect_included_texts(
    uri: &str,
    text: &str,
    parsed: &ParsedDocument,
    open_texts: &HashMap<String, String>,
    visited: &mut HashSet<PathBuf>,
    out: &mut HashMap<String, String>,
) {
    for inc in parse_includes(text, parsed) {
        let Some((target_uri, target_path)) = resolve_include_uri(uri, &inc.raw_path) else {
            continue;
        };
        let key = fs::canonicalize(&target_path).unwrap_or_else(|_| target_path.clone());
        if !visited.insert(key) {
            continue;
        }
        let target_text = if let Some(open) = open_texts.get(&target_uri) {
            open.clone()
        } else if let Ok(disk) = fs::read_to_string(&target_path) {
            disk
        } else {
            continue;
        };
        let target_parsed = ParsedDocument::parse(&target_text);
        out.insert(target_uri.clone(), target_text.clone());
        collect_included_texts(&target_uri, &target_text, &target_parsed, open_texts, visited, out);
    }
}

fn walk_qmd_dir(dir: &Path, open_texts: &HashMap<String, String>, out: &mut HashMap<String, String>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if path.is_dir() {
            if name_str.starts_with('.')
                || matches!(name_str.as_ref(), "target" | "node_modules" | "_site" | "_book" | "_freeze")
            {
                continue;
            }
            walk_qmd_dir(&path, open_texts, out);
        } else if path.extension().and_then(|e| e.to_str()) == Some("qmd") {
            if let Ok(url) = Url::from_file_path(&path) {
                let uri = url.to_string();
                if out.contains_key(&uri) {
                    continue;
                }
                if let Some(open) = open_texts.get(&uri) {
                    out.insert(uri, open.clone());
                } else if let Ok(disk) = fs::read_to_string(&path) {
                    out.insert(uri, disk);
                }
            }
        }
    }
}

/// Build an LSP `WorkspaceEdit` renaming a Quarto label (`#| label: <id>`, `{#<id>}`, and `@<id>`)
/// across the current document, included documents, and workspace `.qmd` files.
pub fn build_label_rename(
    current_uri: &str,
    current_text: &str,
    current_parsed: &ParsedDocument,
    root_uri: Option<&Value>,
    open_texts: &HashMap<String, String>,
    old_id: &str,
    raw_new_name: &str,
) -> Option<Value> {
    let new_id = raw_new_name
        .trim()
        .trim_start_matches('@')
        .trim_start_matches('#')
        .trim();
    if new_id.is_empty() {
        return None;
    }

    let docs = collect_qmd_documents(current_uri, current_text, current_parsed, root_uri, open_texts);
    let mut changes = serde_json::Map::new();

    for (uri, text) in docs {
        let parsed = ParsedDocument::parse(&text);
        let mut edits = Vec::new();

        for def in parse_labels(&uri, &text, &parsed) {
            if def.id == old_id {
                edits.push(json!({
                    "range": {
                        "start": { "line": def.line, "character": def.start_col },
                        "end": { "line": def.line, "character": def.end_col }
                    },
                    "newText": new_id
                }));
            }
        }

        for r in parse_references(&text, &parsed) {
            if r.id == old_id {
                edits.push(json!({
                    "range": {
                        "start": { "line": r.line, "character": r.span.start },
                        "end": { "line": r.line, "character": r.span.end }
                    },
                    "newText": format!("@{new_id}")
                }));
            }
        }

        if !edits.is_empty() {
            changes.insert(uri, Value::Array(edits));
        }
    }

    if changes.is_empty() {
        None
    } else {
        Some(json!({ "changes": changes }))
    }
}

/// Find the `{{< include ... >}}` directive under `(line, character)`, if any.
pub fn include_at_position(
    text: &str,
    parsed: &ParsedDocument,
    line: u32,
    character: u32,
) -> Option<IncludeDirective> {
    parse_includes(text, parsed)
        .into_iter()
        .find(|inc| inc.line == line && inc.full.contains(character))
}

/// If the cursor is right after `@` or inside an `@prefix` in prose, return `(at_col, prefix)`.
pub fn reference_prefix_at_cursor(
    text: &str,
    parsed: &ParsedDocument,
    line_num: u32,
    character: u32,
) -> Option<(u32, String)> {
    if parsed.chunk_at_line(line_num).is_some() {
        return None;
    }
    let raw_line = text.split('\n').nth(line_num as usize)?;
    let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
    let cursor_byte = utf16_col_to_byte(line, character);
    let code_ranges = inline_code_byte_ranges(line);
    if inside_ranges(cursor_byte, &code_ranges) {
        return None;
    }

    let before = &line[..cursor_byte];
    let mut start = cursor_byte;
    for (idx, ch) in before.char_indices().rev() {
        if is_ref_id_char(ch) {
            start = idx;
        } else if ch == '@' {
            if idx > 0 {
                if let Some(prev) = before[..idx].chars().next_back() {
                    if is_email_or_ident_before_at(prev) {
                        return None;
                    }
                }
            }
            let at_col = byte_to_utf16_col(line, idx);
            let prefix = before[start..].to_string();
            return Some((at_col, prefix));
        } else {
            return None;
        }
    }
    None
}

/// Build LSP completion items for `@` cross-references at `(line, character)`.
pub fn build_reference_completions(
    uri: &str,
    text: &str,
    parsed: &ParsedDocument,
    open_texts: &HashMap<String, String>,
    line: u32,
    character: u32,
) -> Option<Value> {
    let (at_col, prefix) = reference_prefix_at_cursor(text, parsed, line, character)?;
    let labels = collect_labels_recursive(uri, text, parsed, open_texts);
    let prefix_lower = prefix.to_ascii_lowercase();

    let mut seen_ids = HashSet::new();
    let mut items = Vec::new();

    for def in labels {
        if !prefix_lower.is_empty() && !def.id.to_ascii_lowercase().starts_with(&prefix_lower) {
            continue;
        }
        if !seen_ids.insert(def.id.clone()) {
            continue;
        }

        let detail = match &def.caption {
            Some(cap) => format!("{} — {}", def.source_name, cap),
            None => format!("{} (line {})", def.source_name, def.line + 1),
        };

        items.push(json!({
            "label": format!("@{}", def.id),
            "kind": 18, // CompletionItemKind::Reference
            "detail": detail,
            "filterText": format!("@{}", def.id),
            "textEdit": {
                "range": {
                    "start": { "line": line, "character": at_col },
                    "end": { "line": line, "character": character }
                },
                "newText": format!("@{}", def.id)
            }
        }));
    }

    Some(json!({
        "isIncomplete": false,
        "items": items
    }))
}

/// Build LSP `textDocument/documentLink` entries for all `{{< include ... >}}` directives.
pub fn build_document_links(uri: &str, text: &str, parsed: &ParsedDocument) -> Value {
    let links: Vec<Value> = parse_includes(text, parsed)
        .into_iter()
        .filter_map(|inc| {
            let (target_uri, _) = resolve_include_uri(uri, &inc.raw_path)?;
            Some(json!({
                "range": {
                    "start": { "line": inc.line, "character": inc.path.start },
                    "end": { "line": inc.line, "character": inc.path.end }
                },
                "target": target_uri,
                "tooltip": format!("Open included file {}", inc.raw_path)
            }))
        })
        .collect();

    Value::Array(links)
}

/// Build LSP `textDocument/semanticTokens/full` delta-encoded token array for includes and `@` refs.
pub fn build_semantic_tokens(text: &str, parsed: &ParsedDocument) -> Value {
    let mut raw_tokens: Vec<(u32, u32, u32, u32)> = Vec::new();

    for inc in parse_includes(text, parsed) {
        if !inc.open.is_empty() {
            raw_tokens.push((inc.line, inc.open.start, inc.open.len(), TOKEN_TYPE_MACRO));
        }
        if !inc.keyword.is_empty() {
            raw_tokens.push((
                inc.line,
                inc.keyword.start,
                inc.keyword.len(),
                TOKEN_TYPE_MACRO,
            ));
        }
        if !inc.path.is_empty() {
            raw_tokens.push((inc.line, inc.path.start, inc.path.len(), TOKEN_TYPE_STRING));
        }
        if !inc.close.is_empty() {
            raw_tokens.push((inc.line, inc.close.start, inc.close.len(), TOKEN_TYPE_MACRO));
        }
    }

    for r in parse_references(text, parsed) {
        if !r.span.is_empty() {
            raw_tokens.push((r.line, r.span.start, r.span.len(), TOKEN_TYPE_LABEL));
        }
    }

    raw_tokens.sort_by_key(|&(line, start, _, _)| (line, start));

    let mut data: Vec<u32> = Vec::with_capacity(raw_tokens.len() * 5);
    let mut prev_line = 0u32;
    let mut prev_start = 0u32;

    for (line, start, len, token_type) in raw_tokens {
        let delta_line = line - prev_line;
        let delta_start = if delta_line == 0 {
            start - prev_start
        } else {
            start
        };
        data.push(delta_line);
        data.push(delta_start);
        data.push(len);
        data.push(token_type);
        data.push(0); // tokenModifiers
        prev_line = line;
        prev_start = start;
    }

    json!({ "data": data })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_includes_with_various_spacing_and_quotes() {
        let qmd = "\
{{< include foo.qmd>}}
{{< include sub/bar.qmd >}}
{{< include \"spaced file.qmd\" >}}
```
{{< include ignored.qmd >}}
```
`{{< include inline_ignored.qmd >}}`
";
        let parsed = ParsedDocument::parse(qmd);
        let incs = parse_includes(qmd, &parsed);
        // Note: bare ``` without language isn't a language chunk, so test with ```{python}
        let _ = incs;

        let qmd2 = "\
{{< include foo.qmd>}}
{{< include sub/bar.qmd >}}
{{< include \"spaced file.qmd\" >}}
```{python}
# {{< include ignored.qmd >}}
```
`{{< include inline_ignored.qmd >}}`
";
        let parsed2 = ParsedDocument::parse(qmd2);
        let incs2 = parse_includes(qmd2, &parsed2);
        assert_eq!(incs2.len(), 3);
        assert_eq!(incs2[0].raw_path, "foo.qmd");
        assert_eq!(incs2[0].line, 0);
        assert_eq!(incs2[1].raw_path, "sub/bar.qmd");
        assert_eq!(incs2[1].line, 1);
        assert_eq!(incs2[2].raw_path, "spaced file.qmd");
        assert_eq!(incs2[2].line, 2);
    }

    #[test]
    fn extracts_chunk_and_attribute_labels_and_captions() {
        let qmd = "\
# Intro {#sec-intro}

![A nice chart](chart.png){#fig-chart}

```{python}
#| label: fig-plot
#| fig-cap: \"My Plot\"
import matplotlib.pyplot as plt
```

::: {#tbl-summary}
:::
";
        let parsed = ParsedDocument::parse(qmd);
        let labels = parse_labels("file:///tmp/doc.qmd", qmd, &parsed);
        assert_eq!(labels.len(), 4);
        assert_eq!(labels[0].id, "sec-intro");
        assert_eq!(labels[0].caption.as_deref(), Some("Intro"));
        assert_eq!(labels[1].id, "fig-chart");
        assert_eq!(labels[1].caption.as_deref(), Some("A nice chart"));
        assert_eq!(labels[2].id, "fig-plot");
        assert_eq!(labels[2].caption.as_deref(), Some("My Plot"));
        assert_eq!(labels[3].id, "tbl-summary");
    }

    #[test]
    fn ignores_emails_inline_code_and_code_chunks_for_references() {
        let qmd = "\
See @fig-plot and @tbl-summary.
Email user@example.com or `@fig-fake`.
```{python}
@decorator
def f(): pass
```
";
        let parsed = ParsedDocument::parse(qmd);
        let refs = parse_references(qmd, &parsed);
        assert_eq!(refs.len(), 2);
        assert_eq!(refs[0].id, "fig-plot");
        assert_eq!(refs[1].id, "tbl-summary");
    }

    #[test]
    fn recursive_includes_handle_cycles() {
        let base = std::env::temp_dir().join(format!("quarto_inc_cycle_{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();

        let a_path = base.join("a.qmd");
        let b_path = base.join("b.qmd");
        let a_text = "{{< include b.qmd >}}\n![A](a.png){#fig-a}\n";
        let b_text = "{{< include a.qmd >}}\n```{python}\n#| label: fig-b\n```\n";
        fs::write(&a_path, a_text).unwrap();
        fs::write(&b_path, b_text).unwrap();

        let a_uri = Url::from_file_path(&a_path).unwrap().to_string();
        let a_parsed = ParsedDocument::parse(a_text);
        let labels = collect_labels_recursive(&a_uri, a_text, &a_parsed, &HashMap::new());
        let ids: Vec<&str> = labels.iter().map(|l| l.id.as_str()).collect();
        assert_eq!(ids, vec!["fig-a", "fig-b"]);

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn builds_delta_encoded_semantic_tokens() {
        let qmd = "{{< include foo.qmd>}}\nSee @fig-one.\n";
        let parsed = ParsedDocument::parse(qmd);
        let tokens = build_semantic_tokens(qmd, &parsed);
        let data = tokens["data"].as_array().unwrap();
        // 4 tokens for include (open, keyword, path, close) + 1 token for @fig-one = 5 tokens * 5 = 25 ints
        assert_eq!(data.len(), 25);
        // Token 0: `{{<` at line 0, col 0, len 3, type MACRO (0)
        assert_eq!(data[0], 0);
        assert_eq!(data[1], 0);
        assert_eq!(data[2], 3);
        assert_eq!(data[3], TOKEN_TYPE_MACRO);
        // Token 2: `foo.qmd` type STRING (1)
        assert_eq!(data[13], TOKEN_TYPE_STRING);
        // Token 4: `@fig-one` on line 1 (delta_line=1), col 4, len 8, type LABEL (2)
        assert_eq!(data[20], 1);
        assert_eq!(data[21], 4);
        assert_eq!(data[22], 8);
        assert_eq!(data[23], TOKEN_TYPE_LABEL);
    }
}
