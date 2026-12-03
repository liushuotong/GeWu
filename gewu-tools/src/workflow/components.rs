//! The authoring catalog uses the same strict parameter types as execution.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AgentParameters {
    #[serde(default = "default_base")]
    pub base: String,
    pub prompt: String,
    #[serde(default)]
    pub instructions: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub effort: Option<String>,
    #[serde(default)]
    pub tools: Option<Vec<String>>,
    #[serde(default)]
    pub skills: Vec<String>,
    /// Frozen source bundles staged read-only under `inputs/sources`.
    #[serde(default)]
    pub sources: Vec<String>,
    #[serde(default)]
    pub environment: LocalEnvironment,
}
fn default_base() -> String {
    "build".into()
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum LocalEnvironment {
    #[default]
    Local,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ScriptParameters {
    pub interpreter: String,
    pub script: String,
    #[serde(default)]
    pub args: Vec<String>,
    /// Frozen source bundles staged read-only under `inputs/sources`.
    #[serde(default)]
    pub sources: Vec<String>,
}

#[derive(Debug, Serialize)]
pub struct ComponentDescription {
    pub id: &'static str,
    pub description: &'static str,
    pub parameters: Value,
}

pub fn catalog() -> Vec<ComponentDescription> {
    vec![
        ComponentDescription {
            id: "@basic_agent@1",
            description: "A local agent with explicit model, tools and frozen skills; declared outputs must pass delivery validation.",
            parameters: serde_json::to_value(schemars::schema_for!(AgentParameters))
                .expect("schema"),
        },
        ComponentDescription {
            id: "@evaluation@1",
            description: "Run a frozen local script with JSON stdin/stdout. Negative scores are valid results, not execution failures.",
            parameters: serde_json::to_value(schemars::schema_for!(ScriptParameters))
                .expect("schema"),
        },
    ]
}
