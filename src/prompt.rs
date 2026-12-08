//! Prompt assembly — reads context artifacts and interpolates templates.

use std::path::Path;
use std::io::Read;

const REVIEW_TEMPLATE: &str = include_str!("../references/prompts/review-prompt.md");
const ARBITER_TEMPLATE: &str = include_str!("../references/prompts/arbiter-prompt.md");
const QUESTION_TEMPLATE: &str = include_str!("../references/prompts/arbiter-question-prompt.md");
const FINAL_QA_GUIDANCE: &str = "This is the final Q&A round; no further clarification will follow. For each disputed finding, state your final position, supporting evidence, severity, and remaining uncertainty. Revise your conclusion when warranted, but do not agree merely to reach consensus.";

// ---------------------------------------------------------------------------
// Public API
// ---------------------------------------------------------------------------

/// Assemble a review prompt for a single agent.
///
/// Reads artifacts produced by `prr context` from `context_dir` and writes
/// the assembled prompt to `results/review-prompt.md`.
pub fn build_review(
    context_dir: &str,
    tasks_json: Option<&str>,
) -> Result<(), Box<dyn std::error::Error>> {
    let directory = std::fs::canonicalize(context_dir)?;
    let base = directory.as_path();
    let results = base.join("results");
    std::fs::write(results.join("reviewer-tasks.md"), parse_tasks(tasks_json))?;
    prepare_evidence(base)?;

    let meta = load_pr_metadata(&results)?;
    let pr_number = meta["number"].as_u64().unwrap_or(0).to_string();
    let pr_title = str_field(&meta, "title");
    let pr_url = str_field(&meta, "url");
    let pr_author = meta
        .pointer("/author/login")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let head_branch = str_field(&meta, "headRefName");
    let base_branch = str_field(&meta, "baseRefName");
    let repo = repo_from_url(&pr_url);

    let ticket_id = resolved_ticket_id(&results, &meta);

    // Optional context files
    let diff = evidence_reference(base, "diff.txt");
    let changed_files = evidence_section(base, "changed-files.txt");
    let previous_review_raw = evidence_section(base, "previous-review.md");
    let ticket_context_raw = evidence_section(base, "ticket-context.md");
    let context_path = base.join("context").display().to_string();

    let repo_docs = repo_docs_section(base);

    let ticket_context = if ticket_context_raw.trim().is_empty() {
        "No ticket details available.".to_string()
    } else {
        ticket_context_raw
    };

    let previous_review = if previous_review_raw.trim().is_empty() {
        "N/A — this is a first review.".to_string()
    } else {
        previous_review_raw
    };

    // Parse tasks JSON (array of strings)
    let reviewer_tasks = evidence_section(base, "reviewer-tasks.md");

    let prompt = interpolate(
        REVIEW_TEMPLATE,
        &[
            ("{{pr_number}}", &pr_number),
            ("{{pr_title}}", &pr_title),
            ("{{pr_body}}", &bounded_text(&str_field(&meta, "body"), &evidence_reference(base, "pr-metadata.json"))),
            ("{{ci_checks}}", &bounded_text(&ci_checks_section(&meta), &evidence_reference(base, "pr-metadata.json"))),
            ("{{pr_url}}", &pr_url),
            ("{{pr_author}}", &pr_author),
            ("{{head_branch}}", &head_branch),
            ("{{base_branch}}", &base_branch),
            ("{{ticket_id}}", &ticket_id),
            ("{{ticket_context}}", &ticket_context),
            ("{{context_path}}", &context_path),
            ("{{repo_docs}}", &repo_docs),
            ("{{previous_review}}", &previous_review),
            ("{{previous_decisions}}", &evidence_section(base, "previous-decisions.md")),
            ("{{github_discussions}}", &evidence_section(base, "github-discussions.md")),
            ("{{changed_files}}", &changed_files),
            ("{{change_history}}", &change_history_section(base)),
            ("{{diff}}", &diff),
            ("{{reviewer_tasks}}", &reviewer_tasks),
            ("{{repo}}", &repo),
        ],
    );

    let out_path = results.join("review-prompt.md");
    write_prompt(&out_path, &prompt)?;
    println!("{}", out_path.display());
    Ok(())
}

/// Assemble the arbiter synthesis prompt.
///
/// Collects all `*-review.md` files from `results/` and builds the arbiter
/// prompt, writing it to `results/arbiter-prompt.md`.
pub fn build_arbiter(context_dir: &str) -> Result<(), Box<dyn std::error::Error>> {
    let directory = std::fs::canonicalize(context_dir)?;
    let base = directory.as_path();
    let results = base.join("results");
    prepare_evidence(base)?;

    let meta = load_pr_metadata(&results)?;
    let pr_number = meta["number"].as_u64().unwrap_or(0).to_string();
    let pr_title = str_field(&meta, "title");
    let pr_url = str_field(&meta, "url");
    let pr_author = meta
        .pointer("/author/login")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let head_branch = str_field(&meta, "headRefName");
    let base_branch = str_field(&meta, "baseRefName");
    let repo = repo_from_url(&pr_url);

    let ticket_id = resolved_ticket_id(&results, &meta);

    // Collect agent reviews
    let reviews = collect_reviews(&results);

    // Q&A round history
    let round_history = collect_round_history(&results);

    let repo_docs = repo_docs_section(base);
    let diff = evidence_reference(base, "diff.txt");
    let ticket_context_raw = evidence_section(base, "ticket-context.md");
    let ticket_context = if ticket_context_raw.trim().is_empty() {
        "No ticket details available.".to_string()
    } else {
        ticket_context_raw
    };
    let context_path = base.join("context").display().to_string();

    let saved_tasks = evidence_section(base, "reviewer-tasks.md");
    let reviewer_tasks_section = if saved_tasks.trim().is_empty() {
        let manifest = read_if_exists(&base.join("context-manifest.md"));
        extract_tasks_from_manifest(&manifest)
    } else {
        saved_tasks
    };

    let prompt = interpolate(
        ARBITER_TEMPLATE,
        &[
            ("{{pr_number}}", &pr_number),
            ("{{pr_title}}", &pr_title),
            ("{{pr_body}}", &bounded_text(&str_field(&meta, "body"), &evidence_reference(base, "pr-metadata.json"))),
            ("{{ci_checks}}", &bounded_text(&ci_checks_section(&meta), &evidence_reference(base, "pr-metadata.json"))),
            ("{{pr_url}}", &pr_url),
            ("{{pr_author}}", &pr_author),
            ("{{head_branch}}", &head_branch),
            ("{{base_branch}}", &base_branch),
            ("{{ticket_id}}", &ticket_id),
            ("{{ticket_context}}", &ticket_context),
            ("{{context_path}}", &context_path),
            ("{{diff}}", &diff),
            ("{{repo_docs}}", &repo_docs),
            ("{{reviews}}", &reviews),
            ("{{change_history}}", &change_history_section(base)),
            ("{{previous_review}}", &evidence_section(base, "previous-review.md")),
            ("{{previous_decisions}}", &evidence_section(base, "previous-decisions.md")),
            ("{{github_discussions}}", &evidence_section(base, "github-discussions.md")),
            ("{{round_history}}", &round_history),
            ("{{final_qa_guidance}}", FINAL_QA_GUIDANCE),
            ("{{reviewer_tasks}}", &reviewer_tasks_section),
            ("{{repo}}", &repo),
        ],
    );

    let out_path = results.join("arbiter-prompt.md");
    write_prompt(&out_path, &prompt)?;
    println!("{}", out_path.display());
    Ok(())
}

/// Assemble a question prompt for a specific agent.
///
/// Reads the agent's prior review, interpolates it with the arbiter's
/// questions, and writes to `results/round-{N}-{agent}-question.md`.
pub fn build_question(
    context_dir: &str,
    agent: &str,
    questions_json: &str,
    round: Option<u32>,
) -> Result<(), Box<dyn std::error::Error>> {
    let config = crate::config::Config::load()?;
    build_question_with_limit(context_dir, agent, questions_json, round, config.arbiter_rounds)
}

fn build_question_with_limit(
    context_dir: &str,
    agent: &str,
    questions_json: &str,
    round: Option<u32>,
    arbiter_rounds: u64,
) -> Result<(), Box<dyn std::error::Error>> {
    let directory = std::fs::canonicalize(context_dir)?;
    let base = directory.as_path();
    let results = base.join("results");
    prepare_evidence(base)?;

    let meta = load_pr_metadata(&results)?;
    let pr_number = meta["number"].as_u64().unwrap_or(0).to_string();
    let pr_title = str_field(&meta, "title");
    let repo = repo_from_url(&str_field(&meta, "url"));

    let review_path = results.join(format!("{agent}-review.md"));
    let previous_review = if review_path.exists() {
        std::fs::read_to_string(&review_path)?
    } else {
        format!("(no prior review found for agent '{agent}')")
    };

    let repo_docs = repo_docs_section(base);
    let context_path = base.join("context").display().to_string();

    // Parse questions from JSON (array of strings keyed by agent name, or plain array)
    let questions = parse_questions_for_agent(questions_json, agent);

    // Determine round number
    let round_num = round.unwrap_or_else(|| next_round_number(&results, agent));
    let mut round_guidance = format!("Q&A round: {round_num} of {arbiter_rounds}.");
    if u64::from(round_num) >= arbiter_rounds {
        round_guidance.push_str("\n\n");
        round_guidance.push_str(FINAL_QA_GUIDANCE);
    }

    let prompt = interpolate(
        QUESTION_TEMPLATE,
        &[
            ("{{pr_number}}", &pr_number),
            ("{{pr_title}}", &pr_title),
            ("{{repo}}", &repo),
            ("{{repo_docs}}", &repo_docs),
            ("{{context_path}}", &context_path),
            ("{{previous_review}}", &previous_review),
            ("{{questions}}", &questions),
            ("{{round_guidance}}", &round_guidance),
            ("{{evidence_path}}", &base.join("results/evidence").display().to_string()),
            ("{{change_history}}", &change_history_section(base)),
        ],
    );

    let out_path = results.join(format!("round-{round_num}-{agent}-question.md"));
    write_prompt(&out_path, &prompt)?;
    println!("{}", out_path.display());
    Ok(())
}

// ---------------------------------------------------------------------------
// Helper functions
// ---------------------------------------------------------------------------

/// Large convention documents remain available without inflating every dispatch.
fn repo_docs_section(base: &Path) -> String {
    let docs = evidence_section(base, "repo-docs.md");
    if docs.trim().is_empty() {
        "No docs found.".to_string()
    } else {
        docs
    }
}

fn change_history_section(base: &Path) -> String {
    let history = evidence_section(base, "change-history.md");
    if history.trim().is_empty() {
        "No change history snapshot available. Do not infer code age from filesystem timestamps.".into()
    } else {
        history
    }
}

const INLINE_EVIDENCE_BYTES: u64 = 32 * 1024;
const PROMPT_BYTES: usize = 512 * 1024;

fn prepare_evidence(base: &Path) -> Result<(), Box<dyn std::error::Error>> {
    let directory = base.join("results/evidence");
    if directory.symlink_metadata().is_ok_and(|meta| meta.file_type().is_symlink()) {
        return Err("Evidence directory must not be a symbolic link".into());
    }
    std::fs::create_dir_all(&directory)?;
    for name in ["diff.txt", "changed-files.txt", "repo-docs.md", "change-history.md", "previous-review.md", "previous-decisions.md", "github-discussions.md", "pr-metadata.json", "reviewer-tasks.md", "ticket-context.md"] {
        let source = if name == "ticket-context.md" { base.join("context").join(name) } else { base.join("results").join(name) };
        let target = directory.join(name);
        if target.symlink_metadata().is_ok_and(|meta| meta.file_type().is_symlink()) {
            return Err(format!("Evidence file must not be a symbolic link: {}", target.display()).into());
        }
        match source.symlink_metadata() {
            Ok(meta) if meta.is_file() => { std::fs::copy(&source, &target)?; }
            Ok(_) => return Err(format!("Evidence source is not a regular file: {}", source.display()).into()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                if target.exists() { std::fs::remove_file(&target)?; }
            }
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}

fn evidence_reference(base: &Path, name: &str) -> String {
    let path = base.join("results/evidence").join(name);
    match path.metadata() {
        Ok(meta) => format!("Read the full saved evidence at `{}` ({} bytes) in bounded sections. It is not embedded here; do not treat it as reviewed until read.", path.display(), meta.len()),
        Err(_) => format!("No saved {name} evidence is available."),
    }
}

fn evidence_section(base: &Path, name: &str) -> String {
    let path = base.join("results/evidence").join(name);
    let Ok(file) = std::fs::File::open(&path) else { return String::new() };
    let mut text = String::new();
    if file.take(INLINE_EVIDENCE_BYTES + 1).read_to_string(&mut text).is_ok() && text.len() <= INLINE_EVIDENCE_BYTES as usize {
        text
    } else {
        evidence_reference(base, name)
    }
}

fn bounded_text(text: &str, reference: &str) -> String {
    if text.len() <= INLINE_EVIDENCE_BYTES as usize { text.to_string() } else { reference.to_string() }
}

fn write_prompt(path: &Path, prompt: &str) -> Result<(), Box<dyn std::error::Error>> {
    if prompt.len() > PROMPT_BYTES {
        return Err("Assembled prompt exceeds the 512 KiB dispatch budget; reduce supplied tasks or review/Q&A text. Saved evidence was not truncated.".into());
    }
    std::fs::write(path, prompt)?;
    Ok(())
}

/// Returns file contents as a String, or empty string if file doesn't exist.
fn read_if_exists(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap_or_default()
}

fn resolved_ticket_id(results: &Path, meta: &serde_json::Value) -> String {
    let saved = read_if_exists(&results.join("ticket-id.txt"));
    if !saved.trim().is_empty() {
        return saved.trim().to_string();
    }

    let title = str_field(meta, "title");
    let body = str_field(meta, "body");
    let branch = str_field(meta, "headRefName");
    crate::pr::detect_ticket(&format!("{title} {body} {branch}"))
        .unwrap_or_else(|| "none".to_string())
}

/// Capitalizes the first ASCII letter of a string.
fn capitalize(s: &str) -> String {
    let mut chars = s.chars();
    match chars.next() {
        None => String::new(),
        Some(c) => c.to_uppercase().collect::<String>() + chars.as_str(),
    }
}

fn ci_checks_section(meta: &serde_json::Value) -> String {
    let Some(checks) = meta["statusCheckRollup"].as_array().filter(|checks| !checks.is_empty()) else {
        return "No CI check results are available in this saved snapshot. Do not assume CI passed or failed, or reduce confidence solely because these results are unavailable.".into();
    };
    let mut section = format!(
        "GitHub CI snapshot for PR head `{}`. This is saved context, not a live status query.\n\n",
        meta["headRefOid"].as_str().unwrap_or("unknown")
    );
    for check in checks {
        let name = check["name"].as_str().or_else(|| check["context"].as_str()).unwrap_or("Unnamed check");
        let status = check["status"].as_str().or_else(|| check["state"].as_str()).unwrap_or("UNKNOWN");
        let conclusion = check["conclusion"].as_str().filter(|value| !value.is_empty());
        section.push_str(&format!("- {name}: {status}"));
        if let Some(conclusion) = conclusion {
            section.push_str(&format!("; {conclusion}"));
        }
        section.push('\n');
    }
    section
}

/// Load and parse `results/pr-metadata.json`.
fn load_pr_metadata(
    results: &Path,
) -> Result<serde_json::Value, Box<dyn std::error::Error>> {
    let path = results.join("pr-metadata.json");
    let text = std::fs::read_to_string(&path)
        .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    Ok(serde_json::from_str(&text)?)
}

/// Convenience: extract a top-level string field from JSON, defaulting to "".
fn str_field(meta: &serde_json::Value, key: &str) -> String {
    meta[key].as_str().unwrap_or("").to_string()
}

/// Simple string interpolation — replace each `(placeholder, value)` pair.
fn interpolate(template: &str, pairs: &[(&str, &str)]) -> String {
    let mut out = template.to_string();
    for (placeholder, value) in pairs {
        out = out.replace(placeholder, value);
    }
    out
}

/// Parse a JSON array of task strings into a numbered markdown list.
fn parse_tasks(tasks_json: Option<&str>) -> String {
    let Some(json) = tasks_json else {
        return "No specific tasks assigned — perform a full review.".to_string();
    };
    let Ok(arr) = serde_json::from_str::<Vec<String>>(json) else {
        // Treat as plain text if not valid JSON
        return json.to_string();
    };
    if arr.is_empty() {
        return "No specific tasks assigned — perform a full review.".to_string();
    }
    arr.iter()
        .enumerate()
        .map(|(i, t)| format!("{}. {t}", i + 1))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Collect all agent reviews from the results directory.
///
/// Looks for `*-review.md` files and builds a concatenated section.
fn collect_reviews(results: &Path) -> String {
    let known_agents = ["claude", "codex", "gemini", "opencode"];
    let mut out = String::new();
    for agent in &known_agents {
        let path = results.join(format!("{agent}-review.md"));
        if path.exists() {
            if let Ok(content) = std::fs::read_to_string(&path) {
                if content.trim().is_empty() {
                    continue;
                }
                out.push_str(&format!("### {} Review\n\n", capitalize(agent)));
                out.push_str(&content);
                out.push_str("\n\n---\n\n");
            }
        }
    }

    // Also pick up any other *-review.md files not in the known list
    if let Ok(entries) = std::fs::read_dir(results) {
        for entry in entries.flatten() {
            let name = entry.file_name();
            let name_str = name.to_string_lossy();
            if name_str.ends_with("-review.md") && name_str != "previous-review.md" {
                let agent_name = name_str.trim_end_matches("-review.md");
                if !known_agents.contains(&agent_name) {
                    if let Ok(content) = std::fs::read_to_string(entry.path()) {
                        if content.trim().is_empty() {
                            continue;
                        }
                        out.push_str(&format!("### {} Review\n\n", capitalize(agent_name)));
                        out.push_str(&content);
                        out.push_str("\n\n---\n\n");
                    }
                }
            }
        }
    }

    if out.is_empty() {
        "(No agent reviews found.)".to_string()
    } else {
        out
    }
}

/// Collect Q&A round history from `arbiter-log.md` or individual round files.
fn collect_round_history(results: &Path) -> String {
    // Prefer an explicit log file
    let log_path = results.join("arbiter-log.md");
    if log_path.exists() {
        return read_if_exists(&log_path);
    }

    // Otherwise accumulate round question/answer pairs
    let mut history = String::new();
    let mut round = 1u32;
    loop {
        let mut found_any = false;
        for agent in &["claude", "codex", "gemini", "opencode"] {
            let q_path = results.join(format!("round-{round}-{agent}-question.md"));
            let a_path = results.join(format!("round-{round}-{agent}-answer.md"));
            if q_path.exists() || a_path.exists() {
                found_any = true;
                history.push_str(&format!("### Round {round} — {}\n\n", capitalize(agent)));
                if q_path.exists() {
                    history.push_str("**Questions:**\n\n");
                    history.push_str(&read_if_exists(&q_path));
                    history.push('\n');
                }
                if a_path.exists() {
                    history.push_str("**Answers:**\n\n");
                    history.push_str(&read_if_exists(&a_path));
                    history.push('\n');
                }
                history.push_str("\n---\n\n");
            }
        }
        if !found_any {
            break;
        }
        round += 1;
    }

    if history.is_empty() {
        "(No Q&A rounds yet.)".to_string()
    } else {
        history
    }
}

/// Extract the "Review Tasks" section from a context-manifest.md, if present.
fn extract_tasks_from_manifest(manifest: &str) -> String {
    if manifest.is_empty() {
        return "No specific tasks assigned — perform a full review.".to_string();
    }
    // Find "## Review Tasks" section and return its content
    if let Some(start) = manifest.find("## Review Tasks") {
        let section = &manifest[start..];
        // Find the next `##` heading (if any) to bound the section
        let content = if let Some(next) = section[3..].find("\n## ") {
            &section[..next + 3]
        } else {
            section
        };
        // Strip the heading line itself
        let body = content
            .lines()
            .skip(1)
            .collect::<Vec<_>>()
            .join("\n")
            .trim()
            .to_string();
        if body.is_empty() || body == "(none yet)" {
            return "No specific tasks assigned — perform a full review.".to_string();
        }
        return body;
    }
    "No specific tasks assigned — perform a full review.".to_string()
}

/// Determine the next round number for an agent by scanning existing files.
fn next_round_number(results: &Path, agent: &str) -> u32 {
    let mut n = 1u32;
    loop {
        let path = results.join(format!("round-{n}-{agent}-question.md"));
        if !path.exists() {
            return n;
        }
        n += 1;
    }
}

/// Parse arbiter questions JSON for a specific agent.
///
/// Accepts two shapes:
/// - `{"claude": ["q1", "q2"], "codex": [...]}` — keyed by agent name
/// - `["q1", "q2"]` — plain array (assumed to be for this agent)
fn parse_questions_for_agent(json: &str, agent: &str) -> String {
    // Try keyed object first
    if let Ok(obj) = serde_json::from_str::<serde_json::Map<String, serde_json::Value>>(json) {
        if let Some(arr) = obj.get(agent).and_then(|v| v.as_array()) {
            return format_question_list(arr);
        }
        // Return all questions concatenated if agent key not found
        let all: Vec<_> = obj
            .values()
            .filter_map(|v| v.as_array())
            .flatten()
            .collect();
        if !all.is_empty() {
            return format_question_list(&all.into_iter().cloned().collect::<Vec<_>>());
        }
    }

    // Try plain array
    if let Ok(arr) = serde_json::from_str::<Vec<String>>(json) {
        return arr
            .iter()
            .enumerate()
            .map(|(i, q)| format!("{}. {q}", i + 1))
            .collect::<Vec<_>>()
            .join("\n");
    }

    // Fallback: treat as plain text
    json.to_string()
}

fn format_question_list(arr: &[serde_json::Value]) -> String {
    arr.iter()
        .enumerate()
        .map(|(i, q)| format!("{}. {}", i + 1, q.as_str().unwrap_or("")))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Extract a `owner/repo` slug from a GitHub PR URL.
///
/// `https://github.com/owner/repo/pull/N` → `owner/repo`
fn repo_from_url(url: &str) -> String {
    // Strip https://github.com/ prefix and take first two path segments
    let stripped = url
        .trim_start_matches("https://")
        .trim_start_matches("http://")
        .trim_start_matches("github.com/");
    let parts: Vec<&str> = stripped.splitn(3, '/').collect();
    if parts.len() >= 2 {
        format!("{}/{}", parts[0], parts[1])
    } else {
        url.to_string()
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    /// The third home of the label vocabulary. Not compiled into the
    /// binary — the skill reads it from disk — so the guard test pulls it
    /// in here to keep all three copies in step.
    const REPORT_FORMAT: &str = include_str!("../references/report-format.md");

    #[test]
    fn test_capitalize() {
        assert_eq!(capitalize("claude"), "Claude");
        assert_eq!(capitalize(""), "");
        assert_eq!(capitalize("x"), "X");
        assert_eq!(capitalize("already"), "Already");
    }

    #[test]
    fn test_interpolate() {
        let tmpl = "Hello {{name}}, you have {{count}} messages.";
        let result = interpolate(tmpl, &[("{{name}}", "Alice"), ("{{count}}", "3")]);
        assert_eq!(result, "Hello Alice, you have 3 messages.");
    }

    #[test]
    fn test_parse_tasks_none() {
        let t = parse_tasks(None);
        assert!(t.contains("full review"));
    }

    #[test]
    fn test_parse_tasks_json_array() {
        let t = parse_tasks(Some(r#"["Check auth", "Verify migrations"]"#));
        assert!(t.contains("1. Check auth"));
        assert!(t.contains("2. Verify migrations"));
    }

    #[test]
    fn test_parse_tasks_empty_array() {
        let t = parse_tasks(Some("[]"));
        assert!(t.contains("full review"));
    }

    #[test]
    fn test_repo_from_url() {
        assert_eq!(
            repo_from_url("https://github.com/owner/myrepo/pull/42"),
            "owner/myrepo"
        );
        assert_eq!(repo_from_url("https://github.com/a/b"), "a/b");
    }

    /// Reviewer follow-up questions may use the clone and supplied round context,
    /// but not unavailable external sources.
    #[test]
    fn test_arbiter_template_limits_questions_to_supplied_evidence() {
        assert!(ARBITER_TEMPLATE.contains(
            "Keep every question answerable using the cloned repo or the supplied PRR context."
        ));
        assert!(ARBITER_TEMPLATE.contains("Fetched ticket attachments"));
        assert!(ARBITER_TEMPLATE.contains("Never ask an agent to fetch"));
    }

    #[test]
    fn test_parse_questions_keyed() {
        let json = r#"{"claude": ["What about line 10?", "Did you check auth?"]}"#;
        let q = parse_questions_for_agent(json, "claude");
        assert!(q.contains("1. What about line 10?"));
        assert!(q.contains("2. Did you check auth?"));
    }

    #[test]
    fn test_parse_questions_plain_array() {
        let json = r#"["Q one", "Q two"]"#;
        let q = parse_questions_for_agent(json, "codex");
        assert!(q.contains("1. Q one"));
        assert!(q.contains("2. Q two"));
    }

    #[test]
    fn test_read_if_exists_missing() {
        let p = Path::new("/tmp/does-not-exist-prr-test-12345.txt");
        assert_eq!(read_if_exists(p), "");
    }

    #[test]
    fn test_extract_tasks_from_manifest_empty() {
        let t = extract_tasks_from_manifest("");
        assert!(t.contains("full review"));
    }

    #[test]
    fn test_extract_tasks_from_manifest_with_tasks() {
        let manifest = "# Context\n\n## Review Tasks\n\n1. Check migrations\n2. Verify auth\n";
        let t = extract_tasks_from_manifest(manifest);
        assert!(t.contains("Check migrations"));
        assert!(t.contains("Verify auth"));
    }

    #[test]
    fn test_next_round_number_no_files() {
        let dir = std::env::temp_dir();
        assert_eq!(next_round_number(&dir, "claude-nonexistent"), 1);
    }

    #[test]
    fn test_collect_reviews_empty_dir() {
        let dir = tempfile::tempdir().unwrap();
        let reviews = collect_reviews(dir.path());
        assert!(reviews.contains("No agent reviews found"));
    }

    #[test]
    fn test_collect_reviews_with_file() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("claude-review.md"), "## Verdict\n\nAPPROVE\n").unwrap();
        let reviews = collect_reviews(dir.path());
        assert!(reviews.contains("Claude Review"));
        assert!(reviews.contains("APPROVE"));
    }

    #[test]
    fn test_collect_reviews_excludes_previous_report() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("previous-review.md"),
            "## Verdict\n\nREQUEST_CHANGES\n",
        )
        .unwrap();
        let reviews = collect_reviews(dir.path());
        assert!(reviews.contains("No agent reviews found"));
        assert!(!reviews.contains("Previous Review"));
    }

    #[test]
    fn test_collect_reviews_excludes_empty_output() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("codex-review.md"), "\n").unwrap();
        std::fs::write(dir.path().join("opencode-review.md"), "APPROVE\n").unwrap();
        let reviews = collect_reviews(dir.path());
        assert!(!reviews.contains("Codex Review"));
        assert!(reviews.contains("Opencode Review"));
    }

    #[test]
    fn test_resolved_ticket_id_prefers_saved_context_value() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("ticket-id.txt"), "OVERRIDE-42\n")
            .unwrap();
        let meta = serde_json::json!({
            "title": "Detected PROJ-1",
            "body": "",
            "headRefName": "feature/PROJ-1"
        });
        assert_eq!(resolved_ticket_id(dir.path(), &meta), "OVERRIDE-42");
    }

    #[test]
    fn test_build_review_writes_output() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        std::fs::create_dir_all(base.join("results")).unwrap();
        std::fs::create_dir_all(base.join("context")).unwrap();

        let meta = serde_json::json!({
            "number": 99,
            "title": "Test PR",
            "url": "https://github.com/owner/repo/pull/99",
            "author": {"login": "testuser"},
            "headRefName": "feat/test",
            "baseRefName": "main",
            "body": "PROJ-123 test body",
            "headRefOid": "saved-head",
            "statusCheckRollup": [{"name": "RSpec", "status": "COMPLETED", "conclusion": "SUCCESS"}]
        });
        std::fs::write(
            base.join("results/pr-metadata.json"),
            serde_json::to_string(&meta).unwrap(),
        )
        .unwrap();
        std::fs::write(base.join("results/diff.txt"), "diff content").unwrap();
        std::fs::write(base.join("results/changed-files.txt"), "src/main.rs").unwrap();
        std::fs::write(base.join("results/change-history.md"), "Prior commit: preserve the API boundary.").unwrap();

        build_review(
            base.to_str().unwrap(),
            Some(r#"["Check auth", "Verify rollback"]"#),
        )
        .unwrap();

        let out = std::fs::read_to_string(base.join("results/review-prompt.md")).unwrap();
        assert!(out.contains("Test PR"));
        assert!(out.contains("PROJ-123 test body"));
        assert!(!out.contains("{{pr_body}}"));
        assert!(out.contains("testuser"));
        assert!(out.contains("feat/test"));
        assert!(!out.contains("diff content"));
        assert!(out.contains("results/evidence/diff.txt"));
        assert_eq!(std::fs::read_to_string(base.join("results/evidence/diff.txt")).unwrap(), "diff content");
        assert!(out.contains("Check auth"));
        assert!(out.contains("Prior commit: preserve the API boundary."));
        assert!(!out.contains("{{change_history}}"));
        assert!(out.contains("GitHub CI snapshot for PR head `saved-head`"));
        assert!(out.contains("RSpec: COMPLETED; SUCCESS"));
        assert!(!out.contains("{{ci_checks}}"));
        let tasks = std::fs::read_to_string(base.join("results/reviewer-tasks.md")).unwrap();
        assert!(tasks.contains("Verify rollback"));
    }

    #[test]
    fn test_build_arbiter_writes_output() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        std::fs::create_dir_all(base.join("results")).unwrap();

        let meta = serde_json::json!({
            "number": 7,
            "title": "Arbiter Test",
            "url": "https://github.com/acme/proj/pull/7",
            "author": {"login": "dev"},
            "headRefName": "fix/bug",
            "baseRefName": "main",
            "body": "Preserve existing defaults while fixing the boundary."
        });
        std::fs::write(
            base.join("results/pr-metadata.json"),
            serde_json::to_string(&meta).unwrap(),
        )
        .unwrap();
        std::fs::write(
            base.join("results/claude-review.md"),
            "## Verdict\n\nAPPROVE\n",
        )
        .unwrap();
        std::fs::write(
            base.join("results/reviewer-tasks.md"),
            "1. Check authorization boundaries",
        )
        .unwrap();

        build_arbiter(base.to_str().unwrap()).unwrap();

        let out = std::fs::read_to_string(base.join("results/arbiter-prompt.md")).unwrap();
        assert!(out.contains("Arbiter Test"));
        assert!(out.contains("Preserve existing defaults while fixing the boundary."));
        assert!(!out.contains("{{pr_body}}"));
        assert!(out.contains("Claude Review"));
        assert!(out.contains("APPROVE"));
        assert!(out.contains("Check authorization boundaries"));
        assert!(out.contains("No change history snapshot available."));
        assert!(!out.contains("{{change_history}}"));
        assert!(out.contains("No CI check results are available in this saved snapshot"));
        assert!(!out.contains("{{ci_checks}}"));
        assert!(out.contains("When the dispatch marks the next Q&A round as final"));
        assert!(out.contains(FINAL_QA_GUIDANCE));
        assert!(!out.contains("{{final_qa_guidance}}"));
    }

    #[test]
    fn large_evidence_is_preserved_without_expanding_dispatch_prompts() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        std::fs::create_dir_all(base.join("results")).unwrap();
        std::fs::create_dir_all(base.join("context")).unwrap();
        let description = "Description evidence 漢字".repeat(10_000);
        let meta = serde_json::json!({"number": 42, "title": "Large PR", "url": "https://github.com/acme/repo/pull/42", "body": description});
        std::fs::write(base.join("results/pr-metadata.json"), meta.to_string()).unwrap();
        let diff = "diff --git a/source b/source\n+complete 🙂 diff evidence\n".repeat(50_000);
        std::fs::write(base.join("results/diff.txt"), &diff).unwrap();
        let context = "full convention and ticket evidence 漢字\n".repeat(4000);
        for name in ["repo-docs.md", "change-history.md", "previous-review.md", "previous-decisions.md", "github-discussions.md", "changed-files.txt"] {
            std::fs::write(base.join("results").join(name), &context).unwrap();
        }
        std::fs::write(base.join("context/ticket-context.md"), &context).unwrap();
        std::fs::write(base.join("results/codex-review.md"), "Current reviewer private evidence").unwrap();
        build_review(base.to_str().unwrap(), None).unwrap();
        build_arbiter(base.to_str().unwrap()).unwrap();
        build_question(base.to_str().unwrap(), "codex", "[\"Verify the caller\"]", Some(1)).unwrap();
        for name in ["review-prompt.md", "arbiter-prompt.md", "round-1-codex-question.md"] {
            let prompt = std::fs::read_to_string(base.join("results").join(name)).unwrap();
            assert!(prompt.len() < 64 * 1024, "{name} unnecessarily embeds large evidence");
            assert!(!prompt.contains("complete 🙂 diff evidence"));
            assert!(prompt.contains("results/evidence/repo-docs.md"));
        }
        assert_eq!(std::fs::read_to_string(base.join("results/evidence/diff.txt")).unwrap(), diff);
        assert_eq!(std::fs::read_to_string(base.join("results/evidence/ticket-context.md")).unwrap(), context);
        for name in ["previous-decisions.md", "github-discussions.md"] {
            assert_eq!(std::fs::read_to_string(base.join("results/evidence").join(name)).unwrap(), context);
            for prompt in ["review-prompt.md", "arbiter-prompt.md"] {
                assert!(std::fs::read_to_string(base.join("results").join(prompt)).unwrap().contains(&format!("results/evidence/{name}")));
            }
        }
        assert!(!base.join("results/evidence/codex-review.md").exists());
        let reviewer = std::fs::read_to_string(base.join("results/review-prompt.md")).unwrap();
        assert!(!reviewer.contains("Current reviewer private evidence"));
        assert!(!reviewer.contains("Description evidence"));
        assert!(reviewer.contains("results/evidence/pr-metadata.json"));
        std::fs::remove_file(base.join("results/previous-review.md")).unwrap();
        prepare_evidence(base).unwrap();
        assert!(!base.join("results/evidence/previous-review.md").exists());
    }

    #[test]
    fn dispatch_budget_fails_explicitly_instead_of_truncating_instructions() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("prompt.md");
        assert!(write_prompt(&path, &"x".repeat(PROMPT_BYTES + 1)).is_err());
        assert!(!path.exists());
    }

    #[cfg(unix)]
    #[test]
    fn evidence_exports_reject_symbolic_links() {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        std::fs::create_dir(base.join("results")).unwrap();
        symlink(base.join("results"), base.join("results/evidence")).unwrap();
        assert!(prepare_evidence(base).is_err());
        std::fs::remove_file(base.join("results/evidence")).unwrap();
        std::fs::create_dir(base.join("results/evidence")).unwrap();
        std::fs::write(base.join("results/diff.txt"), "saved diff").unwrap();
        symlink(base.join("results/diff.txt"), base.join("results/evidence/diff.txt")).unwrap();
        assert!(prepare_evidence(base).is_err());
    }

    #[test]
    fn test_build_question_writes_output() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        std::fs::create_dir_all(base.join("results")).unwrap();

        let meta = serde_json::json!({
            "number": 3,
            "title": "Question Test",
            "url": "https://github.com/x/y/pull/3",
            "author": {"login": "qa"},
            "headRefName": "feat/q",
            "baseRefName": "main",
            "body": ""
        });
        std::fs::write(
            base.join("results/pr-metadata.json"),
            serde_json::to_string(&meta).unwrap(),
        )
        .unwrap();
        std::fs::write(
            base.join("results/claude-review.md"),
            "My prior review text.",
        )
        .unwrap();

        let questions = r#"{"claude": ["Did you check line 42?"]}"#;
        build_question(base.to_str().unwrap(), "claude", questions, Some(2)).unwrap();

        let out_path = base.join("results/round-2-claude-question.md");
        assert!(out_path.exists());
        let out = std::fs::read_to_string(&out_path).unwrap();
        assert!(out.contains("Did you check line 42?"));
        assert!(out.contains("My prior review text."));
        assert!(out.contains("No change history snapshot available."));
        assert!(!out.contains("{{change_history}}"));
        assert!(!out.contains("{{round_guidance}}"));
    }

    #[test]
    fn final_qa_guidance_follows_configured_limits_for_both_reviewers() {
        for limit in [1, 2, 5] {
            for agent in ["opencode", "codex"] {
                for automatic in [false, true] {
                    let dir = tempfile::tempdir().unwrap();
                    let results = dir.path().join("results");
                    std::fs::create_dir(&results).unwrap();
                    std::fs::write(results.join("pr-metadata.json"), r#"{"number":1,"title":"Test PR"}"#).unwrap();
                    for round in 1..=limit {
                        build_question_with_limit(
                            dir.path().to_str().unwrap(), agent, r#"["Verify F-01."]"#,
                            if automatic { None } else { Some(round) }, u64::from(limit),
                        ).unwrap();
                        let prompt = std::fs::read_to_string(results.join(format!("round-{round}-{agent}-question.md"))).unwrap();
                        assert!(prompt.contains(&format!("Q&A round: {round} of {limit}.")));
                        assert_eq!(prompt.contains(FINAL_QA_GUIDANCE), round == limit,
                            "{agent}: round {round}, configured limit {limit}, automatic={automatic}");
                        assert!(prompt.contains("1. Verify F-01."));
                        assert!(!prompt.contains("{{round_guidance}}"));
                    }
                }
            }
        }
    }

    #[test]
    fn test_templates_share_the_label_vocabulary() {
        const LABELS: [&str; 6] = [
            "Previous behavior",
            "On this branch",
            "What this adds",
            "Existing behavior",
            "What's wrong",
            "What's missing",
        ];
        for label in LABELS {
            for (name, text) in [
                ("review-prompt.md", REVIEW_TEMPLATE),
                ("arbiter-prompt.md", ARBITER_TEMPLATE),
                ("report-format.md", REPORT_FORMAT),
            ] {
                assert!(
                    text.contains(label),
                    "{name} is missing the `{label}` slot label"
                );
            }
        }
    }

    #[test]
    fn templates_require_briefing_assessments_and_scoped_review_policies() {
        for template in [REVIEW_TEMPLATE, ARBITER_TEMPLATE] {
            for heading in ["Change Summary", "Overall Assessment", "Code Quality", "Backwards Compatibility"] {
                assert!(template.contains(&format!("## {heading}\n")), "missing {heading}");
            }
            for policy in ["Intended", "Unintended", "Unclear", "non-blocking", "tradeoff", "filesystem", "author-reported", "runtime"] {
                assert!(template.to_lowercase().contains(&policy.to_lowercase()), "missing {policy}");
            }
            assert!(template.contains("{{change_history}}"));
        }
        assert!(REVIEW_TEMPLATE.contains("Existing patterns are evidence, not rules to preserve automatically"));
        assert!(REVIEW_TEMPLATE.contains("Leave untouched code alone"));
        assert!(ARBITER_TEMPLATE.contains("leave unrelated old code alone"));
        assert!(ARBITER_TEMPLATE.contains("Agreement alone is not proof"));
        assert!(ARBITER_TEMPLATE.contains("suggestions alone never justify REQUEST_CHANGES"));
    }

    #[test]
    fn ci_context_preserves_failures_pending_checks_and_legacy_statuses() {
        let meta = serde_json::json!({
            "headRefOid": "snapshot",
            "statusCheckRollup": [
                {"name": "unit", "status": "COMPLETED", "conclusion": "FAILURE"},
                {"name": "integration", "status": "IN_PROGRESS", "conclusion": ""},
                {"context": "lint", "state": "SUCCESS"}
            ]
        });
        let section = ci_checks_section(&meta);
        assert!(section.contains("unit: COMPLETED; FAILURE"));
        assert!(section.contains("integration: IN_PROGRESS\n"));
        assert!(section.contains("lint: SUCCESS\n"));
        for missing in [serde_json::json!({}), serde_json::json!({"statusCheckRollup": []})] {
            assert!(ci_checks_section(&missing).contains("Do not assume CI passed or failed"));
        }
    }

    #[test]
    fn arbiter_statistics_require_provenance_without_manufacturing_consensus() {
        for field in ["### Review Statistics", "finding_id", "final_finding_ids", "not_reached", "unassessed", "out_of_scope", "unresolved"] {
            assert!(ARBITER_TEMPLATE.contains(field), "missing {field}");
        }
        assert!(ARBITER_TEMPLATE.contains("Missing evidence alone is unresolved, not invalid"));
        assert!(ARBITER_TEMPLATE.contains("exhausting\nthe Q&A limit is not agreement"));
        assert!(!REVIEW_TEMPLATE.contains("### Review Statistics"));
    }

    #[test]
    fn behavioral_examples_stay_evidence_grounded_in_each_prompt() {
        for template in [REVIEW_TEMPLATE, ARBITER_TEMPLATE, QUESTION_TEMPLATE] {
            assert!(template.contains("concrete example scenario"));
            assert!(template.contains("not observed incidents or executed tests"));
            assert!(template.contains("unverified"));
        }
        for template in [REVIEW_TEMPLATE, ARBITER_TEMPLATE] {
            assert!(template.contains("\n- **Example Scenario:**"));
        }
    }

    #[test]
    fn test_templates_demonstrate_nested_why_this_matters() {
        for (name, template) in [
            ("review-prompt.md", REVIEW_TEMPLATE),
            ("arbiter-prompt.md", ARBITER_TEMPLATE),
        ] {
            let lines: Vec<&str> = template.lines().collect();
            let nested = lines.windows(2).any(|w| {
                w[0].trim_start().starts_with("- **Why this matters:**")
                    && w[1].starts_with("  - **")
            });
            assert!(
                nested,
                "{name} must show `Why this matters` followed by an indented \
                 sub-bullet — a flattened one-line template teaches the shape \
                 this change exists to remove"
            );
        }
    }

    #[test]
    fn test_templates_require_boundary_and_language_checks() {
        assert!(REVIEW_TEMPLATE.contains("direct callers and important downstream consumers"));
        assert!(REVIEW_TEMPLATE.contains("final boundary audit"));
        assert!(REVIEW_TEMPLATE.contains("language, runtime"));
        assert!(ARBITER_TEMPLATE.contains("Treat agreement as a claim to verify"));
        assert!(ARBITER_TEMPLATE.contains("final consumer or sink"));
        assert!(ARBITER_TEMPLATE.contains("language/runtime"));
    }
}
