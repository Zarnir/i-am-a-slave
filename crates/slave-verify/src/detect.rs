//! Stack detection — scan a project root for marker files and report the primary
//! language and build systems.
//!
//! Detection is **pure file-presence**. We do not parse manifests, do not run any
//! subprocesses, and do not consult network resources. If multiple stacks coexist,
//! `primary_language` becomes [`Language::Multi`] and the orchestrator (or the
//! `.slave/verify.toml` override) decides how to handle it.

use std::path::Path;

use serde::{Deserialize, Serialize};

/// Recognized languages for verification routing.
///
/// M5 only acts on `Rust`; the remaining variants exist so detection results
/// remain stable when M15 adds more presets.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Language {
    Rust,
    TypeScript,
    Python,
    Go,
    Kotlin,
    Java,
    Ruby,
    Php,
    /// More than one primary language detected — orchestrator must disambiguate.
    Multi,
    /// No known marker files found.
    Unknown,
}

/// Recognized build systems. A single project may report several
/// (e.g. a Rust workspace that also ships a TS frontend).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum BuildSystem {
    Cargo,
    Npm,
    Pnpm,
    Yarn,
    Poetry,
    Pip,
    Go,
    Gradle,
    Maven,
    Bundler,
    Composer,
}

/// Snapshot of a project's verifiable surface.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct StackProfile {
    pub primary_language: Language,
    pub build_systems: Vec<BuildSystem>,
    pub has_git: bool,
}

/// Inspect `root` for marker files and return the detected [`StackProfile`].
///
/// Priority order for `primary_language` when exactly one stack is detected
/// follows the marker scan order below. If two or more *distinct* languages
/// are detected the result is [`Language::Multi`]; the underlying
/// `build_systems` list still reports every match so downstream code can
/// pick one explicitly.
pub fn detect(root: &Path) -> StackProfile {
    // (marker_file, language, build_system) — order = priority.
    let markers: &[(&str, Language, BuildSystem)] = &[
        ("Cargo.toml",        Language::Rust,       BuildSystem::Cargo),
        ("pnpm-lock.yaml",    Language::TypeScript, BuildSystem::Pnpm),
        ("package-lock.json", Language::TypeScript, BuildSystem::Npm),
        ("yarn.lock",         Language::TypeScript, BuildSystem::Yarn),
        // package.json without a lockfile still implies an npm-flavoured project.
        ("package.json",      Language::TypeScript, BuildSystem::Npm),
        ("pyproject.toml",    Language::Python,     BuildSystem::Poetry),
        ("requirements.txt",  Language::Python,     BuildSystem::Pip),
        ("go.mod",            Language::Go,         BuildSystem::Go),
        ("build.gradle.kts",  Language::Kotlin,     BuildSystem::Gradle),
        ("build.gradle",      Language::Kotlin,     BuildSystem::Gradle),
        ("pom.xml",           Language::Java,       BuildSystem::Maven),
        ("Gemfile",           Language::Ruby,       BuildSystem::Bundler),
        ("composer.json",     Language::Php,        BuildSystem::Composer),
    ];

    let mut languages: Vec<Language> = Vec::new();
    let mut build_systems: Vec<BuildSystem> = Vec::new();

    for (file, lang, bs) in markers {
        if root.join(file).exists() {
            if !languages.contains(lang) {
                languages.push(lang.clone());
            }
            if !build_systems.contains(bs) {
                build_systems.push(bs.clone());
            }
        }
    }

    let primary_language = match languages.as_slice() {
        []     => Language::Unknown,
        [only] => only.clone(),
        _      => Language::Multi,
    };

    let has_git = root.join(".git").exists();

    StackProfile {
        primary_language,
        build_systems,
        has_git,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::tempdir;

    fn touch(dir: &Path, name: &str) {
        fs::write(dir.join(name), b"").expect("touch");
    }

    #[test]
    fn empty_dir_is_unknown() {
        let td = tempdir().unwrap();
        let p = detect(td.path());
        assert_eq!(p.primary_language, Language::Unknown);
        assert!(p.build_systems.is_empty());
        assert!(!p.has_git);
    }

    #[test]
    fn cargo_only_is_rust() {
        let td = tempdir().unwrap();
        touch(td.path(), "Cargo.toml");
        let p = detect(td.path());
        assert_eq!(p.primary_language, Language::Rust);
        assert_eq!(p.build_systems, vec![BuildSystem::Cargo]);
    }

    #[test]
    fn cargo_plus_package_json_is_multi() {
        let td = tempdir().unwrap();
        touch(td.path(), "Cargo.toml");
        touch(td.path(), "package.json");
        let p = detect(td.path());
        assert_eq!(p.primary_language, Language::Multi);
        assert!(p.build_systems.contains(&BuildSystem::Cargo));
        assert!(p.build_systems.contains(&BuildSystem::Npm));
    }

    #[test]
    fn pnpm_lock_implies_pnpm_not_npm() {
        let td = tempdir().unwrap();
        touch(td.path(), "pnpm-lock.yaml");
        let p = detect(td.path());
        assert_eq!(p.primary_language, Language::TypeScript);
        assert_eq!(p.build_systems, vec![BuildSystem::Pnpm]);
    }

    #[test]
    fn detects_git_marker() {
        let td = tempdir().unwrap();
        fs::create_dir(td.path().join(".git")).unwrap();
        let p = detect(td.path());
        assert!(p.has_git);
    }
}
