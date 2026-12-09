//! What of a change is noise beside the code itself, for the review to hide on request: tests,
//! lockfiles and generated files, told by their paths.

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Noise {
    Tests,
    Lockfiles,
    Generated,
}

impl Noise {
    pub const ALL: [Noise; 3] = [Noise::Tests, Noise::Lockfiles, Noise::Generated];

    pub fn label(self) -> &'static str {
        match self {
            Noise::Tests => "Tests",
            Noise::Lockfiles => "Lockfiles",
            Noise::Generated => "Generated",
        }
    }
}

/// Folders that hold tests, test data or snapshots.
const TEST_DIRS: &[&str] = &[
    "test",
    "tests",
    "__tests__",
    "spec",
    "specs",
    "testdata",
    "test_data",
    "fixtures",
    "__snapshots__",
    "__mocks__",
];

/// The lockfiles of package managers.
const LOCKFILES: &[&str] = &[
    "cargo.lock",
    "package-lock.json",
    "npm-shrinkwrap.json",
    "yarn.lock",
    "pnpm-lock.yaml",
    "bun.lock",
    "bun.lockb",
    "go.sum",
    "go.work.sum",
    "poetry.lock",
    "pipfile.lock",
    "uv.lock",
    "pdm.lock",
    "gemfile.lock",
    "composer.lock",
    "flake.lock",
    "podfile.lock",
    "pubspec.lock",
    "mix.lock",
    "packages.lock.json",
    "gradle.lockfile",
];

/// Folders of generated or vendored files.
const GENERATED_DIRS: &[&str] = &["generated", "__generated__", "dist", "vendor", "node_modules"];

/// The endings of generated files' names.
const GENERATED_ENDINGS: &[&str] = &[
    ".min.js",
    ".min.css",
    ".js.map",
    ".css.map",
    ".pb.go",
    "_pb2.py",
    "_pb2_grpc.py",
    ".pb.h",
    ".pb.cc",
    ".g.dart",
    ".freezed.dart",
    ".gen.go",
    "_gen.go",
    "_generated.go",
    ".generated.ts",
    ".generated.js",
    ".designer.cs",
];

/// What kind of noise the file at path is, if any: path is relative to the repository, with
/// `/` between its parts.
pub fn noise(path: &str) -> Option<Noise> {
    let lower = path.to_lowercase();
    let mut parts: Vec<&str> = lower.split('/').collect();
    let name = parts.pop().unwrap_or_default();
    if LOCKFILES.contains(&name) {
        return Some(Noise::Lockfiles);
    }
    if parts.iter().any(|dir| GENERATED_DIRS.contains(dir)) || GENERATED_ENDINGS.iter().any(|end| name.ends_with(end)) {
        return Some(Noise::Generated);
    }
    if parts.iter().any(|dir| TEST_DIRS.contains(dir)) || is_test_file(name) {
        return Some(Noise::Tests);
    }
    None
}

/// Whether a file's name says it's tests, as the common conventions name them.
fn is_test_file(name: &str) -> bool {
    let stem = name.rsplit_once('.').map_or(name, |(stem, _)| stem);
    stem.starts_with("test_")
        || stem.ends_with("_test")
        || stem.ends_with("_tests")
        || stem.ends_with("_spec")
        || stem.ends_with(".test")
        || stem.ends_with(".spec")
        || stem.ends_with("test") && stem.len() > 4 && name.ends_with(".java")
        || name == "conftest.py"
        || name.ends_with(".snap")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tells_tests_by_folder_and_name() {
        for path in [
            "tests/integration.rs",
            "src/__tests__/app.tsx",
            "pkg/server_test.go",
            "lib/test_parser.py",
            "web/src/App.test.tsx",
            "web/src/app.spec.ts",
            "spec/models/user_spec.rb",
            "src/test/java/FooTest.java",
            "conftest.py",
            "src/__snapshots__/app.snap",
        ] {
            assert_eq!(noise(path), Some(Noise::Tests), "{path}");
        }
    }

    #[test]
    fn tells_lockfiles_and_generated_files() {
        assert_eq!(noise("Cargo.lock"), Some(Noise::Lockfiles));
        assert_eq!(noise("web/package-lock.json"), Some(Noise::Lockfiles));
        assert_eq!(noise("go.sum"), Some(Noise::Lockfiles));
        assert_eq!(noise("api/v1/service.pb.go"), Some(Noise::Generated));
        assert_eq!(noise("static/app.min.js"), Some(Noise::Generated));
        assert_eq!(noise("vendor/github.com/x/y.go"), Some(Noise::Generated));
        // A lockfile among tests is a lockfile.
        assert_eq!(noise("tests/fixtures/Cargo.lock"), Some(Noise::Lockfiles));
    }

    #[test]
    fn leaves_the_code_itself() {
        for path in [
            "src/main.rs",
            "src/testing.rs",
            "src/contest.rs",
            "README.md",
            "apps/latest/view.ts",
            "src/attestation.go",
        ] {
            assert_eq!(noise(path), None, "{path}");
        }
    }
}
