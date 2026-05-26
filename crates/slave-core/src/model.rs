use serde::{Deserialize, Serialize};

pub type Timestamp = jiff::Timestamp;

/// Stable identifier for a story (`S-001`, `S-002`, ...). Stored as String for spec-friendliness.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct StoryId(pub String);

impl StoryId {
    pub fn new(s: impl Into<String>) -> Self { Self(s.into()) }
    pub fn as_str(&self) -> &str { &self.0 }
}

impl std::fmt::Display for StoryId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.write_str(&self.0) }
}

impl From<&str> for StoryId {
    fn from(s: &str) -> Self { Self(s.to_string()) }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct EpicId(pub String);

impl EpicId {
    pub fn new(s: impl Into<String>) -> Self { Self(s.into()) }
    pub fn as_str(&self) -> &str { &self.0 }
}

impl std::fmt::Display for EpicId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.write_str(&self.0) }
}

impl From<&str> for EpicId {
    fn from(s: &str) -> Self { Self(s.to_string()) }
}

/// A unit of deliverable work owned by one agent pipeline.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Story {
    pub id: StoryId,
    pub epic: EpicId,
    pub title: String,
    pub acceptance: Vec<String>,
    /// Glob patterns naming files this story is allowed to create/modify. Enforced by `@guard`.
    pub files_to_touch: Vec<String>,
    #[serde(default)]
    pub depends_on: Vec<StoryId>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Sprint {
    pub idx: u32,
    pub goal: String,
    pub story_ids: Vec<StoryId>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Epic {
    pub id: EpicId,
    pub title: String,
    pub description: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Spec {
    pub project_name: String,
    pub epics: Vec<Epic>,
    pub stories: Vec<Story>,
    pub sprints: Vec<Sprint>,
}

impl Spec {
    pub fn story(&self, id: &StoryId) -> Option<&Story> {
        self.stories.iter().find(|s| &s.id == id)
    }
    pub fn sprint(&self, idx: u32) -> Option<&Sprint> {
        self.sprints.iter().find(|s| s.idx == idx)
    }
    pub fn epic(&self, id: &EpicId) -> Option<&Epic> {
        self.epics.iter().find(|e| &e.id == id)
    }

    /// blake3 hex digest of the canonicalised JSON spec. Used to detect spec drift mid-run.
    pub fn hash(&self) -> Result<String, serde_json::Error> {
        let bytes = serde_json::to_vec(self)?;
        Ok(blake3::hash(&bytes).to_hex().to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mini_spec() -> Spec {
        Spec {
            project_name: "demo".into(),
            epics: vec![Epic { id: "E-1".into(), title: "Auth".into(), description: "".into() }],
            stories: vec![
                Story {
                    id: "S-1".into(),
                    epic: "E-1".into(),
                    title: "login".into(),
                    acceptance: vec!["users can log in".into()],
                    files_to_touch: vec!["src/auth/**".into()],
                    depends_on: vec![],
                },
                Story {
                    id: "S-2".into(),
                    epic: "E-1".into(),
                    title: "logout".into(),
                    acceptance: vec!["users can log out".into()],
                    files_to_touch: vec!["src/auth/logout.rs".into()],
                    depends_on: vec!["S-1".into()],
                },
            ],
            sprints: vec![Sprint { idx: 0, goal: "auth".into(), story_ids: vec!["S-1".into(), "S-2".into()] }],
        }
    }

    #[test]
    fn lookup_works() {
        let spec = mini_spec();
        assert_eq!(spec.story(&"S-1".into()).unwrap().title, "login");
        assert_eq!(spec.sprint(0).unwrap().story_ids.len(), 2);
        assert_eq!(spec.epic(&"E-1".into()).unwrap().title, "Auth");
    }

    #[test]
    fn hash_is_deterministic_and_changes_on_mutation() {
        let spec = mini_spec();
        let h1 = spec.hash().unwrap();
        let h2 = spec.hash().unwrap();
        assert_eq!(h1, h2);
        let mut spec2 = spec.clone();
        spec2.stories[0].title = "different".into();
        assert_ne!(h1, spec2.hash().unwrap());
    }

    #[test]
    fn json_round_trip() {
        let spec = mini_spec();
        let json = serde_json::to_string(&spec).unwrap();
        let back: Spec = serde_json::from_str(&json).unwrap();
        assert_eq!(spec, back);
    }
}
