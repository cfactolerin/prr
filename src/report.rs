use regex::Regex;
use serde::Serialize;
use std::collections::{HashMap, HashSet};

#[derive(Debug, Serialize, PartialEq, Clone, Copy)]
#[serde(rename_all = "lowercase")]
pub enum Anchor {
    Diff,
    Reference,
    None,
}

/// Whether the diff introduced the problem or the base branch already had
/// it. Pre-existing findings stay reportable but must not block the merge.
#[derive(Debug, Serialize, PartialEq, Clone, Copy)]
#[serde(rename_all = "kebab-case")]
pub enum Origin {
    Introduced,
    PreExisting,
}

#[derive(Debug, Serialize)]
pub struct Finding {
    pub id: String,
    pub title: String,
    pub trigger: String,
    pub severity: String,
    pub anchor: Anchor,
    pub origin: Origin,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub location: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub start_line: Option<u64>,
    pub why_it_matters: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub example_scenario: Option<String>,
    pub suggested_comment: String,
    pub suggested_fix: String,
    /// Internal flag — true when synthesized from a legacy Line
    /// Comments table. Not serialized; used by the diff verifier
    /// to skip these findings.
    #[serde(skip)]
    pub from_legacy: bool,
}

#[derive(Debug, Serialize)]
pub struct ParsedReport {
    pub verdict: String,
    pub confidence: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub confidence_reasoning: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub change_summary: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub overall_assessment: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code_quality: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub backwards_compatibility: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub change_stats: Option<ChangeStats>,
    pub findings: Vec<Finding>,
    pub line_comments: Vec<LineComment>,
    pub review_action: Option<String>,
    pub review_body: Option<String>,
}

#[derive(Debug, Default, Serialize, PartialEq)]
pub struct ChangeStats {
    pub files_changed: usize,
    pub files_added: usize,
    pub files_deleted: usize,
    pub files_renamed: usize,
    pub binary_files: usize,
    pub additions: usize,
    pub deletions: usize,
}

#[derive(Debug, Serialize)]
pub struct LineComment {
    pub checked: bool,
    pub path: String,
    pub line: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub start_line: Option<u64>,
    pub url: Option<String>,
    pub body: String,
}

pub fn parse_report(content: &str) -> ParsedReport {
    parse_report_inner(content, None)
}

pub fn parse_report_inner(content: &str, diff: Option<&str>) -> ParsedReport {
    let verdict = extract_section_value(content, "Verdict")
        .map(|v| {
            v.split_whitespace().next().unwrap_or("UNKNOWN").to_string()
        })
        .or_else(|| extract_inline_field(content, "Verdict"))
        .unwrap_or_else(|| "UNKNOWN".into());

    let confidence = extract_section_value(content, "Confidence")
        .map(|v| v.split_whitespace().next().unwrap_or("UNKNOWN").to_string())
        .or_else(|| extract_inline_field(content, "Verdict Confidence"))
        .or_else(|| extract_inline_field(content, "Confidence"))
        .unwrap_or_else(|| "UNKNOWN".into());

    let review_action = extract_review_action(content).or_else(|| {
        match verdict.as_str() {
            "APPROVE" => Some("Approve".into()),
            "REQUEST_CHANGES" => Some("Request Changes".into()),
            "COMMENT" => Some("Comment".into()),
            _ => None,
        }
    });

    let review_body = extract_review_body(content)
        .or_else(|| extract_verdict_body(content));

    let mut findings = parse_findings_section(content);

    if let Some(diff_text) = diff {
        let hunks = parse_diff_hunks(diff_text);
        verify_anchors(&mut findings, &hunks);
    }

    let (findings, line_comments) = if !findings.is_empty() {
        let lc = derive_line_comments(&findings);
        (findings, lc)
    } else {
        let legacy_lc = extract_line_comments(content);
        let synthesized = synthesize_findings_from_legacy(&legacy_lc);
        (synthesized, legacy_lc)
    };

    ParsedReport {
        verdict,
        confidence,
        confidence_reasoning: extract_section(content, "Confidence").and_then(|section| {
            let end = section.find(char::is_whitespace).unwrap_or(section.len());
            let reasoning = section[end..].trim().trim_start_matches(['—', '–', '-']).trim();
            (!reasoning.is_empty()).then(|| reasoning.to_string())
        }),
        change_summary: extract_section(content, "Change Summary"),
        overall_assessment: extract_section(content, "Overall Assessment"),
        code_quality: extract_section(content, "Code Quality"),
        backwards_compatibility: extract_section(content, "Backwards Compatibility"),
        change_stats: diff.map(change_stats),
        findings,
        line_comments,
        review_action,
        review_body,
    }
}

fn change_stats(diff: &str) -> ChangeStats {
    let mut stats = ChangeStats::default();
    let mut in_file = false;
    let mut in_hunk = false;
    for line in diff.lines() {
        if line.starts_with("diff --git ") {
            stats.files_changed += 1;
            in_file = true;
            in_hunk = false;
        } else if in_file && line.starts_with("@@ ") {
            in_hunk = true;
        } else if in_hunk {
            if line.starts_with('+') {
                stats.additions += 1;
            } else if line.starts_with('-') {
                stats.deletions += 1;
            }
        } else if in_file {
            if line.starts_with("new file mode ") {
                stats.files_added += 1;
            } else if line.starts_with("deleted file mode ") {
                stats.files_deleted += 1;
            } else if line.starts_with("rename from ") {
                stats.files_renamed += 1;
            } else if line.starts_with("Binary files ") || line == "GIT binary patch" {
                stats.binary_files += 1;
            }
        }
    }
    stats
}

fn extract_section(content: &str, heading: &str) -> Option<String> {
    let mut level = None;
    let mut lines = Vec::new();
    let mut fence = None;
    for line in content.lines() {
        let trimmed = line.trim_start();
        if let Some(marker @ ('`' | '~')) = trimmed.chars().next() {
            let width = trimmed.chars().take_while(|c| *c == marker).count();
            if width >= 3 {
                match fence {
                    None => fence = Some((marker, width)),
                    Some((open, size))
                        if open == marker && width >= size && trimmed[width..].trim().is_empty() =>
                    {
                        fence = None;
                    }
                    _ => {}
                }
            }
        }
        let depth = line.chars().take_while(|c| *c == '#').count();
        let is_heading = fence.is_none() && depth > 0 && line[depth..].starts_with(' ');
        if let Some(start) = level {
            if is_heading && depth <= start { break; }
            lines.push(line);
        } else if is_heading && (2..=3).contains(&depth) && line[depth..].trim() == heading {
            level = Some(depth);
        }
    }
    let section = lines.join("\n").trim().to_string();
    (!section.is_empty()).then_some(section)
}

fn verify_anchors(
    findings: &mut [Finding],
    hunks: &HashMap<String, Vec<DiffHunk>>,
) {
    for f in findings.iter_mut() {
        if f.from_legacy { continue; }
        let Some(path) = f.path.as_deref() else { continue; };
        let Some(line) = f.line else { continue; };
        let start = f.start_line.unwrap_or(line);
        let in_diff = hunks.get(path).is_some_and(|file_hunks| {
            file_hunks.iter().any(|hunk| {
                start >= hunk.start && start <= line && line < hunk.end
                    && hunk.added.iter().any(|added| (start..=line).contains(added))
            })
        });
        match (f.anchor, in_diff) {
            (Anchor::Diff, false) => {
                eprintln!(
                    "warning: finding {} ({}) labeled Anchor:diff but {} not in diff; downgrading to reference",
                    f.id, f.title, f.location.as_deref().unwrap_or("")
                );
                f.anchor = Anchor::Reference;
            }
            (Anchor::Reference, true) => {
                f.anchor = Anchor::Diff;
            }
            _ => {}
        }
    }
}

/// Build a LineComment for each diff-anchored Finding.
/// Findings with anchor == Reference or None are excluded — they
/// can't be posted as inline GitHub comments.
fn derive_line_comments(findings: &[Finding]) -> Vec<LineComment> {
    findings.iter()
        .filter(|f| f.anchor == Anchor::Diff)
        .filter_map(|f| {
            let path = f.path.clone()?;
            let line = f.line?;
            Some(LineComment {
                checked: true,
                path,
                line,
                start_line: f.start_line,
                url: None,
                body: f.suggested_comment.clone(),
            })
        })
        .collect()
}

/// Extract the first non-empty, non-heading line after a `## Heading` or `### Heading`.
fn extract_section_value(content: &str, heading: &str) -> Option<String> {
    let re = Regex::new(&format!(r"(?m)^#{{2,3}}\s+{}\s*$", regex::escape(heading))).ok()?;
    let m = re.find(content)?;
    for line in content[m.end()..].lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.starts_with('#') {
            break;
        }
        return Some(trimmed.to_string());
    }
    None
}

/// Extract the paragraph body from the Verdict section (skipping the verdict word line).
fn extract_verdict_body(content: &str) -> Option<String> {
    let re = Regex::new(r"(?m)^#{2,3}\s+Verdict\s*$").ok()?;
    let m = re.find(content)?;
    let mut lines = Vec::new();
    let mut skipped_value = false;
    for line in content[m.end()..].lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() && !skipped_value {
            continue;
        }
        if !skipped_value {
            // This is the verdict word line (e.g. "COMMENT"), skip it
            skipped_value = true;
            continue;
        }
        if trimmed.starts_with('#') {
            break;
        }
        lines.push(line);
    }
    let body = lines.join("\n").trim().to_string();
    if body.is_empty() { None } else { Some(body) }
}

/// Old format: `## Field: VALUE` on same line.
fn extract_inline_field(content: &str, name: &str) -> Option<String> {
    let pattern = format!(r"##\s*{}:\s*(.+)", regex::escape(name));
    Regex::new(&pattern).ok()?.captures(content).map(|c| c[1].trim().to_string())
}

/// Parse a line reference like "42", "600-601", or "610, 623" into (line, start_line).
/// Returns (end_line, Some(start_line)) for ranges/multi, or (line, None) for single.
/// Follows GitHub convention: `line` = end/last, `start_line` = beginning.
fn parse_line_ref(s: &str) -> (u64, Option<u64>) {
    let s = s.trim();

    // Comma-separated: "610, 623"
    if s.contains(',') {
        let nums: Vec<u64> = s.split(',')
            .filter_map(|p| p.trim().parse::<u64>().ok())
            .collect();
        if nums.len() >= 2 {
            return (*nums.last().unwrap(), Some(nums[0]));
        } else if nums.len() == 1 {
            return (nums[0], None);
        }
    }

    // Range: "600-601" or "600–601" (en-dash)
    for sep in ['-', '\u{2013}'] {
        if let Some((a, b)) = s.split_once(sep) {
            if let (Ok(first), Ok(last)) = (a.trim().parse::<u64>(), b.trim().parse::<u64>()) {
                return (last, Some(first));
            }
        }
    }

    // Single number
    (s.parse::<u64>().unwrap_or(0), None)
}

/// Synthesize Finding entries from a legacy Line Comments array
/// (one Finding per LineComment) so the skill sees a uniform
/// findings array regardless of report format.
fn synthesize_findings_from_legacy(legacy: &[LineComment]) -> Vec<Finding> {
    legacy.iter().enumerate().map(|(i, lc)| {
        Finding {
            id: format!("F-{:02}", i + 1),
            title: first_n_words(&lc.body, 8),
            trigger: "Code Change".into(),
            severity: "MED".into(),
            anchor: Anchor::Diff,
            origin: Origin::Introduced,
            location: Some(format!("{}:{}", lc.path, lc.line)),
            path: Some(lc.path.clone()),
            line: Some(lc.line),
            start_line: lc.start_line,
            why_it_matters: "(legacy report — not classified)".into(),
            example_scenario: None,
            suggested_comment: lc.body.clone(),
            suggested_fix: "(legacy report — no fix suggested)".into(),
            from_legacy: true,
        }
    }).collect()
}

fn first_n_words(s: &str, n: usize) -> String {
    s.split_whitespace().take(n).collect::<Vec<_>>().join(" ")
}

fn extract_line_comments(content: &str) -> Vec<LineComment> {
    // Line ref pattern: single (42), range (600-601), or comma-separated (610, 623)
    let line_ref = r#"\d+(?:\s*[,\-–]\s*\d+)*"#;

    // New table format: | `path/to/file` | 42 | Description | MED |
    //                   | `path/to/file` | 600-601 | Description | MED |
    //                   | `path/to/file` | 610, 623 | Description | MED |
    let new_table_re = Regex::new(
        &format!(r#"^\|\s*`([^`]+)`\s*\|\s*({})\s*\|\s*(.+?)\s*\|\s*(\w+)\s*\|$"#, line_ref)
    ).unwrap();

    // Old table format: | [x] | [path#L42](url) | body |
    let old_table_re = Regex::new(
        r#"^\|\s*\[([xX ])\]\s*\|\s*\[([^\]]+)\]\(([^)]+)\)\s*\|\s*(.+?)\s*\|$"#
    ).unwrap();

    // Bullet format: - `path:42` — body  or  - `path:600-601` — body
    let bullet_re = Regex::new(
        &format!(r#"^-\s*`([^`]+?):({})`\s*[—–\-]\s*(.+)$"#, line_ref)
    ).unwrap();

    let path_line_re = Regex::new(r"(.+)#L(\d+)").unwrap();

    let mut comments = Vec::new();
    let mut in_section = false;

    for line in content.lines() {
        if line.contains("## Line Comments") {
            in_section = true;
            continue;
        }
        if in_section && line.starts_with("## ") && !line.contains("Line Comments") {
            break;
        }
        if !in_section {
            continue;
        }

        // Try new table format first
        if let Some(caps) = new_table_re.captures(line) {
            let (line_num, start_line) = parse_line_ref(&caps[2]);
            comments.push(LineComment {
                checked: true,
                path: caps[1].to_string(),
                line: line_num,
                start_line,
                url: None,
                body: caps[3].trim().to_string(),
            });
        }
        // Try old table format
        else if let Some(caps) = old_table_re.captures(line) {
            let checked = caps[1].trim().eq_ignore_ascii_case("x");
            let display = &caps[2];
            let url = caps[3].to_string();
            let body = caps[4].trim().to_string();
            let (path, line_num) = if let Some(pl) = path_line_re.captures(display) {
                (pl[1].replace('`', ""), pl[2].parse::<u64>().unwrap_or(0))
            } else {
                (display.replace('`', ""), 0)
            };
            comments.push(LineComment {
                checked,
                path,
                line: line_num,
                start_line: None,
                url: Some(url),
                body,
            });
        }
        // Try bullet format
        else if let Some(caps) = bullet_re.captures(line) {
            let (line_num, start_line) = parse_line_ref(&caps[2]);
            comments.push(LineComment {
                checked: true,
                path: caps[1].to_string(),
                line: line_num,
                start_line,
                url: None,
                body: caps[3].trim().to_string(),
            });
        }
    }
    comments
}

fn extract_review_action(content: &str) -> Option<String> {
    let re = Regex::new(r"(?i)^-\s*\[([xX])\]\s*(Comment|Approve|Request Changes)\s*$").unwrap();
    let mut in_section = false;
    for line in content.lines() {
        if line.contains("### Review Action") {
            in_section = true;
            continue;
        }
        if in_section && line.starts_with("##") {
            break;
        }
        if in_section {
            if let Some(caps) = re.captures(line) {
                return Some(caps[2].trim().to_string());
            }
        }
    }
    None
}

fn extract_review_body(content: &str) -> Option<String> {
    let mut in_body = false;
    let mut lines = Vec::new();
    for line in content.lines() {
        if line.contains("### Comment Body") {
            in_body = true;
            continue;
        }
        if in_body && line.starts_with("##") {
            break;
        }
        if in_body {
            lines.push(line);
        }
    }
    let body = lines.join("\n").trim().to_string();
    if body.is_empty() {
        None
    } else {
        Some(body)
    }
}

/// Find the Findings section heading and its level.
/// Returns (start_byte_after_heading, heading_level) where heading_level
/// is 2 or 3. `None` if no Findings section.
fn find_findings_section(content: &str) -> Option<(usize, u32)> {
    let re = Regex::new(r"(?m)^(##|###)\s+Findings\s*$").ok()?;
    let m = re.captures(content)?;
    let level = m.get(1).unwrap().as_str().len() as u32;
    let end = m.get(0).unwrap().end();
    Some((end, level))
}

/// Parse the `- **Key:** value` bullets of a finding block.
///
/// A value runs until the next top-level bullet or the end of the block.
/// Line breaks are kept, and so is any indentation deeper than the
/// bullet's own content column: `Why this matters` nests labelled
/// sub-bullets, and the skill prints the captured value verbatim.
/// A line starting with `#` is treated as content, not a heading, because
/// bullet values carry code snippets and a shell comment is indistinguishable
/// from a markdown heading at this level.
///
/// Because nothing but the next bullet ends a value, prose sitting after the
/// last bullet of a block is absorbed into that bullet. Findings are not
/// supposed to carry trailing prose, and a lookahead to catch it costs more
/// than it saves.
fn parse_finding_bullets(block: &str) -> std::collections::HashMap<String, String> {
    let bullet_re = Regex::new(r"^-(\s*)\*\*([^:*]+):\*\*\s*(.*)$").unwrap();
    let mut out: std::collections::HashMap<String, String> = std::collections::HashMap::new();
    let mut current_key: Option<String> = None;
    let mut current_val: Vec<String> = Vec::new();
    let mut content_col = 0usize;

    let flush = |key: &mut Option<String>,
                 val: &mut Vec<String>,
                 out: &mut std::collections::HashMap<String, String>| {
        if let Some(k) = key.take() {
            out.insert(k, val.join("\n").trim_matches('\n').to_string());
        }
        val.clear();
    };

    for line in block.lines() {
        let trimmed = line.trim_end();
        if let Some(caps) = bullet_re.captures(trimmed) {
            flush(&mut current_key, &mut current_val, &mut out);
            content_col = 1 + caps[1].len();
            current_key = Some(caps[2].trim().to_lowercase());
            let initial = caps[3].trim().to_string();
            if !initial.is_empty() {
                current_val.push(initial);
            }
        } else if current_key.is_some() {
            current_val.push(dedent(trimmed, content_col));
        }
        // Lines outside any bullet are ignored.
    }
    flush(&mut current_key, &mut current_val, &mut out);
    out
}

/// Drop the list indentation a continuation line needs to stay inside its
/// bullet. The value is printed and posted outside any list, where that
/// indent is no longer structural — it arrives as a stray two spaces in
/// front of every paragraph after the first. Anything deeper than the
/// bullet's content column is relative structure — nested sub-bullets, an
/// indented code block — and survives.
fn dedent(line: &str, width: usize) -> String {
    let leading = line.len() - line.trim_start_matches(' ').len();
    line[leading.min(width)..].to_string()
}

fn parse_origin(s: &str) -> Option<Origin> {
    match s.trim().to_lowercase().as_str() {
        "introduced" => Some(Origin::Introduced),
        "pre-existing" => Some(Origin::PreExisting),
        _ => None,
    }
}

fn parse_anchor(s: &str) -> Option<Anchor> {
    match s.trim().to_lowercase().as_str() {
        "diff" => Some(Anchor::Diff),
        "reference" => Some(Anchor::Reference),
        "none" => Some(Anchor::None),
        _ => None,
    }
}

/// Parse a Location string like "path/to/file:42" or "path:100-105"
/// or "path:610, 623". Older reports may append semicolon-separated
/// citations; only the first location is the navigation and posting anchor.
/// Strips surrounding backticks. Returns
/// (path, end_line, optional_start_line). Returns None if no ":N"
/// suffix or N is unparseable.
fn parse_location(loc: &str) -> Option<(String, u64, Option<u64>)> {
    let primary = loc.split(';').next()?;
    let trimmed = primary.trim().trim_matches('`');
    let (path, rest) = trimmed.rsplit_once(':')?;
    let (end, start) = parse_line_ref(rest);
    if end == 0 { return None; }
    Some((path.to_string(), end, start))
}

struct DiffHunk {
    start: u64,
    end: u64,
    added: HashSet<u64>,
}

fn parse_diff_hunks(diff: &str) -> HashMap<String, Vec<DiffHunk>> {
    let mut out: HashMap<String, Vec<DiffHunk>> = HashMap::new();
    let hunk_re = Regex::new(r"^@@ -\d+(?:,\d+)? \+(\d+)(?:,\d+)? @@").unwrap();

    let mut current_path: Option<String> = None;
    let mut current_line: u64 = 0;
    let mut in_hunk = false;

    for line in diff.lines() {
        if line.starts_with("diff --git ") {
            current_path = None;
            in_hunk = false;
            continue;
        }
        if !in_hunk && line.starts_with("+++ ") {
            let rest = &line[4..];
            let path = rest.strip_prefix("b/").unwrap_or(rest).trim();
            if path == "/dev/null" {
                current_path = None;
            } else {
                current_path = Some(path.to_string());
            }
            current_line = 0;
            continue;
        }
        if let Some(caps) = hunk_re.captures(line) {
            current_line = caps[1].parse().unwrap_or(0);
            if let Some(path) = &current_path {
                out.entry(path.clone()).or_default().push(DiffHunk {
                    start: current_line,
                    end: current_line,
                    added: HashSet::new(),
                });
            }
            in_hunk = true;
            continue;
        }

        if !in_hunk { continue; }
        let Some(hunk) = current_path.as_ref()
            .and_then(|path| out.get_mut(path))
            .and_then(|file_hunks| file_hunks.last_mut()) else { continue; };
        if line.starts_with('+') {
            hunk.added.insert(current_line);
            current_line += 1;
        } else if line.starts_with(' ') {
            current_line += 1;
        }
        hunk.end = current_line;
    }
    out
}

const KNOWN_TRIGGERS: &[&str] = &[
    "Acceptance Criteria",
    "Code Change",
    "Code Quality",
    "Logic Bug",
    "Security",
    "Performance",
    "Missing Test",
    "Missing Doc / Error Handling",
];

/// The `Why this matters` slot labels, lowercased to match the keys
/// `parse_finding_bullets` produces.
const SLOT_LABELS: [&str; 6] = [
    "previous behavior",
    "on this branch",
    "what this adds",
    "existing behavior",
    "what's wrong",
    "what's missing",
];

/// `bullets` is the finding's raw bullet map. Sub-bullets written at
/// column 0 parse as top-level bullets of their own, which empties
/// `why_it_matters`; their labels turning up as keys is what separates
/// that from a finding that never wrote the block.
fn validate_finding(
    f: &Finding,
    bullets: &HashMap<String, String>,
) -> Result<(), String> {
    if !KNOWN_TRIGGERS.iter().any(|t| t.eq_ignore_ascii_case(&f.trigger)) {
        return Err(format!("unknown Trigger '{}'", f.trigger));
    }
    if f.severity.is_empty() {
        return Err("missing Severity".into());
    }
    if f.why_it_matters.is_empty() {
        if SLOT_LABELS.iter().any(|l| bullets.contains_key(*l)) {
            return Err(
                "'Why this matters' is empty — its sub-bullets must be \
                 indented two spaces"
                    .into(),
            );
        }
        return Err("missing 'Why this matters'".into());
    }
    if f.suggested_comment.is_empty() {
        return Err("missing 'Suggested comment'".into());
    }
    if f.suggested_fix.is_empty() {
        return Err("missing 'Suggested fix'".into());
    }
    match f.anchor {
        Anchor::Diff | Anchor::Reference => {
            if f.location.is_none() {
                return Err(format!("Anchor: {:?} requires a Location", f.anchor));
            }
        }
        Anchor::None => {
            if f.location.is_some() {
                return Err("Anchor: none must not have a Location".into());
            }
        }
    }
    Ok(())
}

/// Top-level: parse the Findings section and return its findings.
/// Returns an empty Vec if no Findings section is present.
pub fn parse_findings_section(content: &str) -> Vec<Finding> {
    let Some((start, level)) = find_findings_section(content) else {
        return Vec::new();
    };
    let body = &content[start..];

    let trigger_level = level + 1;
    let finding_level = level + 2;

    let trigger_re = Regex::new(&format!(
        r"(?m)^{}\s+Trigger:\s*(.+?)\s*$",
        "#".repeat(trigger_level as usize)
    )).unwrap();
    let finding_re = Regex::new(&format!(
        r"(?m)^{}\s+(F-\d+)\s+[—\-]\s+(.+?)\s*$",
        "#".repeat(finding_level as usize)
    )).unwrap();
    // Stop at any heading at the Findings level or shallower.
    let stop_re = Regex::new(&format!(
        r"(?m)^#{{1,{}}}\s+",
        level
    )).unwrap();

    let search_end = stop_re.find(body).map(|m| m.start()).unwrap_or(body.len());
    let scope = &body[..search_end];

    // Collect Trigger and Finding heading positions, interleaved.
    let mut events: Vec<(usize, &str)> = Vec::new();
    for m in trigger_re.captures_iter(scope) {
        events.push((m.get(0).unwrap().start(), "T"));
    }
    for m in finding_re.captures_iter(scope) {
        events.push((m.get(0).unwrap().start(), "F"));
    }
    events.sort_by_key(|&(p, _)| p);
    // Sentinel so we always have a next-position bound.
    events.push((scope.len(), "END"));

    let mut findings = Vec::new();
    let mut current_trigger: Option<String> = None;
    for window in events.windows(2) {
        let (start_idx, kind) = window[0];
        let (next_start, _) = window[1];
        let line_end = scope[start_idx..]
            .find('\n')
            .map(|i| start_idx + i)
            .unwrap_or(scope.len());
        let heading_line = &scope[start_idx..line_end];

        if kind == "T" {
            let caps = trigger_re.captures(heading_line).unwrap();
            current_trigger = Some(caps[1].to_string());
            continue;
        }
        if kind == "F" {
            let caps = finding_re.captures(heading_line).unwrap();
            let Some(trigger) = current_trigger.clone() else { continue; };
            let block = &scope[line_end..next_start];
            let bullets = parse_finding_bullets(block);

            let severity = bullets.get("severity")
                .map(|s| s.trim().to_string())
                .unwrap_or_default();
            let anchor_str = bullets.get("anchor").cloned().unwrap_or_default();
            let anchor = match parse_anchor(&anchor_str) {
                Some(a) => a,
                None => {
                    eprintln!(
                        "warning: skipping finding {} — unknown Anchor '{}'",
                        &caps[1], anchor_str
                    );
                    continue;
                }
            };
            // Defaulting to Introduced keeps reports written before Origin
            // existed parseable, and errs toward treating a finding as blocking.
            let origin = match bullets.get("origin") {
                Some(raw) => parse_origin(raw).unwrap_or_else(|| {
                    eprintln!(
                        "warning: finding {} has unknown Origin '{}'; treating it as introduced",
                        &caps[1], raw
                    );
                    Origin::Introduced
                }),
                None => {
                    eprintln!(
                        "warning: finding {} has no Origin; treating it as introduced",
                        &caps[1]
                    );
                    Origin::Introduced
                }
            };
            let location = bullets.get("location")
                .map(|s| s.trim().trim_matches('`').to_string());
            let why = bullets.get("why this matters").cloned().unwrap_or_default();
            let example_scenario = bullets
                .get("example scenario")
                .filter(|scenario| !scenario.is_empty())
                .cloned();
            let sc = bullets.get("suggested comment").cloned().unwrap_or_default();
            let sf = bullets.get("suggested fix").cloned().unwrap_or_default();

            let (path, line, start_line) = location.as_deref()
                .and_then(parse_location)
                .map(|(p, l, s)| (Some(p), Some(l), s))
                .unwrap_or((None, None, None));

            let finding = Finding {
                id: caps[1].to_string(),
                title: caps[2].to_string(),
                trigger,
                severity,
                anchor,
                origin,
                location,
                path,
                line,
                start_line,
                why_it_matters: why,
                example_scenario,
                suggested_comment: sc,
                suggested_fix: sf,
                from_legacy: false,
            };

            match validate_finding(&finding, &bullets) {
                Ok(()) => findings.push(finding),
                Err(msg) => eprintln!(
                    "warning: skipping finding {} ({}): {}",
                    finding.id, finding.title, msg
                ),
            }
        }
    }
    findings
}

pub fn parse_and_print(report_path: &str, diff_path: Option<&str>) -> Result<(), Box<dyn std::error::Error>> {
    let content = std::fs::read_to_string(report_path)?;
    let diff = match diff_path {
        Some(p) => match std::fs::read_to_string(p) {
            Ok(text) => Some(text),
            Err(e) => {
                eprintln!("warning: diff unreadable at {p} ({e}) — verification skipped");
                None
            }
        },
        None => None,
    };
    let report = parse_report_inner(&content, diff.as_deref());
    println!("{}", serde_json::to_string_pretty(&report)?);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn briefing_sections_are_separate_from_findings_and_posted_body() {
        let content = r#"## Final Report

### Verdict

APPROVE

Restore the existing reader contract.

### Confidence

HIGH

Direct field wiring; application tests were not executed.

### Change Summary

Populate the field read by the checker.

### Overall Assessment

The narrow fix preserves the existing consumer.

### Code Quality

No concrete issue identified.

#### Scope

No unrelated modernization is needed.

### Backwards Compatibility

Intended: restore metrics without changing their calculation.

### Findings

None identified.

### Review Action

Approve.
"#;
        let report = parse_report(content);
        assert_eq!(report.verdict, "APPROVE");
        assert_eq!(report.confidence, "HIGH");
        assert_eq!(report.confidence_reasoning.as_deref(), Some("Direct field wiring; application tests were not executed."));
        assert_eq!(report.change_summary.as_deref(), Some("Populate the field read by the checker."));
        assert_eq!(report.overall_assessment.as_deref(), Some("The narrow fix preserves the existing consumer."));
        assert!(report.code_quality.as_deref().unwrap().contains("#### Scope"));
        assert_eq!(report.backwards_compatibility.as_deref(), Some("Intended: restore metrics without changing their calculation."));
        assert!(report.findings.is_empty());
        assert!(report.line_comments.is_empty());
        assert_eq!(report.review_body.as_deref(), Some("Restore the existing reader contract."));
        assert!(report.change_stats.is_none());
    }

    #[test]
    fn older_reports_omit_unassessed_briefing_fields() {
        let report = parse_report("## Verdict\n\nAPPROVE\n\n## Confidence\n\nMEDIUM — Static evidence only.\n\n## Findings\n\nNone identified.\n");
        assert_eq!(report.confidence, "MEDIUM");
        assert_eq!(report.confidence_reasoning.as_deref(), Some("Static evidence only."));
        let json = serde_json::to_value(&report).unwrap();
        for field in ["change_summary", "overall_assessment", "code_quality", "backwards_compatibility", "change_stats"] {
            assert!(json.get(field).is_none(), "unexpected {field}");
        }
        assert!(parse_report("## Confidence\n\nLOW\n").confidence_reasoning.is_none());
    }

    #[test]
    fn local_statistics_never_become_findings_or_the_posted_review_body() {
        let report = parse_report(r#"## Final Report

### Verdict

APPROVE

The implementation matches the requirements.

### Findings

None identified.

### Review Statistics

```json
{"version":1,"agreement":{"status":"reached","round":0,"reason":"Matching reviews"},"assessments":[]}
```
"#);
        assert!(report.findings.is_empty());
        assert!(report.line_comments.is_empty());
        assert_eq!(report.review_body.as_deref(), Some("The implementation matches the requirements."));
    }

    #[test]
    fn briefing_sections_preserve_fenced_headings() {
        let content = r#"## Code Quality

Example:

````markdown
### Backwards Compatibility
```
## Findings
````

Keep this explanation.

## Backwards Compatibility

Unclear: a client contract was not supplied.
"#;
        let report = parse_report(content);
        assert!(report.code_quality.as_deref().unwrap().ends_with("Keep this explanation."));
        assert_eq!(report.backwards_compatibility.as_deref(), Some("Unclear: a client contract was not supplied."));
    }

    #[test]
    fn snapshot_statistics_count_text_and_nontext_changes_without_headers() {
        let diff = r#"diff --git a/a.rb b/a.rb
index 111..222 100644
--- a/a.rb
+++ b/a.rb
@@ -1 +1,2 @@
-old
+new
+++data
\ No newline at end of file
diff --git a/new.rb b/new.rb
new file mode 100644
--- /dev/null
+++ b/new.rb
@@ -0,0 +1 @@
+new
diff --git a/gone.rb b/gone.rb
deleted file mode 100644
--- a/gone.rb
+++ /dev/null
@@ -1 +0,0 @@
-gone
diff --git "a/old name" "b/new name"
similarity index 100%
rename from old name
rename to new name
diff --git a/image.png b/image.png
Binary files a/image.png and b/image.png differ
diff --git a/run b/run
old mode 100644
new mode 100755
"#;
        let report = parse_report_inner("## Verdict\n\nAPPROVE\n", Some(diff));
        assert_eq!(report.change_stats.unwrap(), ChangeStats {
            files_changed: 6,
            files_added: 1,
            files_deleted: 1,
            files_renamed: 1,
            binary_files: 1,
            additions: 3,
            deletions: 2,
        });
    }

    #[test]
    fn snapshot_statistics_handle_multiple_hunks_and_binary_patches() {
        let diff = r#"diff --git a/a b/a
--- a/a
+++ b/a
@@ -1 +1 @@
-x
+y
@@ -9,0 +10,2 @@
+---content
++++content
diff --git a/bin b/bin
new file mode 100644
GIT binary patch
literal 3
abc
"#;
        assert_eq!(change_stats(diff), ChangeStats {
            files_changed: 2, files_added: 1, binary_files: 1,
            additions: 3, deletions: 1, ..ChangeStats::default()
        });
        assert_eq!(change_stats(""), ChangeStats::default());
        assert_eq!(change_stats("+not a diff\n--- header\n"), ChangeStats::default());
    }

    // ── New format tests ──────────────────────────────────────────────────

    #[test]
    fn test_new_format_verdict() {
        let content = "### Verdict\n\nCOMMENT\n\nThe PR delivers well-structured code.\n\n### Confidence\n\nHIGH\n";
        let report = parse_report(content);
        assert_eq!(report.verdict, "COMMENT");
        assert_eq!(report.confidence, "HIGH");
    }

    #[test]
    fn test_new_format_verdict_derives_action() {
        let content = "### Verdict\n\nAPPROVE\n\nLooks good.\n";
        let report = parse_report(content);
        assert_eq!(report.verdict, "APPROVE");
        assert_eq!(report.review_action.as_deref(), Some("Approve"));
    }

    #[test]
    fn test_new_format_verdict_body() {
        let content = "### Verdict\n\nREQUEST_CHANGES\n\nThis PR needs fixes.\n\n### Confidence\n\nMEDIUM\n";
        let report = parse_report(content);
        assert_eq!(report.review_body.as_deref(), Some("This PR needs fixes."));
    }

    #[test]
    fn test_new_format_line_comments() {
        let content = r#"### Line Comments

| File | Line | Issue | Severity |
|------|------|-------|----------|
| `src/main.rs` | 42 | Fix null check | HIGH |
| `lib/foo.rb` | 10 | Consider logging here | LOW |

### Review Action
"#;
        let report = parse_report(content);
        assert_eq!(report.line_comments.len(), 2);
        assert!(report.line_comments[0].checked);
        assert_eq!(report.line_comments[0].path, "src/main.rs");
        assert_eq!(report.line_comments[0].line, 42);
        assert_eq!(report.line_comments[0].body, "Fix null check");
        assert!(report.line_comments[0].url.is_none());
        assert_eq!(report.line_comments[1].path, "lib/foo.rb");
        assert_eq!(report.line_comments[1].line, 10);
    }

    #[test]
    fn test_new_format_multiword_body() {
        let content = r#"### Line Comments

| File | Line | Issue | Severity |
|------|------|-------|----------|
| `delivery/lib/registries/base_registry.rb` | 29 | `raise(KeyError)` instead of passthrough deviates from ticket acceptance criteria. Must be documented. | MED |
"#;
        let report = parse_report(content);
        assert_eq!(report.line_comments.len(), 1);
        assert_eq!(report.line_comments[0].path, "delivery/lib/registries/base_registry.rb");
        assert_eq!(report.line_comments[0].line, 29);
        assert!(report.line_comments[0].body.contains("raise(KeyError)"));
    }

    // ── Multi-line reference tests ─────────────────────────────────────────

    #[test]
    fn test_parse_line_ref_single() {
        assert_eq!(parse_line_ref("42"), (42, None));
    }

    #[test]
    fn test_parse_line_ref_range() {
        assert_eq!(parse_line_ref("600-601"), (601, Some(600)));
        assert_eq!(parse_line_ref("14-16"), (16, Some(14)));
        assert_eq!(parse_line_ref("604-628"), (628, Some(604)));
    }

    #[test]
    fn test_parse_line_ref_comma_separated() {
        assert_eq!(parse_line_ref("610, 623"), (623, Some(610)));
        assert_eq!(parse_line_ref("607, 620"), (620, Some(607)));
    }

    #[test]
    fn test_new_format_table_with_ranges() {
        let content = r#"### Line Comments

| File | Line | Issue | Severity |
|------|------|-------|----------|
| `merge.rb` | 610, 623 | role.name may return enum keys | HIGH |
| `merge.rb` | 600-601 | product_contributors not serialized | MED |
| `product_contributors_interface.rb` | 14-16 | Only NOT_FOUND rescued | MED |
| `merge.rb` | 595 | release.id vs release.original_product_id | MED |
| `transformation_utils.rb` | 144-145 | ipn/ipi added — verify XSD | MED |
| `merge.rb` | 604-628 | No test coverage for expansion methods | MED |
| `merge.rb` | 607, 620 | Defensive Entity.new guard | LOW |

### Review Action
"#;
        let report = parse_report(content);
        assert_eq!(report.line_comments.len(), 7);

        // Comma-separated: 610, 623
        assert_eq!(report.line_comments[0].path, "merge.rb");
        assert_eq!(report.line_comments[0].line, 623);
        assert_eq!(report.line_comments[0].start_line, Some(610));

        // Range: 600-601
        assert_eq!(report.line_comments[1].line, 601);
        assert_eq!(report.line_comments[1].start_line, Some(600));

        // Range: 14-16
        assert_eq!(report.line_comments[2].line, 16);
        assert_eq!(report.line_comments[2].start_line, Some(14));

        // Single: 595
        assert_eq!(report.line_comments[3].line, 595);
        assert_eq!(report.line_comments[3].start_line, None);

        // Range: 144-145
        assert_eq!(report.line_comments[4].line, 145);
        assert_eq!(report.line_comments[4].start_line, Some(144));

        // Range: 604-628
        assert_eq!(report.line_comments[5].line, 628);
        assert_eq!(report.line_comments[5].start_line, Some(604));

        // Comma-separated: 607, 620
        assert_eq!(report.line_comments[6].line, 620);
        assert_eq!(report.line_comments[6].start_line, Some(607));
    }

    #[test]
    fn test_bullet_format_with_range() {
        let content = "## Line Comments\n\n- `src/main.rs:600-601` — Fix serialization\n- `lib/foo.rb:42` — Single line\n";
        let report = parse_report(content);
        assert_eq!(report.line_comments.len(), 2);
        assert_eq!(report.line_comments[0].path, "src/main.rs");
        assert_eq!(report.line_comments[0].line, 601);
        assert_eq!(report.line_comments[0].start_line, Some(600));
        assert_eq!(report.line_comments[1].line, 42);
        assert_eq!(report.line_comments[1].start_line, None);
    }

    #[test]
    fn test_start_line_omitted_in_json_when_none() {
        let content = r#"### Line Comments

| File | Line | Issue | Severity |
|------|------|-------|----------|
| `src/main.rs` | 42 | Fix null check | HIGH |
"#;
        let report = parse_report(content);
        let json = serde_json::to_string(&report).unwrap();
        assert!(!json.contains("start_line"), "start_line should be omitted when None");
    }

    #[test]
    fn test_start_line_present_in_json_when_some() {
        let content = r#"### Line Comments

| File | Line | Issue | Severity |
|------|------|-------|----------|
| `merge.rb` | 600-601 | Fix serialization | MED |
"#;
        let report = parse_report(content);
        let json = serde_json::to_string(&report).unwrap();
        assert!(json.contains("\"start_line\":600"), "start_line should be in JSON for ranges");
        assert!(json.contains("\"line\":601"), "line should be the end of range");
    }

    // ── Old format backward compatibility ─────────────────────────────────

    #[test]
    fn test_old_format_inline_verdict() {
        let content = "## Verdict: REQUEST_CHANGES\n## Confidence: HIGH\n";
        let report = parse_report(content);
        assert_eq!(report.verdict, "REQUEST_CHANGES");
        assert_eq!(report.confidence, "HIGH");
    }

    #[test]
    fn test_old_format_verdict_confidence() {
        let content = "## Verdict: APPROVE\n## Verdict Confidence: MEDIUM\n";
        let report = parse_report(content);
        assert_eq!(report.verdict, "APPROVE");
        assert_eq!(report.confidence, "MEDIUM");
    }

    #[test]
    fn test_old_format_table_comments() {
        let content = r#"## Line Comments

| Post | Location | Comment |
|------|----------|---------|
| [x] | [src/main.rs#L42](https://github.com/a/b/blob/c/src/main.rs#L42) | Fix null check |
| [ ] | [lib/foo.rs#L10](https://github.com/a/b/blob/c/lib/foo.rs#L10) | Consider logging |
"#;
        let report = parse_report(content);
        assert_eq!(report.line_comments.len(), 2);
        assert!(report.line_comments[0].checked);
        assert_eq!(report.line_comments[0].path, "src/main.rs");
        assert_eq!(report.line_comments[0].line, 42);
        assert_eq!(report.line_comments[0].body, "Fix null check");
        assert!(!report.line_comments[1].checked);
    }

    #[test]
    fn test_old_format_bullet_comments() {
        let content = "## Line Comments\n\n- `src/main.rs:42` — Fix null check\n";
        let report = parse_report(content);
        assert_eq!(report.line_comments.len(), 1);
        assert_eq!(report.line_comments[0].path, "src/main.rs");
        assert_eq!(report.line_comments[0].line, 42);
    }

    #[test]
    fn test_old_format_review_action() {
        let content = "### Review Action\n- [ ] Comment\n- [x] Request Changes\n- [ ] Approve\n";
        let report = parse_report(content);
        assert_eq!(report.review_action.as_deref(), Some("Request Changes"));
    }

    #[test]
    fn test_old_format_comment_body() {
        let content = "### Comment Body\n\nThis PR needs work on error handling.\n\n## Next Section\n";
        let report = parse_report(content);
        assert_eq!(report.review_body.as_deref(), Some("This PR needs work on error handling."));
    }

    // ── Edge cases ────────────────────────────────────────────────────────

    #[test]
    fn test_unknown_verdict() {
        let content = "No structured content here.";
        let report = parse_report(content);
        assert_eq!(report.verdict, "UNKNOWN");
        assert_eq!(report.confidence, "UNKNOWN");
    }

    #[test]
    fn test_json_output() {
        let content = "### Verdict\n\nAPPROVE\n\nLooks good.\n### Confidence\n\nHIGH\n";
        let report = parse_report(content);
        let json = serde_json::to_string(&report).unwrap();
        assert!(json.contains("APPROVE"));
        assert!(json.contains("HIGH"));
    }

    // ── Findings section tests ────────────────────────────────────────

    #[test]
    fn test_locate_findings_section_h3() {
        let content = "## Final Report\n\n### Verdict\n\nAPPROVE\n\n### Findings\n\n#### Trigger: Code Change\n";
        let findings = parse_findings_section(content);
        assert_eq!(findings.len(), 0); // section located but no finding bodies yet
    }

    #[test]
    fn test_locate_findings_section_h2() {
        let content = "## Verdict\n\nAPPROVE\n\n## Findings\n\n### Trigger: Code Change\n";
        let findings = parse_findings_section(content);
        assert_eq!(findings.len(), 0);
    }

    #[test]
    fn test_no_findings_section_returns_empty() {
        let content = "## Verdict\n\nAPPROVE\n";
        let findings = parse_findings_section(content);
        assert_eq!(findings.len(), 0);
    }

    #[test]
    fn test_parse_finding_headings() {
        let content = r#"## Findings

### Trigger: Code Change

#### F-01 — First finding

- **Severity:** HIGH
- **Anchor:** diff
- **Location:** `src/main.rs:42`
- **Why this matters:** It matters.
- **Suggested comment:** Comment text.
- **Suggested fix:** Fix it.

### Trigger: Security

#### F-02 — Second finding

- **Severity:** MED
- **Anchor:** none
- **Why this matters:** Also matters.
- **Suggested comment:** Other comment.
- **Suggested fix:** Other fix.
"#;
        let findings = parse_findings_section(content);
        assert_eq!(findings.len(), 2);
        assert_eq!(findings[0].id, "F-01");
        assert_eq!(findings[0].title, "First finding");
        assert_eq!(findings[0].trigger, "Code Change");
        assert_eq!(findings[1].id, "F-02");
        assert_eq!(findings[1].trigger, "Security");
    }

    #[test]
    fn test_parse_finding_headings_h3_findings() {
        // Final-report variant: heading levels shift by one
        // (### Findings → #### Trigger → ##### F-NN).
        let content = r#"## Final Report

### Verdict

REQUEST_CHANGES

### Findings

#### Trigger: Acceptance Criteria

##### F-01 — AC violation

- **Severity:** HIGH
- **Anchor:** reference
- **Location:** `lib/foo.rb:10`
- **Why this matters:** w
- **Suggested comment:** c
- **Suggested fix:** f

#### Trigger: Code Change

##### F-02 — Suspicious diff

- **Severity:** MED
- **Anchor:** diff
- **Location:** `src/main.rs:5`
- **Why this matters:** w
- **Suggested comment:** c
- **Suggested fix:** f

### Review Action
"#;
        let findings = parse_findings_section(content);
        assert_eq!(findings.len(), 2);
        assert_eq!(findings[0].id, "F-01");
        assert_eq!(findings[0].trigger, "Acceptance Criteria");
        assert_eq!(findings[1].id, "F-02");
        assert_eq!(findings[1].trigger, "Code Change");
    }

    #[test]
    fn test_parse_finding_bullets_full() {
        let content = r#"## Findings

### Trigger: Code Change

#### F-01 — Title here

- **Severity:** HIGH
- **Anchor:** diff
- **Location:** `src/main.rs:42`
- **Why this matters:** Sentence one.
  Sentence two continues on a second line.
- **Suggested comment:** Body of the comment that the
  author should post on the PR.
- **Suggested fix:** Replace `x` with `y` at line 42.
"#;
        let findings = parse_findings_section(content);
        assert_eq!(findings.len(), 1);
        let f = &findings[0];
        assert_eq!(f.severity, "HIGH");
        assert_eq!(f.anchor, Anchor::Diff);
        assert_eq!(f.location.as_deref(), Some("src/main.rs:42"));
        assert_eq!(f.path.as_deref(), Some("src/main.rs"));
        assert_eq!(f.line, Some(42));
        assert!(f.why_it_matters.starts_with("Sentence one."));
        assert!(f.why_it_matters.contains("Sentence two continues"));
        assert!(f.suggested_comment.contains("author should post"));
        assert!(f.suggested_fix.contains("Replace"));
    }

    #[test]
    fn test_bullet_value_keeps_indented_sublabels() {
        let content = r#"## Findings

### Trigger: Missing Test

#### F-01 — Retry path is untested

- **Severity:** MED
- **Anchor:** diff
- **Location:** `lib/deliverable.rb:57`
- **Why this matters:**
  - **What this adds:** A `retry_on_conflict` branch in `Deliverable#push`.
  - **What's missing:** No spec covers the conflict path, so a regression
    in the retry ceiling would ship silently.
- **Suggested fix:** Add a spec driving two conflicting pushes.
- **Suggested comment:** The conflict branch has no coverage.
"#;
        let findings = parse_findings_section(content);
        assert_eq!(findings.len(), 1);
        let why = &findings[0].why_it_matters;
        assert!(
            why.contains("- **What this adds:**"),
            "sub-labels must survive: {why}"
        );
        assert!(
            why.contains("- **What's missing:**"),
            "sub-labels must survive: {why}"
        );
        assert_eq!(
            why.lines().count(),
            3,
            "line breaks must survive: {why}"
        );
        assert!(
            why.lines().next().unwrap().starts_with("- **What this adds:**"),
            "the bullet's own indent must go: {why}"
        );
        assert!(
            why.lines().nth(2).unwrap().starts_with("  in the retry"),
            "nesting under the sub-bullet must survive: {why}"
        );
    }

    #[test]
    fn test_bullet_value_dedents_continuation_paragraphs() {
        let block = r#"- **Suggested fix:** Guard the call with `supports_rights_claim?`.

  Checking the org inside the parser would also work, but it spreads the
  flag's meaning across two files.

      parser.call if supports_rights_claim?
- **Suggested comment:** c"#;
        let bullets = parse_finding_bullets(block);
        let fix = &bullets["suggested fix"];
        assert_eq!(
            fix,
            "Guard the call with `supports_rights_claim?`.\n\n\
             Checking the org inside the parser would also work, but it spreads the\n\
             flag's meaning across two files.\n\n\
             \x20   parser.call if supports_rights_claim?",
        );
    }

    #[test]
    fn test_blank_line_inside_bullet_value_does_not_truncate() {
        let content = r#"## Findings

### Trigger: Code Change

#### F-01 — Title

- **Severity:** LOW
- **Anchor:** none
- **Why this matters:** First paragraph.

  Second paragraph after a blank line.
- **Suggested fix:** f
- **Suggested comment:** c
"#;
        let findings = parse_findings_section(content);
        assert_eq!(findings.len(), 1);
        let why = &findings[0].why_it_matters;
        assert!(why.contains("First paragraph."), "{why}");
        assert!(
            why.contains("Second paragraph after a blank line."),
            "a blank line must not truncate the value: {why}"
        );
        assert!(why.contains("\n\n"), "the blank line itself is kept: {why}");
    }

    #[test]
    fn test_example_scenario_is_separate_from_explanation_and_inline_comment() {
        let content = r#"## Findings

### Trigger: Logic Bug

#### F-01 — Free items are charged

- **Severity:** MED
- **Anchor:** diff
- **Origin:** introduced
- **Location:** `checkout.rb:42`
- **Why this matters:** Checkout replaces zero prices with the default price.
- **Example Scenario:** Suppose an item is priced at `$0`.
  It should be free. Checkout charges `$1` instead.
- **Suggested fix:** Keep zero prices.
- **Suggested comment:** Preserve the original price.
"#;
        let report = parse_report(content);
        assert_eq!(report.findings.len(), 1);
        let finding = &report.findings[0];
        assert_eq!(
            finding.why_it_matters,
            "Checkout replaces zero prices with the default price.",
        );
        assert_eq!(
            finding.example_scenario.as_deref(),
            Some("Suppose an item is priced at `$0`.\nIt should be free. Checkout charges `$1` instead."),
        );
        assert_eq!(finding.suggested_fix, "Keep zero prices.");
        assert_eq!(report.line_comments[0].body, "Preserve the original price.");
    }

    #[test]
    fn test_bullet_value_trailing_blank_lines_stripped() {
        let content = "## Findings\n\n### Trigger: Code Change\n\n#### F-01 — Title\n\n- **Severity:** LOW\n- **Anchor:** none\n- **Why this matters:** w\n- **Suggested fix:** f\n- **Suggested comment:** Only line.\n\n\n";
        let findings = parse_findings_section(content);
        assert_eq!(findings.len(), 1);
        assert_eq!(findings[0].suggested_comment, "Only line.");
    }

    #[test]
    fn test_hash_prefixed_line_in_bullet_value_is_content() {
        let block = r#"- **Suggested fix:** Retry with backoff:
  # Use exponential backoff
  sleep $((2 ** attempt))
- **Suggested comment:** c"#;
        let bullets = parse_finding_bullets(block);
        let fix = &bullets["suggested fix"];
        assert!(fix.contains("# Use exponential backoff"), "hash line must survive: {fix}");
        assert!(fix.contains("sleep $((2 ** attempt))"), "line after hash must survive: {fix}");
        assert_eq!(fix.lines().count(), 3, "all three lines must survive: {fix}");
    }

    #[test]
    fn test_parse_finding_bullets_case_insensitive() {
        let content = r#"## Findings

### Trigger: Code Change

#### F-01 — Title

- **severity:** HIGH
- **ANCHOR:** Diff
- **Location:** `src/main.rs:42`
- **why this matters:** Why.
- **Suggested Comment:** Comment.
- **suggested fix:** Fix.
"#;
        let findings = parse_findings_section(content);
        assert_eq!(findings.len(), 1);
        assert_eq!(findings[0].severity, "HIGH");
        assert_eq!(findings[0].anchor, Anchor::Diff);
        assert_eq!(findings[0].why_it_matters, "Why.");
    }

    #[test]
    fn test_finding_serializes_anchor_lowercase() {
        let finding = Finding {
            id: "F-01".into(),
            title: "Test".into(),
            trigger: "Code Change".into(),
            severity: "HIGH".into(),
            anchor: Anchor::Diff,
            origin: Origin::Introduced,
            location: Some("src/main.rs:42".into()),
            path: Some("src/main.rs".into()),
            line: Some(42),
            start_line: None,
            why_it_matters: "Why".into(),
            example_scenario: None,
            suggested_comment: "Comment".into(),
            suggested_fix: "Fix".into(),
            from_legacy: false,
        };
        let json = serde_json::to_string(&finding).unwrap();
        assert!(json.contains("\"anchor\":\"diff\""), "json was: {json}");
        assert!(!json.contains("from_legacy"), "from_legacy must not be in JSON");
    }

    fn finding_with_origin(origin_bullet: &str) -> String {
        format!(
            "## Findings\n\n### Trigger: Logic Bug\n\n#### F-01 — Title\n\n\
             - **Severity:** HIGH\n- **Anchor:** none\n{origin_bullet}\
             - **Why this matters:** w\n- **Suggested fix:** f\n\
             - **Suggested comment:** c\n"
        )
    }

    #[test]
    fn test_origin_pre_existing() {
        let findings = parse_findings_section(&finding_with_origin("- **Origin:** pre-existing\n"));
        assert_eq!(findings[0].origin, Origin::PreExisting);
        let json = serde_json::to_string(&findings[0]).unwrap();
        assert!(json.contains("\"origin\":\"pre-existing\""), "json was: {json}");
    }

    #[test]
    fn test_origin_introduced() {
        let findings = parse_findings_section(&finding_with_origin("- **Origin:** Introduced\n"));
        assert_eq!(findings[0].origin, Origin::Introduced);
        let json = serde_json::to_string(&findings[0]).unwrap();
        assert!(json.contains("\"origin\":\"introduced\""), "json was: {json}");
    }

    #[test]
    fn test_origin_missing_defaults_to_introduced() {
        let findings = parse_findings_section(&finding_with_origin(""));
        assert_eq!(findings.len(), 1);
        assert_eq!(findings[0].origin, Origin::Introduced);
    }

    #[test]
    fn test_origin_unknown_defaults_to_introduced() {
        let findings = parse_findings_section(&finding_with_origin("- **Origin:** legacy\n"));
        assert_eq!(findings.len(), 1);
        assert_eq!(findings[0].origin, Origin::Introduced);
    }

    #[test]
    fn test_legacy_line_comments_are_introduced() {
        let report = parse_report("## Line Comments\n\n- `lib/foo.rb:42` — Single line\n");
        assert_eq!(report.findings[0].origin, Origin::Introduced);
    }

    // ── Validation tests ──────────────────────────────────────────────────

    #[test]
    fn test_validation_missing_required_bullet_skipped() {
        let content = r#"## Findings

### Trigger: Code Change

#### F-01 — Missing why

- **Severity:** HIGH
- **Anchor:** diff
- **Location:** `src/main.rs:42`
- **Suggested comment:** Comment.
- **Suggested fix:** Fix.
"#;
        let findings = parse_findings_section(content);
        assert_eq!(findings.len(), 0, "finding missing 'Why this matters' must be skipped");
    }

    #[test]
    fn test_validation_anchor_none_with_location_skipped() {
        let content = r#"## Findings

### Trigger: Code Change

#### F-01 — Anchor none with location

- **Severity:** HIGH
- **Anchor:** none
- **Location:** `src/main.rs:42`
- **Why this matters:** w
- **Suggested comment:** c
- **Suggested fix:** f
"#;
        let findings = parse_findings_section(content);
        assert_eq!(findings.len(), 0);
    }

    #[test]
    fn test_validation_anchor_diff_without_location_skipped() {
        let content = r#"## Findings

### Trigger: Code Change

#### F-01 — Anchor diff missing location

- **Severity:** HIGH
- **Anchor:** diff
- **Why this matters:** w
- **Suggested comment:** c
- **Suggested fix:** f
"#;
        let findings = parse_findings_section(content);
        assert_eq!(findings.len(), 0);
    }

    #[test]
    fn test_validation_unknown_trigger_skipped() {
        let content = r#"## Findings

### Trigger: Banana

#### F-01 — Bad trigger

- **Severity:** HIGH
- **Anchor:** none
- **Why this matters:** w
- **Suggested comment:** c
- **Suggested fix:** f
"#;
        let findings = parse_findings_section(content);
        assert_eq!(findings.len(), 0);
    }

    #[test]
    fn test_validation_anchor_none_no_location_passes() {
        let content = r#"## Findings

### Trigger: Missing Test

#### F-01 — Cross-cutting

- **Severity:** MED
- **Anchor:** none
- **Why this matters:** w
- **Suggested comment:** c
- **Suggested fix:** f
"#;
        let findings = parse_findings_section(content);
        assert_eq!(findings.len(), 1);
        assert_eq!(findings[0].anchor, Anchor::None);
        assert!(findings[0].location.is_none());
    }

    #[test]
    fn test_validation_unknown_anchor_skipped() {
        // Unknown anchor value (not diff/reference/none).
        let content = r#"## Findings

### Trigger: Code Change

#### F-01 — Bad anchor

- **Severity:** HIGH
- **Anchor:** sideways
- **Location:** `src/main.rs:42`
- **Why this matters:** w
- **Suggested comment:** c
- **Suggested fix:** f
"#;
        let findings = parse_findings_section(content);
        assert_eq!(findings.len(), 0);
    }

    #[test]
    fn test_legacy_line_comments_synthesized_to_findings() {
        let content = r#"### Verdict

REQUEST_CHANGES

### Line Comments

| File | Line | Issue | Severity |
|------|------|-------|----------|
| `src/main.rs` | 42 | Fix null check | HIGH |
| `lib/foo.rb` | 10 | Consider logging | LOW |
"#;
        let report = parse_report(content);
        assert_eq!(report.findings.len(), 2);
        assert_eq!(report.findings[0].anchor, Anchor::Diff);
        assert_eq!(report.findings[0].trigger, "Code Change");
        assert_eq!(report.findings[0].severity, "MED");
        assert_eq!(report.findings[0].suggested_comment, "Fix null check");
        assert!(report.findings[0].from_legacy);
        assert_eq!(report.findings[1].severity, "MED");
        // line_comments still populated for legacy consumers
        assert_eq!(report.line_comments.len(), 2);
    }

    #[test]
    fn test_diff_added_lines_per_file() {
        let diff = "diff --git a/src/foo.rs b/src/foo.rs\nindex abc..def 100644\n--- a/src/foo.rs\n+++ b/src/foo.rs\n@@ -10,3 +10,5 @@ fn x() {\n     let a = 1;\n+    let b = 2;\n+    let c = 3;\n     let d = 4;\ndiff --git a/lib/bar.rb b/lib/bar.rb\nnew file mode 100644\n--- /dev/null\n+++ b/lib/bar.rb\n@@ -0,0 +1,2 @@\n+puts \"hi\"\n+puts \"bye\"\n";
        let map = parse_diff_hunks(diff);
        let foo = &map.get("src/foo.rs").unwrap()[0].added;
        assert!(foo.contains(&11));
        assert!(foo.contains(&12));
        assert!(!foo.contains(&10));
        assert!(!foo.contains(&13));
        let bar = &map.get("lib/bar.rb").unwrap()[0].added;
        assert!(bar.contains(&1));
        assert!(bar.contains(&2));
    }

    #[test]
    fn test_parse_and_print_accepts_optional_diff() {
        // Public entry point should accept Option<&str> for diff path.
        let dir = tempfile::tempdir().unwrap();
        let report_path = dir.path().join("report.md");
        std::fs::write(&report_path, "### Verdict\n\nAPPROVE\n").unwrap();
        // None means: no diff verification.
        parse_and_print(report_path.to_str().unwrap(), None).unwrap();
    }

    #[test]
    fn test_anchor_downgrade_when_location_not_in_diff() {
        let content = r#"## Findings

### Trigger: Code Change

#### F-01 — Mislabeled

- **Severity:** HIGH
- **Anchor:** diff
- **Location:** `src/foo.rs:99`
- **Why this matters:** w
- **Suggested comment:** c
- **Suggested fix:** f
"#;
        let diff = "diff --git a/src/foo.rs b/src/foo.rs\n--- a/src/foo.rs\n+++ b/src/foo.rs\n@@ -10,1 +10,2 @@\n line\n+added\n";
        let report = parse_report_inner(content, Some(diff));
        assert_eq!(report.findings.len(), 1);
        assert_eq!(report.findings[0].anchor, Anchor::Reference);
        assert_eq!(report.line_comments.len(), 0);
    }

    #[test]
    fn test_anchor_upgrade_when_location_in_diff() {
        let content = r#"## Findings

### Trigger: Code Change

#### F-01 — Under-labeled

- **Severity:** HIGH
- **Anchor:** reference
- **Location:** `src/foo.rs:11`
- **Why this matters:** w
- **Suggested comment:** c
- **Suggested fix:** f
"#;
        let diff = "--- a/src/foo.rs\n+++ b/src/foo.rs\n@@ -10,1 +10,2 @@\n line\n+added\n";
        let report = parse_report_inner(content, Some(diff));
        assert_eq!(report.findings[0].anchor, Anchor::Diff);
        assert_eq!(report.line_comments.len(), 1);
    }

    #[test]
    fn test_anchor_range_partially_outside_diff_downgraded() {
        let content = r#"## Findings

### Trigger: Code Change

#### F-01 — Range partially outside

- **Severity:** HIGH
- **Anchor:** diff
- **Location:** `src/foo.rs:11-13`
- **Why this matters:** w
- **Suggested comment:** c
- **Suggested fix:** f
"#;
        // Diff covers lines 11-12 but not 13.
        let diff = "--- a/src/foo.rs\n+++ b/src/foo.rs\n@@ -10,1 +10,3 @@\n line\n+added1\n+added2\n";
        let report = parse_report_inner(content, Some(diff));
        assert_eq!(report.findings[0].anchor, Anchor::Reference);
    }

    fn anchored_report(location: &str, anchor: &str) -> String {
        format!("## Findings\n\n### Trigger: Logic Bug\n\n#### F-01 — Documentation prerequisite\n\n\
            - **Severity:** MED\n- **Anchor:** {anchor}\n- **Origin:** introduced\n\
            - **Location:** {location}\n- **Why this matters:** A prerequisite is missing.\n\
            - **Suggested fix:** Document it.\n- **Suggested comment:** Include the prerequisite.\n")
    }

    #[test]
    fn multiple_location_citations_use_the_first_anchor_without_losing_evidence() {
        let location = "`docs/ddex.md:110`; `docs/fuga-xml.md:5`";
        let diff = "diff --git a/docs/ddex.md b/docs/ddex.md\n--- a/docs/ddex.md\n+++ b/docs/ddex.md\n@@ -109 +109,2 @@\n context\n+changed\ndiff --git a/docs/fuga-xml.md b/docs/fuga-xml.md\n--- a/docs/fuga-xml.md\n+++ b/docs/fuga-xml.md\n@@ -4 +4,2 @@\n context\n+changed too\n";
        let report = parse_report_inner(&anchored_report(location, "diff"), Some(diff));
        let finding = &report.findings[0];
        assert_eq!(finding.anchor, Anchor::Diff);
        assert_eq!(finding.path.as_deref(), Some("docs/ddex.md"));
        assert_eq!(finding.line, Some(110));
        assert!(finding.location.as_deref().unwrap().contains("docs/fuga-xml.md:5"));
        assert_eq!(report.line_comments.len(), 1);
        assert_eq!(report.line_comments[0].path, "docs/ddex.md");
        assert_eq!(report.line_comments[0].line, 110);

        let reference = parse_report_inner(&anchored_report("`docs/ddex.md:109`; `docs/fuga-xml.md:5`", "diff"), Some(diff));
        assert_eq!(reference.findings[0].anchor, Anchor::Reference);
        assert!(reference.line_comments.is_empty(), "secondary citations must not move the anchor");
    }

    #[test]
    fn changed_range_can_include_unchanged_context_in_the_same_hunk() {
        let diff = "diff --git a/docs/guide.md b/docs/guide.md\n--- a/docs/guide.md\n+++ b/docs/guide.md\n@@ -249 +249,3 @@\n+heading\n \n+changed instructions\n";
        for anchor in ["diff", "reference"] {
            let report = parse_report_inner(&anchored_report("docs/guide.md:249-251", anchor), Some(diff));
            assert_eq!(report.findings[0].anchor, Anchor::Diff);
            assert_eq!(report.line_comments.len(), 1);
            assert_eq!(report.line_comments[0].start_line, Some(249));
            assert_eq!(report.line_comments[0].line, 251);
        }
        for location in ["docs/guide.md:250", "docs/guide.md:248-251", "docs/guide.md:249-252", "docs/guide.md:251-249"] {
            let report = parse_report_inner(&anchored_report(location, "diff"), Some(diff));
            assert_eq!(report.findings[0].anchor, Anchor::Reference, "{location}");
            assert!(report.line_comments.is_empty());
        }
    }

    #[test]
    fn changed_ranges_cannot_cross_diff_hunks() {
        let diff = "--- a/docs/guide.md\n+++ b/docs/guide.md\n@@ -10 +10,2 @@\n context\n+changed\n@@ -12 +12,2 @@\n context\n+changed\n";
        let report = parse_report_inner(&anchored_report("docs/guide.md:11-13", "diff"), Some(diff));
        assert_eq!(report.findings[0].anchor, Anchor::Reference);
        assert!(report.line_comments.is_empty());
    }

    #[test]
    fn diff_content_that_looks_like_file_headers_keeps_its_line_numbers() {
        let diff = "diff --git a/b/guide.md b/b/guide.md\n--- a/b/guide.md\n+++ b/b/guide.md\n@@ -10,2 +10,3 @@\n--- removed separator\n+++ added separator\n context\n+changed\n";
        let report = parse_report_inner(&anchored_report("b/guide.md:10-12", "diff"), Some(diff));
        assert_eq!(report.findings[0].anchor, Anchor::Diff);
        assert_eq!(report.line_comments[0].path, "b/guide.md");
        assert_eq!(report.line_comments[0].line, 12);
    }

    #[test]
    fn test_legacy_findings_bypass_verification() {
        let content = r#"### Verdict

REQUEST_CHANGES

### Line Comments

| File | Line | Issue | Severity |
|------|------|-------|----------|
| `src/foo.rs` | 99 | Issue here | HIGH |
"#;
        // Diff does NOT contain src/foo.rs:99
        let diff = "--- a/other.rs\n+++ b/other.rs\n@@ -1,1 +1,2 @@\n a\n+b\n";
        let report = parse_report_inner(content, Some(diff));
        assert_eq!(report.findings.len(), 1);
        assert_eq!(report.findings[0].anchor, Anchor::Diff);
        assert_eq!(report.line_comments.len(), 1, "legacy line_comments invariant must hold");
    }

    #[test]
    fn test_line_comments_derived_from_diff_anchored_only() {
        let content = r#"## Findings

### Trigger: Code Change

#### F-01 — Inline-able

- **Severity:** HIGH
- **Anchor:** diff
- **Location:** `src/main.rs:42`
- **Why this matters:** w1
- **Suggested comment:** Body 1
- **Suggested fix:** f1

#### F-02 — Reference-anchored

- **Severity:** MED
- **Anchor:** reference
- **Location:** `lib/foo.rb:10`
- **Why this matters:** w2
- **Suggested comment:** Body 2
- **Suggested fix:** f2

#### F-03 — Cross-cutting

- **Severity:** LOW
- **Anchor:** none
- **Why this matters:** w3
- **Suggested comment:** Body 3
- **Suggested fix:** f3
"#;
        let report = parse_report(content);
        assert_eq!(report.findings.len(), 3);
        assert_eq!(report.line_comments.len(), 1);
        assert_eq!(report.line_comments[0].path, "src/main.rs");
        assert_eq!(report.line_comments[0].line, 42);
        assert_eq!(report.line_comments[0].body, "Body 1");
    }

    #[test]
    fn test_unindented_slot_bullets_report_the_indentation_error() {
        let content = r#"## Findings

### Trigger: Logic Bug

#### F-01 — Flag check runs too late

- **Severity:** HIGH
- **Anchor:** none
- **Why this matters:**
- **Previous behavior:** The guard ran before the flag check.
- **What's wrong:** It now runs after, so flag-off traffic reaches it.
- **Suggested fix:** f
- **Suggested comment:** c
"#;
        let findings = parse_findings_section(content);
        assert_eq!(findings.len(), 0, "the finding is still dropped");

        let bullets = parse_finding_bullets(
            "- **Why this matters:**\n- **What's wrong:** It runs too late.",
        );
        let finding = Finding {
            id: "F-01".into(),
            title: "Flag check runs too late".into(),
            trigger: "Logic Bug".into(),
            severity: "HIGH".into(),
            anchor: Anchor::None,
            origin: Origin::Introduced,
            location: None,
            path: None,
            line: None,
            start_line: None,
            why_it_matters: String::new(),
            example_scenario: None,
            suggested_comment: "c".into(),
            suggested_fix: "f".into(),
            from_legacy: false,
        };
        assert_eq!(
            validate_finding(&finding, &bullets),
            Err("'Why this matters' is empty — its sub-bullets must be \
                 indented two spaces"
                .into()),
        );
    }

    #[test]
    fn test_missing_why_this_matters_keeps_its_own_message() {
        let bullets = parse_finding_bullets("- **Suggested fix:** f");
        let finding = Finding {
            id: "F-01".into(),
            title: "No block at all".into(),
            trigger: "Logic Bug".into(),
            severity: "HIGH".into(),
            anchor: Anchor::None,
            origin: Origin::Introduced,
            location: None,
            path: None,
            line: None,
            start_line: None,
            why_it_matters: String::new(),
            example_scenario: None,
            suggested_comment: "c".into(),
            suggested_fix: "f".into(),
            from_legacy: false,
        };
        assert_eq!(
            validate_finding(&finding, &bullets),
            Err("missing 'Why this matters'".into()),
        );
    }

    /// Characterization test: this is accepted behavior, not desired
    /// behavior. Nothing but the next bullet ends a value, so prose after
    /// the last bullet lands in that bullet — and, for `Suggested comment`,
    /// in the GitHub comment body. It is pinned here so a future flush is a
    /// deliberate choice rather than an accident.
    #[test]
    fn test_trailing_prose_is_absorbed_into_the_last_bullet() {
        let content = r#"## Findings

### Trigger: Code Change

#### F-01 — Title

- **Severity:** LOW
- **Anchor:** diff
- **Location:** `src/main.rs:42`
- **Why this matters:** w
- **Suggested fix:** f
- **Suggested comment:** The real comment.

Stray prose the reviewer left after the block.
"#;
        let report = parse_report(content);
        assert_eq!(report.findings.len(), 1);
        assert!(
            report.findings[0]
                .suggested_comment
                .contains("Stray prose the reviewer left"),
            "absorption is accepted: {}",
            report.findings[0].suggested_comment
        );
        assert!(
            report.line_comments[0]
                .body
                .contains("Stray prose the reviewer left"),
            "it reaches GitHub: {}",
            report.line_comments[0].body
        );
    }

    #[test]
    fn test_severity_on_a_continuation_line_is_trimmed() {
        let content = r#"## Findings

### Trigger: Code Change

#### F-01 — Title

- **Severity:**
  HIGH
- **Anchor:** none
- **Why this matters:** w
- **Suggested fix:** f
- **Suggested comment:** c
"#;
        let findings = parse_findings_section(content);
        assert_eq!(findings.len(), 1);
        assert_eq!(findings[0].severity, "HIGH");
    }
}
