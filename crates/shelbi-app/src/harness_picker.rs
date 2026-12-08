//! The Harness and Default model pickers, toolkit-free: a runner kind and
//! the model it runs, with the choices each picker offers. One model behind
//! every place that asks for them: the orchestrator onboarding's "Choose
//! your Orchestrator" step ([`crate::onboarding`]) and the new-project flow's
//! "Agent defaults" step ([`crate::add_project_wizard`] on the desktop,
//! [`crate::overlay::add_project`] in the TUI).
//!
//! Harness lists [`runner_options`] (Claude Code · Anthropic, Codex ·
//! OpenAI, OpenCode, Generic). Default model offers "Use runner default" (`None`),
//! then the runner's [`suggested_models`], then the chosen model when it's
//! none of those (a name typed in, or one already on disk). OpenCode's are
//! what `opencode models` lists ([`crate::opencode_models`]; its
//! `provider/model` ids depend on the user's providers), and a typed name
//! only while that can't answer; a generic runner takes none.

use shelbi_core::RunnerKind;
use shelbi_state::agents_config::runner_options;

use crate::settings::agent_editor::RUNNER_DEFAULT;
use crate::settings::agents::runner_label;
use crate::view::{HarnessOption, ModelOption};

/// The last row of a Default model or Model picker: a name typed in, for a
/// model the list doesn't have (and OpenCode's only way while its list
/// can't be read).
pub const CUSTOM_MODEL: &str = "Custom model…";

/// The company behind a runner, shown beside its name.
pub fn provider(kind: RunnerKind) -> Option<&'static str> {
    match kind {
        RunnerKind::Claude => Some("Anthropic"),
        RunnerKind::Codex => Some("OpenAI"),
        RunnerKind::Grok => Some("xAI"),
        RunnerKind::Antigravity => Some("Google"),
        // OpenCode and Pi run models from any provider the user configured.
        RunnerKind::OpenCode | RunnerKind::Pi | RunnerKind::Generic => None,
    }
}

/// A model's name as the picker shows it: the suggested aliases by their
/// product names, anything else as typed.
pub fn model_label(model: &str) -> String {
    match model {
        "opus" => "Opus".into(),
        "sonnet" => "Sonnet".into(),
        "haiku" => "Haiku".into(),
        "gpt-5" => "GPT-5".into(),
        "gpt-5-codex" => "GPT-5 Codex".into(),
        other => other.into(),
    }
}

/// `kind` takes a model Shelbi can set.
pub fn takes_model(kind: RunnerKind) -> bool {
    shelbi_core::takes_model(kind)
}

/// The models a picker suggests for `kind`: Claude's and Codex's fixed
/// aliases, live CLI-discovered models for OpenCode, Grok, Antigravity, and Pi
/// (none while the probe runs or when it can't answer: a typed name then), a
/// generic runner's none.
pub fn suggested_models(kind: RunnerKind) -> Vec<String> {
    if crate::runner_models::has_dynamic_catalog(kind) {
        return crate::runner_models::ids(kind);
    }
    shelbi_core::model_suggestions(kind).iter().map(|m| m.to_string()).collect()
}

/// The note under Default model for a runner that takes none.
pub fn no_model_note(kind: RunnerKind) -> String {
    format!("{} runners take no model.", runner_label(kind))
}

/// The two pickers' choice.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HarnessPicker {
    runner: RunnerKind,
    /// `None`: the runner's default.
    model: Option<String>,
}

impl Default for HarnessPicker {
    /// Claude Code on its default model.
    fn default() -> Self {
        HarnessPicker::new(RunnerKind::Claude, None)
    }
}

impl HarnessPicker {
    pub fn new(runner: RunnerKind, model: Option<String>) -> HarnessPicker {
        let mut picker = HarnessPicker { runner, model: None };
        picker.set_model(model.as_deref());
        picker
    }

    /// The runner chosen.
    pub fn runner(&self) -> RunnerKind {
        self.runner
    }

    /// The model chosen (`None`: the runner's default).
    pub fn model(&self) -> Option<&str> {
        self.model.as_deref()
    }

    /// Choose the runner, starting its model on `model` (what that runner
    /// already uses, or `None`). `false` when it was already chosen (the
    /// model is kept).
    pub fn set_runner(&mut self, kind: RunnerKind, model: Option<String>) -> bool {
        if kind == self.runner {
            return false;
        }
        self.runner = kind;
        self.model = None;
        self.set_model(model.as_deref());
        true
    }

    /// Choose the model: a suggestion, any other text (trimmed; blank is the
    /// runner's default), or `None`. A runner that takes no model keeps
    /// `None`.
    pub fn set_model(&mut self, model: Option<&str>) {
        self.model = model
            .map(str::trim)
            .filter(|m| !m.is_empty() && self.takes_model())
            .map(str::to_string);
    }

    /// The chosen runner takes a model Shelbi can set.
    pub fn takes_model(&self) -> bool {
        takes_model(self.runner)
    }

    /// Harness's choices, the chosen one selected.
    pub fn harnesses(&self) -> Vec<HarnessOption> {
        runner_options()
            .into_iter()
            .map(|r| HarnessOption {
                kind: r.kind,
                label: runner_label(r.kind).into(),
                provider: provider(r.kind).map(str::to_string),
                selected: r.kind == self.runner,
            })
            .collect()
    }

    /// Default model's choices: the runner's default, its suggestions, and
    /// the chosen model when it's none of them. Empty for a runner that
    /// takes no model.
    pub fn models(&self) -> Vec<ModelOption> {
        if !self.takes_model() {
            return Vec::new();
        }
        let mut out = vec![ModelOption {
            model: None,
            label: RUNNER_DEFAULT.into(),
            selected: self.model.is_none(),
        }];
        let mut models = suggested_models(self.runner);
        if let Some(own) = &self.model {
            if !models.contains(own) {
                models.push(own.clone());
            }
        }
        out.extend(models.into_iter().map(|m| ModelOption {
            label: model_label(&m),
            selected: self.model.as_deref() == Some(m.as_str()),
            model: Some(m),
        }));
        out
    }

    /// What the Default model picker shows.
    pub fn model_label(&self) -> String {
        self.model.as_deref().map_or_else(|| RUNNER_DEFAULT.to_string(), model_label)
    }

    /// The choice as the new-project flow saves it.
    pub fn defaults(&self) -> shelbi_core::AgentDefaults {
        shelbi_core::AgentDefaults { runner: self.runner, model: self.model.clone() }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_starts_on_claude_code_and_its_default_model() {
        let p = HarnessPicker::default();
        assert_eq!(p.runner(), RunnerKind::Claude);
        assert_eq!(p.model(), None);
        assert_eq!(p.model_label(), RUNNER_DEFAULT);
        let h = p.harnesses();
        assert_eq!(
            h.iter().map(|h| (h.label.as_str(), h.provider.as_deref())).collect::<Vec<_>>(),
            [
                ("Claude Code", Some("Anthropic")),
                ("Codex", Some("OpenAI")),
                ("OpenCode", None),
                ("Grok", Some("xAI")),
                ("Antigravity", Some("Google")),
                ("Pi", None),
                ("Generic", None),
            ]
        );
        assert!(h[0].selected && !h[1].selected);
        let m = p.models();
        assert_eq!(m.iter().map(|o| o.label.as_str()).collect::<Vec<_>>(), [RUNNER_DEFAULT, "Opus", "Sonnet", "Haiku"]);
        assert!(m[0].selected);
    }

    #[test]
    fn a_new_runner_starts_on_the_model_it_is_handed() {
        let mut p = HarnessPicker::default();
        p.set_model(Some("opus"));
        assert!(p.set_runner(RunnerKind::Codex, Some("gpt-5".into())));
        assert_eq!(p.model(), Some("gpt-5"));
        assert_eq!(p.model_label(), "GPT-5");
        assert!(!p.set_runner(RunnerKind::Codex, None), "the same runner keeps its model");
        assert_eq!(p.model(), Some("gpt-5"));
    }

    #[test]
    fn a_typed_model_is_trimmed_and_listed() {
        let mut p = HarnessPicker::default();
        p.set_model(Some("  claude-opus-5-5 "));
        assert_eq!(p.model(), Some("claude-opus-5-5"));
        let m = p.models();
        assert_eq!(m.last().map(|o| (o.label.as_str(), o.selected)), Some(("claude-opus-5-5", true)));
        p.set_model(Some("   "));
        assert_eq!(p.model(), None, "blank is the runner's default");
    }

    #[test]
    fn generic_takes_no_model() {
        let mut p = HarnessPicker::default();
        p.set_runner(RunnerKind::Generic, Some("x".into()));
        assert_eq!(p.model(), None);
        assert!(!p.takes_model());
        assert!(p.models().is_empty());
        assert_eq!(no_model_note(RunnerKind::Generic), "Generic runners take no model.");
    }

    #[test]
    fn opencode_lists_the_models_opencode_reports() {
        let mut p = HarnessPicker::default();
        p.set_runner(RunnerKind::OpenCode, None);
        // Nothing listed: only the runner's default (and a typed name).
        assert_eq!(p.models().iter().map(|o| o.label.as_str()).collect::<Vec<_>>(), [RUNNER_DEFAULT]);
        crate::opencode_models::set_for_this_thread(Some(crate::opencode_models::listed(&[
            ("anthropic/claude-sonnet-5-5", &["high", "max"]),
            ("opencode/big-pickle", &[]),
        ])));
        p.set_model(Some("custom/typed"));
        assert_eq!(
            p.models().iter().map(|o| (o.label.as_str(), o.selected)).collect::<Vec<_>>(),
            [
                (RUNNER_DEFAULT, false),
                ("anthropic/claude-sonnet-5-5", false),
                ("opencode/big-pickle", false),
                ("custom/typed", true)
            ]
        );
        crate::opencode_models::set_for_this_thread(None);
    }
}
