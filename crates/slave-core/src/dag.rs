use globset::{Glob, GlobSet, GlobSetBuilder};
use std::collections::{HashMap, HashSet, VecDeque};

use crate::error::CoreError;
use crate::model::{Spec, Sprint, Story, StoryId};

/// Dependency + file-conflict DAG used by the parallel story scheduler.
///
/// Two stories may run concurrently iff:
///   1. all of one's `depends_on` predecessors are complete, and
///   2. their `files_to_touch` globs do not intersect with any active peer's patterns.
///
/// Conflict detection is approximate: each story's glob set is tested against every other
/// story's literal patterns in both directions. Pure glob-vs-glob set-intersection is
/// undecidable in general; treating one side's pattern as a literal path is conservative
/// and catches the common case (`"src/auth/*.rs"` overlaps with `"src/auth/jwt.rs"`).
#[derive(Clone, Debug)]
pub struct StoryDag {
    nodes: HashMap<StoryId, Story>,
    /// story -> set of predecessor story IDs from the same sprint
    dependencies: HashMap<StoryId, HashSet<StoryId>>,
    file_globs: HashMap<StoryId, GlobSet>,
    completed: HashSet<StoryId>,
}

impl StoryDag {
    pub fn from_sprint(spec: &Spec, sprint: &Sprint) -> Result<Self, CoreError> {
        let mut nodes = HashMap::new();
        let mut dependencies = HashMap::new();
        let mut file_globs = HashMap::new();

        let sprint_set: HashSet<&StoryId> = sprint.story_ids.iter().collect();

        for sid in &sprint.story_ids {
            let story = spec
                .story(sid)
                .ok_or_else(|| CoreError::StoryNotFound(sid.to_string()))?
                .clone();

            let mut gb = GlobSetBuilder::new();
            for pattern in &story.files_to_touch {
                gb.add(Glob::new(pattern)?);
            }
            file_globs.insert(sid.clone(), gb.build()?);

            let in_sprint_deps: HashSet<StoryId> = story
                .depends_on
                .iter()
                .filter(|d| sprint_set.contains(d))
                .cloned()
                .collect();
            dependencies.insert(sid.clone(), in_sprint_deps);

            nodes.insert(sid.clone(), story);
        }

        let dag = Self { nodes, dependencies, file_globs, completed: HashSet::new() };
        dag.check_no_cycles()?;
        Ok(dag)
    }

    fn check_no_cycles(&self) -> Result<(), CoreError> {
        let mut remaining: HashMap<StoryId, HashSet<StoryId>> = self.dependencies.clone();
        let mut queue: VecDeque<StoryId> = remaining
            .iter()
            .filter(|(_k, deps)| deps.is_empty())
            .map(|(k, _deps)| k.clone())
            .collect();
        let mut processed = 0usize;

        while let Some(node) = queue.pop_front() {
            processed += 1;
            remaining.remove(&node);
            for (other, deps) in remaining.iter_mut() {
                if deps.remove(&node) && deps.is_empty() {
                    queue.push_back(other.clone());
                }
            }
        }

        if processed != self.nodes.len() {
            let unresolved: Vec<String> = remaining.keys().map(|k| k.to_string()).collect();
            return Err(CoreError::DagCycle(unresolved.join(", ")));
        }
        Ok(())
    }

    /// Returns story IDs that may be admitted right now: deps complete and no file conflict
    /// against the currently-active set. Sorted by ID for deterministic scheduling.
    pub fn ready(&self, active: &[StoryId]) -> Vec<StoryId> {
        let active_set: HashSet<&StoryId> = active.iter().collect();
        let mut out: Vec<StoryId> = self
            .nodes
            .keys()
            .filter(|id| {
                !self.completed.contains(*id)
                    && !active_set.contains(*id)
                    && self
                        .dependencies
                        .get(*id)
                        .map(|d| d.iter().all(|p| self.completed.contains(p)))
                        .unwrap_or(true)
                    && !self.would_conflict(id, active)
            })
            .cloned()
            .collect();
        out.sort_by(|a, b| a.as_str().cmp(b.as_str()));
        out
    }

    pub fn would_conflict(&self, candidate: &StoryId, active: &[StoryId]) -> bool {
        let Some(cand_globs) = self.file_globs.get(candidate) else { return false };
        let Some(cand_story) = self.nodes.get(candidate) else { return false };

        for active_id in active {
            if active_id == candidate { continue; }
            let Some(active_story) = self.nodes.get(active_id) else { continue };
            let Some(active_globs) = self.file_globs.get(active_id) else { continue };

            for active_pattern in &active_story.files_to_touch {
                if cand_globs.is_match(active_pattern) {
                    return true;
                }
            }
            for cand_pattern in &cand_story.files_to_touch {
                if active_globs.is_match(cand_pattern) {
                    return true;
                }
            }
        }
        false
    }

    pub fn mark_done(&mut self, id: &StoryId) {
        self.completed.insert(id.clone());
    }

    pub fn is_finished(&self) -> bool {
        self.completed.len() == self.nodes.len()
    }

    pub fn total_count(&self) -> usize { self.nodes.len() }
    pub fn completed_count(&self) -> usize { self.completed.len() }
    pub fn remaining_count(&self) -> usize { self.nodes.len() - self.completed.len() }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Epic, Spec};

    fn spec_with(stories: Vec<Story>) -> Spec {
        let story_ids: Vec<StoryId> = stories.iter().map(|s| s.id.clone()).collect();
        Spec {
            project_name: "t".into(),
            epics: vec![Epic { id: "E-1".into(), title: "x".into(), description: "".into() }],
            stories,
            sprints: vec![Sprint { idx: 0, goal: "g".into(), story_ids }],
        }
    }

    fn story(id: &str, deps: &[&str], files: &[&str]) -> Story {
        Story {
            id: id.into(),
            epic: "E-1".into(),
            title: id.into(),
            acceptance: vec![],
            files_to_touch: files.iter().map(|s| s.to_string()).collect(),
            depends_on: deps.iter().map(|d| (*d).into()).collect(),
        }
    }

    #[test]
    fn independent_stories_are_all_ready() {
        let spec = spec_with(vec![
            story("S-1", &[], &["src/a.rs"]),
            story("S-2", &[], &["src/b.rs"]),
            story("S-3", &[], &["src/c.rs"]),
        ]);
        let dag = StoryDag::from_sprint(&spec, &spec.sprints[0]).unwrap();
        let ready = dag.ready(&[]);
        assert_eq!(ready, vec!["S-1".into(), "S-2".into(), "S-3".into()]);
    }

    #[test]
    fn dependency_blocks_until_predecessor_done() {
        let spec = spec_with(vec![
            story("S-1", &[], &["src/a.rs"]),
            story("S-2", &["S-1"], &["src/b.rs"]),
        ]);
        let mut dag = StoryDag::from_sprint(&spec, &spec.sprints[0]).unwrap();
        assert_eq!(dag.ready(&[]), vec!["S-1".into()]);
        dag.mark_done(&"S-1".into());
        assert_eq!(dag.ready(&[]), vec!["S-2".into()]);
    }

    #[test]
    fn file_conflict_blocks_parallel_admission() {
        let spec = spec_with(vec![
            story("S-1", &[], &["src/auth/*.rs"]),
            story("S-2", &[], &["src/auth/jwt.rs"]),
            story("S-3", &[], &["src/billing/**"]),
        ]);
        let dag = StoryDag::from_sprint(&spec, &spec.sprints[0]).unwrap();
        let ready = dag.ready(&["S-1".into()]);
        assert!(ready.contains(&"S-3".into()), "billing should be eligible while auth runs");
        assert!(!ready.contains(&"S-2".into()), "jwt conflicts with auth/* glob");
    }

    #[test]
    fn cycle_detected() {
        let spec = spec_with(vec![
            story("S-1", &["S-2"], &["a.rs"]),
            story("S-2", &["S-1"], &["b.rs"]),
        ]);
        let err = StoryDag::from_sprint(&spec, &spec.sprints[0]).unwrap_err();
        assert!(matches!(err, CoreError::DagCycle(_)));
    }

    #[test]
    fn invalid_glob_surfaces_as_error() {
        let spec = spec_with(vec![story("S-1", &[], &["[unclosed"])]);
        let err = StoryDag::from_sprint(&spec, &spec.sprints[0]).unwrap_err();
        assert!(matches!(err, CoreError::InvalidGlob(_)));
    }

    #[test]
    fn counts_track_correctly() {
        let spec = spec_with(vec![
            story("S-1", &[], &["a.rs"]),
            story("S-2", &[], &["b.rs"]),
            story("S-3", &[], &["c.rs"]),
        ]);
        let mut dag = StoryDag::from_sprint(&spec, &spec.sprints[0]).unwrap();
        assert_eq!(dag.total_count(), 3);
        assert_eq!(dag.completed_count(), 0);
        dag.mark_done(&"S-1".into());
        dag.mark_done(&"S-2".into());
        assert_eq!(dag.completed_count(), 2);
        assert_eq!(dag.remaining_count(), 1);
        assert!(!dag.is_finished());
        dag.mark_done(&"S-3".into());
        assert!(dag.is_finished());
    }
}
