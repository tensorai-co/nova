//! The tools the model can use, the same ones as in Codex.
use serde::Deserialize;
use serde_json::{Value, json};
use tensorai::Tool;

use crate::{Approval, Config, SandboxMode};

/// The hidden command that makes a patch's changes, so that the sandbox limits them too.
pub const APPLY: &str = "__apply-patch";

#[derive(Debug, Deserialize)]
pub struct Shell {
    pub command: String,
    pub timeout_ms: Option<u64>,
    pub sandbox_permissions: Option<String>,
    pub justification: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct ApplyPatch {
    pub input: String,
}

const PATCH: &str = r#"Changes files. `input` is a patch in this format:

*** Begin Patch
*** Add File: path/new.txt
+Every line of a new file starts with a plus
*** Update File: path/existing.py
@@ def greet():
 a line that stays starts with a space
-an old line starts with a minus
+a new line starts with a plus
*** Delete File: path/old.txt
*** End Patch

- Show about 3 lines that stay above and below each change, copied exactly from the file.
- `@@` starts each separate place in a file. After it, you can name the function or class the change is in.
- To rename a file, put `*** Move to: new/path` right after its Update line.
- Paths start from the working folder. One patch can change several files."#;

pub fn tools(config: &Config) -> Vec<Tool> {
    let mut shell = json!({
        "command": { "type": "string", "description": "The command, as you would type it in bash." },
        "timeout_ms": { "type": "integer", "description": "How long it may take, in milliseconds. The default is 120000, and the most is 1800000." }
    });
    if config.sandbox != SandboxMode::DangerFullAccess && config.approval == Approval::OnRequest {
        shell["sandbox_permissions"] = json!({ "type": "string", "enum": ["use_default", "require_escalated"], "description": "require_escalated asks the person to let this command run without the sandbox." });
        shell["justification"] = json!({ "type": "string", "description": "Only with require_escalated: a short question for the person, such as \"Install the project's packages?\"" });
    }
    let mut tools = vec![
        function("shell", "Runs a bash command and gives back its exit code and output.", shell, "command"),
        function("apply_patch", PATCH, json!({ "input": { "type": "string", "description": "The whole patch, from *** Begin Patch to *** End Patch." } }), "input"),
    ];
    if config.web_search {
        tools.push(Tool::web_search());
    }
    tools
}

// Not strict: that would make every option required.
fn function(name: &str, description: &str, properties: Value, required: &str) -> Tool {
    let parameters = json!({ "type": "object", "properties": properties, "required": [required], "additionalProperties": false });
    Tool::Function { name: name.into(), description: Some(description.into()), parameters, strict: false }
}
