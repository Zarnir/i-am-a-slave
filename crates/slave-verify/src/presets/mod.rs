//! Per-language verification presets.
//!
//! Each preset implements [`Preset`] and bundles the canonical
//! "build + test + lint" chain for one toolchain.
//!
//! As of M15.5 the routing covers: Rust (cargo), TypeScript (npm/pnpm/yarn),
//! Python (poetry/pip), Go, Kotlin (gradle), Java (maven), and Ruby (bundler).
//! PHP (composer) and `Multi` profiles still fall through to `None`.

use std::path::Path;
use std::time::Duration;

use async_trait::async_trait;

use crate::detect::{Language, StackProfile};
use crate::error::VerifyError;
use crate::run::VerifyVerdict;

pub mod cargo;
pub mod go;
pub mod gradle;
pub mod maven;
pub mod npm;
pub mod python;
pub mod ruby;

/// Toolchain-specific verifier. Implementations are stateless — pass any
/// configuration via constructor fields on the concrete type.
#[async_trait]
pub trait Preset: Send + Sync {
    /// Short stable identifier (e.g. `"cargo"`, `"pnpm"`).
    fn name(&self) -> &'static str;

    /// Run the full verification chain under `cwd`.
    async fn run(
        &self,
        cwd: &Path,
        timeout: Duration,
    ) -> Result<VerifyVerdict, VerifyError>;
}

/// Look up the preset that matches `profile.primary_language`.
pub fn for_stack(profile: &StackProfile) -> Option<Box<dyn Preset>> {
    match profile.primary_language {
        Language::Rust       => Some(Box::new(cargo::CargoPreset)),
        Language::TypeScript => Some(Box::new(npm::NpmPreset)),
        Language::Python     => Some(Box::new(python::PythonPreset)),
        Language::Go         => Some(Box::new(go::GoPreset)),
        Language::Kotlin     => Some(Box::new(gradle::GradlePreset)),
        Language::Java       => Some(Box::new(maven::MavenPreset)),
        Language::Ruby       => Some(Box::new(ruby::RubyPreset)),
        // PHP (composer) still pending; Multi/Unknown require disambiguation.
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::detect::BuildSystem;

    fn profile(lang: Language) -> StackProfile {
        StackProfile {
            primary_language: lang,
            build_systems: vec![BuildSystem::Cargo],
            has_git: false,
        }
    }

    #[test]
    fn for_stack_routes_rust_to_cargo() {
        let preset = for_stack(&profile(Language::Rust)).expect("rust should route");
        assert_eq!(preset.name(), "cargo");
    }

    #[test]
    fn for_stack_routes_typescript_to_npm() {
        let preset = for_stack(&profile(Language::TypeScript)).expect("ts should route");
        assert_eq!(preset.name(), "npm");
    }

    #[test]
    fn for_stack_routes_python() {
        let preset = for_stack(&profile(Language::Python)).expect("py should route");
        assert_eq!(preset.name(), "python");
    }

    #[test]
    fn for_stack_routes_go() {
        let preset = for_stack(&profile(Language::Go)).expect("go should route");
        assert_eq!(preset.name(), "go");
    }

    #[test]
    fn for_stack_routes_kotlin_to_gradle() {
        let preset = for_stack(&profile(Language::Kotlin)).expect("kotlin should route");
        assert_eq!(preset.name(), "gradle");
    }

    #[test]
    fn for_stack_routes_java_to_maven() {
        let preset = for_stack(&profile(Language::Java)).expect("java should route");
        assert_eq!(preset.name(), "maven");
    }

    #[test]
    fn for_stack_routes_ruby() {
        let preset = for_stack(&profile(Language::Ruby)).expect("ruby should route");
        assert_eq!(preset.name(), "ruby");
    }

    #[test]
    fn for_stack_returns_none_for_unknown() {
        assert!(for_stack(&profile(Language::Unknown)).is_none());
    }

    #[test]
    fn for_stack_returns_none_for_languages_without_presets() {
        for lang in [Language::Php, Language::Multi] {
            assert!(
                for_stack(&profile(lang.clone())).is_none(),
                "{lang:?} should not have a preset yet"
            );
        }
    }
}
