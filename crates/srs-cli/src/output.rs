use crate::commands::OutputFormat;
use serde::{Deserialize, Serialize};
use serde_json::json;
use srs_repository::error::{ErrorReport, RepositoryError};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Structured output DTO that can be rendered to different formats
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OutputDTO {
    pub ok: bool,
    pub command: String,
    pub version: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub payload: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub diagnostics: Option<Vec<String>>,
    /// Structured errors aligned 1:1 with `diagnostics` on `ok:false` (ADR-053).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub errors: Option<Vec<ErrorReport>>,
}

impl OutputDTO {
    /// Create a successful output DTO
    pub fn ok(command: &str, payload: serde_json::Value) -> Self {
        Self {
            ok: true,
            command: command.to_string(),
            version: VERSION.to_string(),
            payload: Some(payload),
            diagnostics: None,
            errors: None,
        }
    }

    /// Create an error output DTO; every string is an `unclassified` error.
    pub fn err(command: &str, diagnostics: Vec<String>) -> Self {
        let reports = diagnostics.iter().map(ErrorReport::unclassified).collect();
        Self::from_parts(command, diagnostics, reports)
    }

    /// Create an error output DTO from structured reports (diagnostics = messages).
    pub fn from_reports(command: &str, reports: Vec<ErrorReport>) -> Self {
        let diagnostics = reports.iter().map(|r| r.message.clone()).collect();
        Self::from_parts(command, diagnostics, reports)
    }

    fn from_parts(command: &str, diagnostics: Vec<String>, errors: Vec<ErrorReport>) -> Self {
        Self {
            ok: false,
            command: command.to_string(),
            version: VERSION.to_string(),
            payload: None,
            diagnostics: Some(diagnostics),
            errors: Some(errors),
        }
    }

    /// Render the output to a string in the specified format
    pub fn render(self, format: OutputFormat, pretty: bool) -> String {
        match format {
            OutputFormat::Json => self.render_json(pretty),
            OutputFormat::Yaml => self.render_yaml(),
            OutputFormat::Text => self.render_text(),
        }
    }

    /// Render as JSON
    fn render_json(&self, pretty: bool) -> String {
        let value = serde_json::to_value(self).unwrap_or(json!(null));
        if pretty {
            serde_json::to_string_pretty(&value).unwrap_or_else(|_| value.to_string())
        } else {
            value.to_string()
        }
    }

    /// Render as YAML
    fn render_yaml(&self) -> String {
        let value = serde_json::to_value(self).unwrap_or(serde_json::json!(null));
        serde_yaml::to_string(&value).unwrap_or_else(|e| format!("yaml serialization error: {}", e))
    }

    /// Render as text (planned - currently returns diagnostic)
    fn render_text(&self) -> String {
        // `repo navigation` has a text form: the indented outline (srs-rust#1490).
        if self.ok && self.command == "repo navigation" {
            if let Some(p) = &self.payload {
                if let Some(text) = p
                    .get("outline")
                    .and_then(|o| o.get("text"))
                    .and_then(|t| t.as_str())
                {
                    let mut out = text.to_string();
                    if let Some(cov) = p.get("coverageText").and_then(|t| t.as_str()) {
                        out.push('\n');
                        out.push_str(cov);
                    }
                    return out;
                }
            }
        }
        // Text format is planned but not yet implemented
        // Return a diagnostic message in the error envelope format
        let diag = if self.ok {
            format!(
                "Text format is planned but not yet implemented for command: {}\nPayload: {}",
                self.command,
                self.payload
                    .as_ref()
                    .map(|p| p.to_string())
                    .unwrap_or_default()
            )
        } else {
            format!(
                "Text format is planned but not yet implemented for command: {}\nErrors: {}",
                self.command,
                self.diagnostics
                    .as_ref()
                    .map(|d| d.join(", "))
                    .unwrap_or_default()
            )
        };
        diag
    }

    /// Error DTO from an anyhow chain: a `RepositoryError` anywhere in the chain
    /// supplies the code/details; the message keeps the whole chain (`{e:#}`).
    pub fn from_anyhow(command: &str, e: &anyhow::Error) -> Self {
        let message = format!("{e:#}");
        match RepositoryError::find_in(e) {
            Some(re) => Self::from_reports(
                command,
                vec![ErrorReport {
                    message,
                    ..re.report()
                }],
            ),
            // A stdin parse failure (input.rs keeps the serde error as the source).
            None if e.chain().any(|c| c.is::<serde_json::Error>()) => Self::from_reports(
                command,
                vec![ErrorReport {
                    code: "invalid-input".into(),
                    message,
                    details: None,
                }],
            ),
            None => Self::err(command, vec![message]),
        }
    }
}

/// Serialize a typed payload struct and return a compact JSON ok response.
/// This is the preferred function for command handlers; use `ok` only for
/// cases where a `serde_json::Value` is already constructed.
pub fn serialize<T: serde::Serialize>(command: &str, payload: T) -> anyhow::Result<String> {
    let value = serde_json::to_value(payload)
        .map_err(|e| anyhow::anyhow!("Failed to serialize payload for '{}': {}", command, e))?;
    Ok(ok(command, value))
}

/// Serialize a typed payload alongside non-fatal diagnostics. The envelope
/// stays `ok: true` — the command ran; the diagnostics say what the result does
/// not cover (ADR-011: exit code means "ran", not "clean").
pub fn serialize_with_diagnostics<T: serde::Serialize>(
    command: &str,
    payload: T,
    diagnostics: Vec<String>,
) -> anyhow::Result<String> {
    let value = serde_json::to_value(payload)
        .map_err(|e| anyhow::anyhow!("Failed to serialize payload for '{}': {}", command, e))?;
    let dto = OutputDTO {
        ok: true,
        command: command.to_string(),
        version: VERSION.to_string(),
        payload: Some(value),
        diagnostics: if diagnostics.is_empty() {
            None
        } else {
            Some(diagnostics)
        },
        errors: None,
    };
    Ok(dto.render(OutputFormat::Json, false))
}

/// Legacy convenience function for JSON ok output (always compact)
pub fn ok(command: &str, payload: serde_json::Value) -> String {
    OutputDTO::ok(command, payload).render(OutputFormat::Json, false)
}

/// Legacy convenience function for JSON error output (always compact)
pub fn err(command: &str, diagnostics: Vec<String>) -> String {
    OutputDTO::err(command, diagnostics).render(OutputFormat::Json, false)
}

/// Emit an `ok: false` envelope carrying the structured report of a `RepositoryError`.
pub fn repo_err(command: &str, e: &RepositoryError) -> String {
    OutputDTO::from_reports(command, vec![e.report()]).render(OutputFormat::Json, false)
}

/// `repo_err` for handlers whose error is an `anyhow::Error` (e.g. from `with_store`).
pub fn any_err(command: &str, e: &anyhow::Error) -> String {
    OutputDTO::from_anyhow(command, e).render(OutputFormat::Json, false)
}

/// Emit an `ok: false` envelope with a typed payload (for structured error responses).
/// Returns compact JSON; `main.rs` re-renders with `--format`/`--pretty` like all other handlers.
/// Returns `String` (infallible) to match the `output::err` convention; callers use `Ok(...)`.
pub fn err_with_payload<T: serde::Serialize>(mut dto: OutputDTO, payload: T) -> String {
    dto.payload = Some(serde_json::to_value(payload).unwrap_or(serde_json::json!(null)));
    dto.render(OutputFormat::Json, false)
}
