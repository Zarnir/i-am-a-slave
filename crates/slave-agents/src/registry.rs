//! Two-tier agent registry: project overrides shadow user-scoped agents.
//!
//! For M3 there is no baked-in fallback (that comes in M8). `load()` returns
//! an error if neither directory yields any agents.
//!
//! ```text
//! <project_dir>/<name>.md     // shadows
//! <user_dir>/<name>.md
//!
//! <project_dir>/schemas/<name>.json   // shadows
//! <user_dir>/schemas/<name>.json
//! ```

use crate::error::AgentsError;
use crate::frontmatter;
use crate::schema::{self, CompiledSchema};
use rust_decimal::Decimal;
use serde::Deserialize;
use serde_json::Value;
use std::collections::HashMap;
use std::fs;
use std::path::Path;

fn default_retries() -> u8 { 2 }
fn default_timeout() -> u64 { 600 }

/// Strongly-typed view of the TOML frontmatter atop each agent `.md` file.
#[derive(Clone, Debug, Deserialize)]
pub struct AgentFrontmatter {
    pub name: String,
    pub description: String,
    #[serde(default)]
    pub allowed_tools: Vec<String>,
    #[serde(default)]
    pub edit_allowlist: Vec<String>,
    #[serde(default)]
    pub input_schema: Option<String>,
    #[serde(default)]
    pub output_schema: Option<String>,
    #[serde(default = "default_retries")]
    pub max_retries: u8,
    #[serde(default = "default_timeout")]
    pub timeout_seconds: u64,
    #[serde(default)]
    pub soft_budget_usd: Option<Decimal>,
}

/// Parsed agent on disk: typed frontmatter + raw Jinja body.
#[derive(Clone, Debug)]
pub struct AgentDef {
    pub fm: AgentFrontmatter,
    /// Raw Jinja source — registered under the agent's `name` in the env.
    pub body_template: String,
}

/// A fully rendered prompt ready to ship to a `Runner`.
#[derive(Clone, Debug)]
pub struct RenderedPrompt {
    pub prompt: String,
    pub allowed_tools: Vec<String>,
    pub edit_allowlist: Vec<String>,
    pub max_retries: u8,
    pub timeout_seconds: u64,
    pub soft_budget_usd: Option<Decimal>,
}

pub struct AgentRegistry {
    agents: HashMap<String, AgentDef>,
    env: minijinja::Environment<'static>,
    schemas: HashMap<String, CompiledSchema>,
}

impl std::fmt::Debug for AgentRegistry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AgentRegistry")
            .field("agents", &self.agents.keys().collect::<Vec<_>>())
            .field("schemas", &self.schemas.keys().collect::<Vec<_>>())
            .finish()
    }
}

impl AgentRegistry {
    /// Discover and load all agents from `project_dir` (highest precedence) and
    /// `user_dir`. Schemas are loaded from `<dir>/schemas/*.json` with the same
    /// precedence rule.
    ///
    /// Errors if neither directory yields a single agent (M3 has no baked-in
    /// defaults — that is M8 work).
    pub fn load(project_dir: Option<&Path>, user_dir: Option<&Path>) -> Result<Self, AgentsError> {
        let mut agents: HashMap<String, AgentDef> = HashMap::new();
        let mut schemas: HashMap<String, CompiledSchema> = HashMap::new();

        // Lowest precedence first: user, then project (project overwrites).
        for dir in [user_dir, project_dir].iter().flatten() {
            if !dir.is_dir() {
                continue;
            }
            load_agents_from_dir(dir, &mut agents)?;
            load_schemas_from_dir(&dir.join("schemas"), &mut schemas)?;
        }

        if agents.is_empty() {
            return Err(AgentsError::PromptNotFound(
                "no agent prompts found in project or user directories".to_string(),
            ));
        }

        // Build the minijinja environment with each agent registered under its
        // canonical name. `add_template_owned` takes owned strings so the env
        // can be `'static`.
        let mut env = minijinja::Environment::new();
        for (name, def) in &agents {
            env.add_template_owned(name.clone(), def.body_template.clone())
                .map_err(|e| AgentsError::RenderError(format!(
                    "failed to register template `{name}`: {e}"
                )))?;
        }

        Ok(Self { agents, env, schemas })
    }

    /// Iterate over loaded agent definitions in arbitrary order.
    pub fn agents(&self) -> impl Iterator<Item = &AgentDef> {
        self.agents.values()
    }

    /// Look up a single agent by name.
    pub fn get(&self, name: &str) -> Option<&AgentDef> {
        self.agents.get(name)
    }

    /// Render `name`'s Jinja body against `ctx` and return the resulting
    /// `RenderedPrompt` (which also carries the agent's tool config so callers
    /// don't have to re-read the frontmatter).
    pub fn render(&self, name: &str, ctx: &Value) -> Result<RenderedPrompt, AgentsError> {
        let def = self
            .agents
            .get(name)
            .ok_or_else(|| AgentsError::PromptNotFound(name.to_string()))?;

        let tmpl = self
            .env
            .get_template(name)
            .map_err(|e| AgentsError::RenderError(format!("template `{name}`: {e}")))?;

        let prompt = tmpl
            .render(ctx)
            .map_err(|e| AgentsError::RenderError(format!("render `{name}`: {e}")))?;

        Ok(RenderedPrompt {
            prompt,
            allowed_tools: def.fm.allowed_tools.clone(),
            edit_allowlist: def.fm.edit_allowlist.clone(),
            max_retries: def.fm.max_retries,
            timeout_seconds: def.fm.timeout_seconds,
            soft_budget_usd: def.fm.soft_budget_usd,
        })
    }

    /// Validate an agent's JSON output against its declared `output_schema`.
    /// If the agent has no `output_schema` field, this is a no-op success.
    /// If the agent declares one but the registry couldn't find it on disk,
    /// returns `SchemaCompile`.
    pub fn validate_output(&self, agent_name: &str, output: &Value) -> Result<(), AgentsError> {
        let def = self
            .agents
            .get(agent_name)
            .ok_or_else(|| AgentsError::PromptNotFound(agent_name.to_string()))?;

        let Some(schema_name) = def.fm.output_schema.as_deref() else {
            return Ok(());
        };

        let schema = self.schemas.get(schema_name).ok_or_else(|| {
            AgentsError::SchemaCompile(format!(
                "agent `{agent_name}` references missing schema `{schema_name}`"
            ))
        })?;

        schema::validate(schema, output)
    }
}

fn load_agents_from_dir(
    dir: &Path,
    out: &mut HashMap<String, AgentDef>,
) -> Result<(), AgentsError> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        if path.extension().and_then(|e| e.to_str()) != Some("md") {
            continue;
        }
        let raw = fs::read_to_string(&path)?;
        let (fm_value, body) = frontmatter::split(&raw)?;
        let fm: AgentFrontmatter = fm_value.try_into().map_err(AgentsError::TomlParse)?;

        // The frontmatter's `name` field is authoritative; the filename is
        // informational. Insert/overwrite — caller controls precedence by
        // iteration order.
        let name = fm.name.clone();
        let def = AgentDef { fm, body_template: body };
        out.insert(name, def);
    }
    Ok(())
}

fn load_schemas_from_dir(
    dir: &Path,
    out: &mut HashMap<String, CompiledSchema>,
) -> Result<(), AgentsError> {
    if !dir.is_dir() {
        return Ok(());
    }
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let raw = fs::read_to_string(&path)?;
        let parsed: Value = serde_json::from_str(&raw).map_err(|e| {
            AgentsError::SchemaCompile(format!(
                "could not parse `{}` as JSON: {e}",
                path.display()
            ))
        })?;
        let compiled = schema::compile(&parsed)?;
        // Schema keyed by filename (e.g. `spec.json`) — matches the
        // `output_schema` / `input_schema` field convention.
        let key = path
            .file_name()
            .and_then(|s| s.to_str())
            .ok_or_else(|| AgentsError::SchemaCompile("bad filename".to_string()))?
            .to_string();
        out.insert(key, compiled);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::io::Write;
    use std::path::PathBuf;
    use tempfile::TempDir;

    fn write_file(dir: &Path, name: &str, contents: &str) -> PathBuf {
        let p = dir.join(name);
        if let Some(parent) = p.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        let mut f = fs::File::create(&p).unwrap();
        f.write_all(contents.as_bytes()).unwrap();
        p
    }

    fn fake_agent(name: &str, output_schema: Option<&str>) -> String {
        let extra = output_schema
            .map(|s| format!("output_schema = \"{s}\"\n"))
            .unwrap_or_default();
        format!(
            "---\nname = \"{name}\"\ndescription = \"fake {name} agent\"\nallowed_tools = [\"Read\",\"Write\"]\nedit_allowlist = [\"src/**\"]\nmax_retries = 1\ntimeout_seconds = 60\nsoft_budget_usd = \"0.10\"\n{extra}---\nHello from {{{{ name }}}}; story = {{{{ story.title }}}}\n"
        )
    }

    #[test]
    fn loads_three_agents_and_renders() {
        let dir = TempDir::new().unwrap();
        write_file(dir.path(), "architect.md", &fake_agent("architect", None));
        write_file(dir.path(), "sprint-planner.md", &fake_agent("sprint-planner", None));
        write_file(dir.path(), "make.md", &fake_agent("make", None));

        let reg = AgentRegistry::load(None, Some(dir.path())).expect("load");
        assert_eq!(reg.agents().count(), 3);
        assert!(reg.get("architect").is_some());
        assert!(reg.get("sprint-planner").is_some());
        assert!(reg.get("make").is_some());

        let ctx = json!({ "name": "architect", "story": { "title": "Login flow" } });
        let rendered = reg.render("architect", &ctx).expect("render");
        assert!(rendered.prompt.contains("Hello from architect"));
        assert!(rendered.prompt.contains("Login flow"));
        assert_eq!(rendered.allowed_tools, vec!["Read", "Write"]);
        assert_eq!(rendered.edit_allowlist, vec!["src/**"]);
        assert_eq!(rendered.max_retries, 1);
        assert_eq!(rendered.timeout_seconds, 60);
    }

    #[test]
    fn project_dir_shadows_user_dir() {
        let user = TempDir::new().unwrap();
        let project = TempDir::new().unwrap();
        write_file(
            user.path(),
            "make.md",
            "---\nname = \"make\"\ndescription = \"USER\"\n---\nUSER BODY\n",
        );
        write_file(
            project.path(),
            "make.md",
            "---\nname = \"make\"\ndescription = \"PROJECT\"\n---\nPROJECT BODY\n",
        );

        let reg = AgentRegistry::load(Some(project.path()), Some(user.path())).expect("load");
        let def = reg.get("make").expect("make");
        assert_eq!(def.fm.description, "PROJECT");
        let rendered = reg.render("make", &json!({})).expect("render");
        assert!(rendered.prompt.contains("PROJECT BODY"));
        assert!(!rendered.prompt.contains("USER BODY"));
    }

    #[test]
    fn user_only_still_loads() {
        let user = TempDir::new().unwrap();
        write_file(user.path(), "architect.md", &fake_agent("architect", None));
        let reg = AgentRegistry::load(None, Some(user.path())).expect("load");
        assert!(reg.get("architect").is_some());
    }

    #[test]
    fn empty_dirs_errors() {
        let dir = TempDir::new().unwrap();
        let err = AgentRegistry::load(Some(dir.path()), None).unwrap_err();
        assert!(matches!(err, AgentsError::PromptNotFound(_)), "got {err:?}");
    }

    #[test]
    fn missing_agent_render_errors() {
        let dir = TempDir::new().unwrap();
        write_file(dir.path(), "architect.md", &fake_agent("architect", None));
        let reg = AgentRegistry::load(None, Some(dir.path())).unwrap();
        let err = reg.render("nonexistent", &json!({})).unwrap_err();
        assert!(matches!(err, AgentsError::PromptNotFound(_)), "got {err:?}");
    }

    #[test]
    fn validate_output_succeeds_with_matching_schema() {
        let dir = TempDir::new().unwrap();
        write_file(dir.path(), "architect.md", &fake_agent("architect", Some("brief.json")));
        let schema_doc = json!({
            "type": "object",
            "required": ["summary"],
            "properties": { "summary": {"type": "string"} }
        });
        write_file(dir.path(), "schemas/brief.json", &schema_doc.to_string());

        let reg = AgentRegistry::load(None, Some(dir.path())).unwrap();
        reg.validate_output("architect", &json!({"summary": "ok"})).expect("valid");
        let err = reg.validate_output("architect", &json!({})).unwrap_err();
        assert!(matches!(err, AgentsError::SchemaInvalid(_)));
    }

    #[test]
    fn validate_output_noop_when_no_schema_declared() {
        let dir = TempDir::new().unwrap();
        write_file(dir.path(), "architect.md", &fake_agent("architect", None));
        let reg = AgentRegistry::load(None, Some(dir.path())).unwrap();
        reg.validate_output("architect", &json!({"anything": true})).expect("noop");
    }

    #[test]
    fn validate_output_errors_when_schema_missing_on_disk() {
        let dir = TempDir::new().unwrap();
        write_file(
            dir.path(),
            "architect.md",
            &fake_agent("architect", Some("nope.json")),
        );
        let reg = AgentRegistry::load(None, Some(dir.path())).unwrap();
        let err = reg.validate_output("architect", &json!({})).unwrap_err();
        assert!(matches!(err, AgentsError::SchemaCompile(_)));
    }

    /// Load the real assets/agents directory and ensure all three real prompts
    /// parse + render successfully.
    #[test]
    fn loads_real_assets_agents() {
        let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
        let assets = manifest_dir
            .join("..")
            .join("..")
            .join("assets")
            .join("agents");
        if !assets.is_dir() {
            eprintln!("skipping: {} not present", assets.display());
            return;
        }
        let reg = AgentRegistry::load(None, Some(&assets)).expect("load real assets");
        assert!(reg.get("architect").is_some());
        assert!(reg.get("sprint-planner").is_some());
        assert!(reg.get("make").is_some());

        let ctx = json!({
            "idea": "build a URL shortener",
            "mode": "greenfield",
            "architecture": "axum + sqlite",
            "stack": "rust",
            "story": {
                "id": "S-001",
                "epic": "E-1",
                "title": "create POST /shorten endpoint",
                "acceptance": ["accepts a URL", "returns short code"],
                "files_to_touch": ["src/api/**"],
                "depends_on": []
            },
            "feedback": null
        });
        for name in ["architect", "sprint-planner", "make"] {
            let r = reg.render(name, &ctx).expect(name);
            assert!(!r.prompt.trim().is_empty(), "{name} produced empty prompt");
        }
    }
}
