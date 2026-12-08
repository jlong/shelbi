//! Pure parsers for live model catalogs reported by `grok`, `agy` (Antigravity),
//! and `pi`. Kept in `shelbi-core` with zero I/O so both `shelbi-app`'s
//! background probes and unit tests exercise the exact same parsing logic.

use crate::ReasoningEffort;

/// One model `pi --list-models` reports: its `provider/model` id and whether
/// Pi marks it as supporting thinking levels.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PiModel {
    /// `provider/model`, as `pi --model` takes it.
    pub id: String,
    /// `true` when the table's `thinking` column is `yes`.
    pub thinking: bool,
}

/// One base model `agy models` reports, with the [`ReasoningEffort`] levels
/// that model supports (`agy` lists each effort variant as `<base>-<effort>`
/// and accepts `--model <base> --effort <level>`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AntigravityModel {
    /// Base model id (without any trailing `-low`/`-medium`/`-high`/`-xhigh`
    /// effort suffix), as `agy --model` accepts it.
    pub id: String,
    /// Supported reasoning efforts, ordered lowest to highest. Empty when the
    /// model has no effort variants (e.g. `gemini-pro-orchestrator`).
    pub efforts: Vec<ReasoningEffort>,
}

/// Split an Antigravity model id into `(base_id, Some(effort))` when it ends
/// with one of `agy`'s effort suffixes (`-low`, `-medium`, `-high`, `-xhigh`,
/// `-max`). Returns `(id, None)` otherwise.
pub fn split_antigravity_effort_suffix(id: &str) -> (&str, Option<ReasoningEffort>) {
    const SUFFIXES: [(&str, ReasoningEffort); 5] = [
        ("-xhigh", ReasoningEffort::Max),
        ("-max", ReasoningEffort::Max),
        ("-high", ReasoningEffort::High),
        ("-medium", ReasoningEffort::Medium),
        ("-low", ReasoningEffort::Low),
    ];
    for (suffix, effort) in SUFFIXES {
        if let Some(base) = id.strip_suffix(suffix) {
            if !base.is_empty() {
                return (base, Some(effort));
            }
        }
    }
    (id, None)
}

/// Strip ANSI CSI escape sequences (e.g. `\x1b[2K`, `\x1b[32m`) from a line.
fn strip_ansi(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            if matches!(chars.peek(), Some('[')) {
                chars.next();
                for next in chars.by_ref() {
                    if ('@'..='~').contains(&next) {
                        break;
                    }
                }
            }
            continue;
        }
        out.push(c);
    }
    out
}

/// Parse `grok models` stdout into model ids, preserving order and dropping
/// duplicates and the synthetic `default` alias (Shelbi offers "Use runner
/// default" separately).
///
/// Expected shape:
/// ```text
/// Available models:
///   - default
///   * grok-4.7 (default)
///   - grok-4.6
/// ```
pub fn parse_grok_models(output: &str) -> Vec<String> {
    let mut seen_header = false;
    let has_header = output
        .lines()
        .any(|l| strip_ansi(l).trim().eq_ignore_ascii_case("available models:"));
    let mut models = Vec::new();
    for raw in output.lines() {
        let line = strip_ansi(raw);
        let trimmed = line.trim();
        if has_header && !seen_header {
            if trimmed.eq_ignore_ascii_case("available models:") {
                seen_header = true;
            }
            continue;
        }
        let Some(rest) = trimmed
            .strip_prefix("* ")
            .or_else(|| trimmed.strip_prefix("- "))
        else {
            continue;
        };
        let Some(id) = rest.split_whitespace().next() else {
            continue;
        };
        if id.is_empty() || id.eq_ignore_ascii_case("default") {
            continue;
        }
        if !models.iter().any(|existing| existing == id) {
            models.push(id.to_string());
        }
    }
    models
}

/// Parse `agy models` stdout into deduplicated base model entries with each
/// model's supported [`ReasoningEffort`] levels (ordered lowest to highest).
/// Handles carriage-return spinner prefixes on the first row and collapses
/// `<base>-low` / `<base>-medium` / `<base>-high` / `<base>-xhigh` rows onto
/// their base model id (`agy --model <base> --effort <level>`).
///
/// Expected shape:
/// ```text
/// \r⠋ Fetching available models...\rgemini-4-neon-high   Gemini 4 Neon (High)
/// claude-opus-5-5-high   Claude Opus 5.5 (High)
/// ```
pub fn parse_antigravity_model_entries(output: &str) -> Vec<AntigravityModel> {
    let mut entries: Vec<AntigravityModel> = Vec::new();
    for raw in output.lines() {
        // Spinner frames overwrite the start of the first line with `\r`.
        let tail = raw.rsplit('\r').next().unwrap_or(raw);
        let clean = strip_ansi(tail);
        let trimmed = clean.trim();
        if trimmed.is_empty() {
            continue;
        }
        let mut parts = trimmed.split_whitespace();
        let Some(id) = parts.next() else {
            continue;
        };
        if !looks_like_model_id(id) {
            continue;
        }
        // Skip status/error sentences such as "Fetching available models..." or
        // "Failed to start: ...".
        if matches!(
            id.to_ascii_lowercase().as_str(),
            "fetching" | "error" | "failed" | "warning" | "no" | "available" | "usage"
        ) {
            continue;
        }
        let (base, effort) = split_antigravity_effort_suffix(id);
        let entry = match entries.iter_mut().find(|e| e.id == base) {
            Some(existing) => existing,
            None => {
                entries.push(AntigravityModel {
                    id: base.to_string(),
                    efforts: Vec::new(),
                });
                entries.last_mut().expect("just pushed")
            }
        };
        if let Some(effort) = effort {
            if !entry.efforts.contains(&effort) {
                entry.efforts.push(effort);
            }
        }
    }
    for entry in &mut entries {
        entry.efforts.sort_by_key(|e| match e {
            ReasoningEffort::Low => 0,
            ReasoningEffort::Medium => 1,
            ReasoningEffort::High => 2,
            ReasoningEffort::Max => 3,
        });
    }
    entries
}

/// Parse `agy models` stdout into deduplicated base model ids, preserving
/// order. See [`parse_antigravity_model_entries`].
pub fn parse_antigravity_models(output: &str) -> Vec<String> {
    parse_antigravity_model_entries(output)
        .into_iter()
        .map(|m| m.id)
        .collect()
}

fn looks_like_model_id(token: &str) -> bool {
    !token.is_empty()
        && token.chars().all(|c| {
            c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '/' | ':' | '@')
        })
        && !token.ends_with(':')
        && token.chars().any(|c| c.is_ascii_alphanumeric())
}

/// Parse `pi --list-models` stdout into `PiModel` entries (`provider/model` +
/// whether `thinking` is `yes`), skipping any preamble/warning lines before
/// the `provider model ...` table header.
pub fn parse_pi_models(output: &str) -> Vec<PiModel> {
    let mut in_table = false;
    let mut models: Vec<PiModel> = Vec::new();
    for raw in output.lines() {
        let clean = strip_ansi(raw);
        let trimmed = clean.trim();
        if trimmed.is_empty() {
            continue;
        }
        let cols: Vec<&str> = trimmed.split_whitespace().collect();
        if !in_table {
            if cols.len() >= 2
                && cols[0].eq_ignore_ascii_case("provider")
                && cols[1].eq_ignore_ascii_case("model")
            {
                in_table = true;
            }
            continue;
        }
        if cols.len() < 2 {
            continue;
        }
        let provider = cols[0];
        let model = cols[1];
        if !looks_like_model_id(provider) || !looks_like_model_id(model) {
            continue;
        }
        let id = format!("{provider}/{model}");
        let thinking = cols.get(4).is_some_and(|v| v.eq_ignore_ascii_case("yes"));
        if !models.iter().any(|existing| existing.id == id) {
            models.push(PiModel { id, thinking });
        }
    }
    models
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grok_models_parses_bullets_default_and_deduplicates() {
        let out = "\
You are logged in with cursor.com.

Default model: grok-4.7

Available models:
  - default
  * grok-4.7 (default)
  - grok-4.6
  - claude-opus-5-5
  - grok-4.6
";
        assert_eq!(
            parse_grok_models(out),
            vec!["grok-4.7", "grok-4.6", "claude-opus-5-5"]
        );
        assert!(parse_grok_models("").is_empty());
    }

    #[test]
    fn antigravity_models_handles_spinner_and_groups_efforts() {
        let out = "\r⠋ Fetching available models...\r⠙ Fetching available models...\rgemini-4-neon-high             Gemini 4 Neon (High)\n\
                   gemini-4-neon-xhigh            Gemini 4 Neon (XHigh)\n\
                   gemini-4-neon-low              Gemini 4 Neon (Low)\n\
                   gemini-pro-orchestrator        Orchestrator (Carbon)\n\
                   claude-opus-5-5-high           Claude Opus 5.5 (High)\n\
                   claude-opus-5-5-low            Claude Opus 5.5 (Low)\n\
                   gemini-4-neon-high             Gemini 4 Neon (High)\n";
        assert_eq!(
            parse_antigravity_models(out),
            vec!["gemini-4-neon", "gemini-pro-orchestrator", "claude-opus-5-5"]
        );
        assert_eq!(
            parse_antigravity_model_entries(out),
            vec![
                AntigravityModel {
                    id: "gemini-4-neon".into(),
                    efforts: vec![ReasoningEffort::Low, ReasoningEffort::High, ReasoningEffort::Max],
                },
                AntigravityModel {
                    id: "gemini-pro-orchestrator".into(),
                    efforts: vec![],
                },
                AntigravityModel {
                    id: "claude-opus-5-5".into(),
                    efforts: vec![ReasoningEffort::Low, ReasoningEffort::High],
                },
            ]
        );
        assert!(parse_antigravity_models("Failed to start: read-only file system\n").is_empty());
    }

    #[test]
    fn pi_models_skips_extension_errors_and_parses_thinking() {
        let out = "\
Error: Failed to load extension \"/tmp/ext.ts\": boom
provider        model                                            context  max-out  thinking  images
anthropic       claude-opus-5-5                                  1M       128K     yes       yes
antigravity     gemini-pro-orchestrator                          1M       65.5K    no        yes
ollama          fufufuyangyang/Qwen2.5-Coder-7B-Instruct:latest  131.1K   16.4K    no        no
anthropic       claude-opus-5-5                                  1M       128K     yes       yes
";
        assert_eq!(
            parse_pi_models(out),
            vec![
                PiModel { id: "anthropic/claude-opus-5-5".into(), thinking: true },
                PiModel { id: "antigravity/gemini-pro-orchestrator".into(), thinking: false },
                PiModel {
                    id: "ollama/fufufuyangyang/Qwen2.5-Coder-7B-Instruct:latest".into(),
                    thinking: false
                },
            ]
        );
        assert!(parse_pi_models("Warning: No models available.\n").is_empty());
    }
}
