//! Polyglot independent test/build/lint runner. Never trusts agent claims — runs the
//! real toolchain (cargo, npm, pytest, go, gradle, etc.) and reports its own verdict
//! from observed exit codes and captured output.
//!
//! M5 ships the **Cargo preset** only. Additional presets (npm/pnpm/yarn, poetry/pip,
//! go, gradle/maven, bundler, composer) land in M15 via the [`presets::Preset`] trait
//! so they slot into the existing dispatch in [`presets::for_stack`].

pub mod detect;
pub mod error;
pub mod presets;
pub mod run;

pub use detect::{detect, BuildSystem, Language, StackProfile};
pub use error::VerifyError;
pub use presets::Preset;
pub use run::{run_command, VerifyVerdict};
