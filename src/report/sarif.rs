//! SARIF 2.1.0 output.

use crate::finding::Finding;
use crate::rules::{self, RULES};
use serde_json::{Value, json};

pub const SARIF_SCHEMA: &str = "https://json.schemastore.org/sarif-2.1.0.json";

fn help_uri(id: &str) -> String {
    format!("{}/blob/main/docs/rules/{id}.md", crate::PROJECT_URL)
}

/// Build the SARIF log as a JSON value.
pub fn to_value(findings: &[Finding]) -> Value {
    let rules: Vec<Value> = RULES
        .iter()
        .map(|r| {
            json!({
                "id": r.id,
                "name": r.name,
                "shortDescription": { "text": r.short },
                "fullDescription": { "text": r.full },
                "help": {
                    "text": format!("{} See {} for examples and fixes.", r.full, help_uri(r.id)),
                    "markdown": r.doc,
                },
                "helpUri": help_uri(r.id),
                "defaultConfiguration": { "level": r.level.as_str() },
                "properties": {
                    "tags": r.tags,
                    "precision": "high",
                    "security-severity": r.security_severity,
                },
            })
        })
        .collect();

    let results: Vec<Value> = findings
        .iter()
        .map(|f| {
            let mut region = json!({ "startLine": f.line.max(1) });
            if !f.snippet.is_empty() {
                region["snippet"] = json!({ "text": f.snippet });
            }
            json!({
                "ruleId": f.rule_id,
                "ruleIndex": rules::index_of(f.rule_id).unwrap_or(0),
                "level": f.severity.as_str(),
                "message": { "text": f.message },
                "locations": [{
                    "physicalLocation": {
                        "artifactLocation": { "uri": f.path, "uriBaseId": "%SRCROOT%" },
                        "region": region,
                    }
                }],
                "partialFingerprints": { "agentguardFingerprint/v1": f.fingerprint },
            })
        })
        .collect();

    json!({
        "$schema": SARIF_SCHEMA,
        "version": "2.1.0",
        "runs": [{
            "tool": {
                "driver": {
                    "name": "agentguard",
                    "version": crate::VERSION,
                    "semanticVersion": crate::VERSION,
                    "informationUri": crate::PROJECT_URL,
                    "rules": rules,
                }
            },
            "columnKind": "unicodeCodePoints",
            "results": results,
        }]
    })
}

pub fn render(findings: &[Finding]) -> String {
    serde_json::to_string_pretty(&to_value(findings)).expect("serializable") + "\n"
}
