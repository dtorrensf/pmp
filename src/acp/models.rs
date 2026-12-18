// Copyright (C) 2026 Diego Torréns Farias
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Model selection for ACP sessions (C21).
//!
//! Agents announce their session configuration in the `session/new` response
//! as `configOptions`. PMP only offers the option whose `category` is `model`
//! (or, for older agents without categories, the conventional `model` id) and
//! applies the choice with `session/set_config_option`.
//!
//! Nothing here talks to a process: the picker is built from the parsed
//! options and the chosen value is validated against what the agent actually
//! announced, so a typo or an unavailable model fails before the prompt is
//! sent.

use super::protocol::SessionConfigOption;
pub use super::protocol::model_option;
use crate::domain::error::AppError;

/// One entry of the model picker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelChoice {
    /// Value sent to the agent. `None` keeps the agent's current default.
    pub value: Option<String>,
    /// Label shown in the TUI.
    pub label: String,
    /// Optional description from the agent.
    pub description: Option<String>,
}

/// The model selector of one session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelPicker {
    /// Configuration option id used in `session/set_config_option`.
    pub config_id: String,
    /// Current value announced by the agent, when it has one.
    pub current: Option<String>,
    /// `Agent default` followed by every selectable value.
    pub choices: Vec<ModelChoice>,
}

impl ModelPicker {
    /// Builds the picker from the announced options. `None` when the agent
    /// announced no model selector, or advertised one without selectable
    /// values: there is nothing to choose and PMP keeps the current behavior.
    pub fn from_options(options: &[SessionConfigOption]) -> Option<Self> {
        let option = model_option(options)?;
        if !option.is_select() {
            return None;
        }
        let mut choices = Vec::new();
        let current = option.current_text().map(str::to_string);
        let default_label = match &current {
            Some(value) => format!("Agent default ({value})"),
            None => "Agent default".to_string(),
        };
        choices.push(ModelChoice {
            value: None,
            label: default_label,
            description: None,
        });
        for choice in option.selectable_values() {
            choices.push(ModelChoice {
                value: Some(choice.value.clone()),
                label: choice.name.clone(),
                description: choice.description.clone(),
            });
        }
        // A single value means the default *is* that value: nothing to pick.
        if option.selectable_values().len() < 2 {
            return None;
        }
        Some(Self {
            config_id: option.id.clone(),
            current,
            choices,
        })
    }

    /// The option value behind a picker index. `None` means the default entry
    /// or an out-of-range index, which callers treat as "keep the default".
    pub fn value_at(&self, selected: usize) -> Option<&str> {
        self.choices
            .get(selected)
            .and_then(|choice| choice.value.as_deref())
    }
}

/// Resolves the value to apply before the prompt.
///
/// `requested` is the profile default or the `--model` override. `Ok(None)`
/// means "leave the agent's current model alone". A requested value that the
/// agent did not announce is a validation error, so the prompt is never sent
/// with a model the agent cannot select.
pub fn resolve_requested(
    options: &[SessionConfigOption],
    requested: Option<&str>,
) -> Result<Option<String>, AppError> {
    let Some(requested) = requested.map(str::trim).filter(|value| !value.is_empty()) else {
        return Ok(None);
    };
    let Some(option) = model_option(options) else {
        return Err(AppError::Validation(format!(
            "the agent did not announce a model selector; remove model '{requested}'"
        )));
    };
    if !option.is_select() {
        return Err(AppError::Validation(format!(
            "the agent announced no selectable models; remove model '{requested}'"
        )));
    }
    let values = option.selectable_values();
    if values.iter().any(|value| value.value == requested) {
        Ok(Some(requested.to_string()))
    } else {
        let available = values
            .iter()
            .map(|value| value.value.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        Err(AppError::Validation(format!(
            "model '{requested}' is not available; the agent offers: {available}"
        )))
    }
}

/// The effective model after a successful selection, or the agent's current
/// one when no value was applied. Used to record the model in run history.
pub fn effective_model(options: &[SessionConfigOption]) -> Option<String> {
    model_option(options)
        .and_then(SessionConfigOption::current_text)
        .map(str::to_string)
}

/// Whether `value` is one of the model values the agent announced.
pub fn is_announced(options: &[SessionConfigOption], value: &str) -> bool {
    model_option(options).is_some_and(|option| option.value(value).is_some())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{ModelPicker, effective_model, is_announced, resolve_requested};
    use crate::acp::protocol::SessionConfigOption;

    fn options(value: serde_json::Value) -> Vec<SessionConfigOption> {
        serde_json::from_value(value).unwrap()
    }

    fn model_options() -> Vec<SessionConfigOption> {
        options(json!([{
            "id": "model",
            "name": "Model",
            "category": "model",
            "type": "select",
            "currentValue": "sonnet",
            "options": [
                { "value": "sonnet", "name": "Sonnet" },
                { "value": "opus", "name": "Opus", "description": "Most capable" }
            ]
        }]))
    }

    #[test]
    fn the_picker_starts_with_the_agent_default_and_lists_every_value() {
        let picker = ModelPicker::from_options(&model_options()).unwrap();
        assert_eq!(picker.config_id, "model");
        assert_eq!(picker.current.as_deref(), Some("sonnet"));
        assert_eq!(picker.choices.len(), 3);
        assert_eq!(picker.choices[0].value, None);
        assert_eq!(picker.choices[0].label, "Agent default (sonnet)");
        assert_eq!(picker.choices[1].value.as_deref(), Some("sonnet"));
        assert_eq!(picker.choices[2].value.as_deref(), Some("opus"));
        assert_eq!(picker.value_at(2), Some("opus"));
        assert_eq!(picker.value_at(0), None);
    }

    #[test]
    fn grouped_values_are_flattened_in_order() {
        let picker = ModelPicker::from_options(&options(json!([{
            "id": "model",
            "name": "Model",
            "category": "model",
            "type": "select",
            "currentValue": "fast",
            "options": [
                { "group": "speed", "name": "Speed", "options": [
                    { "value": "fast", "name": "Fast" }
                ]},
                { "group": "power", "name": "Power", "options": [
                    { "value": "strong", "name": "Strong" }
                ]}
            ]
        }])))
        .unwrap();
        let values: Vec<_> = picker
            .choices
            .iter()
            .filter_map(|choice| choice.value.as_deref())
            .collect();
        assert_eq!(values, ["fast", "strong"]);
    }

    #[test]
    fn a_missing_or_empty_selector_has_no_picker() {
        assert!(ModelPicker::from_options(&[]).is_none());
        assert!(
            ModelPicker::from_options(&options(json!([{
                "id": "mode",
                "name": "Mode",
                "category": "mode",
                "type": "select",
                "currentValue": "ask",
                "options": [{ "value": "ask", "name": "Ask" }]
            }])))
            .is_none()
        );
        assert!(
            ModelPicker::from_options(&options(json!([{
                "id": "model",
                "name": "Model",
                "category": "model",
                "type": "select",
                "currentValue": "only",
                "options": [{ "value": "only", "name": "Only" }]
            }])))
            .is_none()
        );
    }

    #[test]
    fn an_older_agent_without_a_category_is_still_recognized_by_id() {
        let picker = ModelPicker::from_options(&options(json!([{
            "id": "model",
            "name": "Model selector",
            "type": "select",
            "currentValue": "a",
            "options": [
                { "value": "a", "name": "A" },
                { "value": "b", "name": "B" }
            ]
        }])));
        assert!(picker.is_some());
    }

    #[test]
    fn requested_values_are_validated_before_any_request() {
        let options = model_options();
        assert_eq!(
            resolve_requested(&options, Some("opus")).unwrap(),
            Some("opus".to_string())
        );
        assert_eq!(resolve_requested(&options, Some("  ")).unwrap(), None);
        assert_eq!(resolve_requested(&options, None).unwrap(), None);
        let missing = resolve_requested(&options, Some("gpt")).unwrap_err();
        assert!(
            missing.user_message().contains("not available")
                && missing.user_message().contains("sonnet, opus"),
            "{missing:?}"
        );
        let no_selector = resolve_requested(&[], Some("opus")).unwrap_err();
        assert!(no_selector.user_message().contains("did not announce"));
        assert!(is_announced(&options, "opus"));
        assert!(!is_announced(&options, "gpt"));
        assert_eq!(effective_model(&options).as_deref(), Some("sonnet"));
    }
}
