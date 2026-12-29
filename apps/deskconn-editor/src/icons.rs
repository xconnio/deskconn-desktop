//! An icon for a file, by its language, as the web editor has them: Material Icon Theme's.

use std::collections::HashMap;
use std::sync::{Arc, LazyLock};

use gpui::{Image, ImageFormat};

macro_rules! icons {
    ($($name:literal),* $(,)?) => {
        &[$(($name, include_bytes!(concat!("../assets/file-icons/", $name, ".svg")).as_slice())),*]
    };
}

const FILES: &[(&str, &[u8])] = icons![
    "assembly",
    "astro",
    "audio",
    "bazel",
    "bun",
    "c",
    "certificate",
    "clojure",
    "cmake",
    "coffee",
    "console",
    "cpp",
    "crystal",
    "csharp",
    "css",
    "d",
    "dart",
    "database",
    "diff",
    "docker",
    "document",
    "editorconfig",
    "elixir",
    "elm",
    "erlang",
    "eslint",
    "fortran",
    "fsharp",
    "gemfile",
    "git",
    "go-mod",
    "go-sum",
    "go_gopher",
    "gradle",
    "graphql",
    "groovy",
    "h",
    "handlebars",
    "haskell",
    "hcl",
    "heroku",
    "hpp",
    "html",
    "http",
    "image",
    "java",
    "javascript",
    "jenkins",
    "jinja",
    "jsconfig",
    "json",
    "julia",
    "jupyter",
    "key",
    "kotlin",
    "less",
    "license",
    "lisp",
    "lock",
    "log",
    "lua",
    "makefile",
    "markdown",
    "matlab",
    "mdx",
    "nginx",
    "nim",
    "nix",
    "nodejs",
    "npm",
    "objective-c",
    "objective-cpp",
    "ocaml",
    "pascal",
    "pdf",
    "perl",
    "php",
    "pnpm",
    "powershell",
    "prettier",
    "prisma",
    "prolog",
    "proto",
    "pug",
    "python",
    "python-misc",
    "r",
    "racket",
    "react",
    "react_ts",
    "readme",
    "ruby",
    "rust",
    "sass",
    "scala",
    "settings",
    "solidity",
    "svelte",
    "svg",
    "swift",
    "table",
    "tcl",
    "terraform",
    "tex",
    "toml",
    "tsconfig",
    "tune",
    "twig",
    "typescript",
    "vagrant",
    "verilog",
    "video",
    "vim",
    "vue",
    "xml",
    "yaml",
    "yarn",
    "zig",
    "zip",
];

static ICONS: LazyLock<HashMap<&str, Arc<Image>>> = LazyLock::new(|| {
    let icon = |bytes: &[u8]| Arc::new(Image::from_bytes(ImageFormat::Svg, bytes.to_vec()));
    FILES.iter().map(|&(name, bytes)| (name, icon(bytes))).collect()
});

/// A file's icon, by its name.
pub fn icon(file: &str) -> Arc<Image> {
    ICONS[name_for(file)].clone()
}

/// Whole names win over endings.
fn name_for(file: &str) -> &'static str {
    let file = file.to_lowercase();
    if let Some(name) = by_name(&file) {
        return name;
    }
    let starts = |with: &[&str]| with.iter().any(|with| file.starts_with(with));
    if starts(&["dockerfile", "containerfile"]) {
        "docker"
    } else if file == ".env" || starts(&[".env."]) {
        "tune"
    } else if starts(&[".eslintrc", "eslint.config."]) {
        "eslint"
    } else if starts(&[".prettierrc", "prettier.config."]) {
        "prettier"
    } else if starts(&["readme"]) {
        "readme"
    } else {
        // A name that only starts with a dot has no ending.
        let ending = file.rsplit_once('.').filter(|(before, _)| !before.is_empty());
        ending.and_then(|(_, ending)| by_ending(ending)).unwrap_or("document")
    }
}

fn by_name(file: &str) -> Option<&'static str> {
    Some(match file {
        "dockerfile"
        | "containerfile"
        | ".dockerignore"
        | "docker-compose.yml"
        | "docker-compose.yaml"
        | "compose.yml"
        | "compose.yaml" => "docker",
        "makefile" | "gnumakefile" => "makefile",
        "cmakelists.txt" => "cmake",
        ".gitignore" | ".gitattributes" | ".gitmodules" | ".gitkeep" => "git",
        "package.json" | ".nvmrc" => "nodejs",
        "package-lock.json" | ".npmrc" => "npm",
        "yarn.lock" | ".yarnrc" => "yarn",
        "pnpm-lock.yaml" | "pnpm-workspace.yaml" => "pnpm",
        "bun.lockb" | "bun.lock" => "bun",
        "go.mod" | "go.work" => "go-mod",
        "go.sum" => "go-sum",
        "cargo.toml" => "rust",
        "cargo.lock" | "pubspec.lock" | "poetry.lock" | "pipfile.lock" | "uv.lock" | "composer.lock" => "lock",
        "pubspec.yaml" => "dart",
        "requirements.txt" | "pyproject.toml" | "setup.py" | "setup.cfg" | "pipfile" => "python-misc",
        "gemfile" | "gemfile.lock" => "gemfile",
        "rakefile" => "ruby",
        "composer.json" => "php",
        "tsconfig.json" => "tsconfig",
        "jsconfig.json" => "jsconfig",
        "jenkinsfile" => "jenkins",
        "vagrantfile" => "vagrant",
        "procfile" => "heroku",
        "nginx.conf" => "nginx",
        "build.gradle" | "settings.gradle" => "gradle",
        "build.bazel" | "workspace" => "bazel",
        ".editorconfig" => "editorconfig",
        ".bashrc" | ".bash_profile" | ".zshrc" | ".profile" => "console",
        "license" | "license.md" | "license.txt" | "copying" => "license",
        _ => return None,
    })
}

fn by_ending(ending: &str) -> Option<&'static str> {
    Some(match ending {
        "py" | "pyi" | "pyw" => "python",
        "ipynb" => "jupyter",
        "go" => "go_gopher",
        "rs" => "rust",
        "zig" => "zig",
        "nim" => "nim",
        "d" => "d",
        "cr" => "crystal",
        "c" => "c",
        "h" => "h",
        "cc" | "cpp" | "cxx" => "cpp",
        "hpp" | "hh" | "hxx" => "hpp",
        "m" => "objective-c",
        "mm" => "objective-cpp",
        "swift" => "swift",
        "cs" => "csharp",
        "asm" | "s" => "assembly",
        "f90" | "f" => "fortran",
        "pas" => "pascal",
        "sol" => "solidity",
        "v" | "sv" => "verilog",
        "js" | "mjs" | "cjs" => "javascript",
        "jsx" => "react",
        "ts" | "mts" | "cts" => "typescript",
        "tsx" => "react_ts",
        "vue" => "vue",
        "svelte" => "svelte",
        "astro" => "astro",
        "dart" => "dart",
        "html" | "htm" => "html",
        "css" => "css",
        "scss" | "sass" => "sass",
        "less" => "less",
        "pug" => "pug",
        "hbs" | "handlebars" => "handlebars",
        "twig" => "twig",
        "j2" | "jinja" => "jinja",
        "http" | "rest" => "http",
        "md" | "markdown" => "markdown",
        "mdx" => "mdx",
        "tex" => "tex",
        "json" | "jsonc" | "json5" => "json",
        "xml" => "xml",
        "svg" => "svg",
        "yml" | "yaml" => "yaml",
        "toml" => "toml",
        "ini" | "cfg" | "conf" | "properties" => "settings",
        "env" => "tune",
        "csv" | "tsv" | "xlsx" => "table",
        "sql" | "db" | "sqlite" => "database",
        "prisma" => "prisma",
        "proto" => "proto",
        "graphql" | "gql" => "graphql",
        "diff" | "patch" => "diff",
        "lock" => "lock",
        "log" => "log",
        "txt" => "document",
        "sh" | "bash" | "zsh" | "fish" | "bat" | "cmd" => "console",
        "ps1" | "psm1" => "powershell",
        "mk" => "makefile",
        "cmake" => "cmake",
        "gradle" => "gradle",
        "bzl" => "bazel",
        "dockerfile" => "docker",
        "tf" | "tfvars" => "terraform",
        "hcl" => "hcl",
        "nix" => "nix",
        "java" => "java",
        "kt" | "kts" => "kotlin",
        "scala" => "scala",
        "groovy" => "groovy",
        "clj" | "cljs" => "clojure",
        "rb" => "ruby",
        "php" => "php",
        "lua" => "lua",
        "pl" | "pm" => "perl",
        "r" => "r",
        "jl" => "julia",
        "ex" | "exs" => "elixir",
        "erl" => "erlang",
        "hs" => "haskell",
        "ml" => "ocaml",
        "fs" => "fsharp",
        "elm" => "elm",
        "vim" => "vim",
        "coffee" => "coffee",
        "lisp" | "el" => "lisp",
        "rkt" => "racket",
        "pro" => "prolog",
        "mat" => "matlab",
        "tcl" => "tcl",
        "pdf" => "pdf",
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "ico" => "image",
        "mp3" | "wav" | "flac" | "ogg" | "m4a" => "audio",
        "mp4" | "mov" | "mkv" | "webm" | "avi" => "video",
        "zip" | "tar" | "gz" | "xz" | "7z" | "rar" | "bz2" => "zip",
        "pem" | "crt" | "cer" => "certificate",
        "key" | "pub" => "key",
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn files_have_the_icon_of_their_language() {
        let names = [
            "main.rs",
            "Cargo.toml",
            "README.md",
            "Dockerfile.dev",
            ".env.local",
            "a.tar.gz",
        ];
        let icons = ["rust", "rust", "readme", "docker", "tune", "zip"];
        assert_eq!(names.map(name_for), icons);
        assert_eq!([".rs", "notes", "a.unknown"].map(name_for), ["document"; 3]);
    }

    #[test]
    fn every_icon_named_is_there() {
        // Each in turn, as the names are only found out as they're asked for.
        let source = include_str!("icons.rs");
        let named = source
            .lines()
            .filter_map(|line| line.trim().strip_suffix("\",")?.rsplit_once("=> \""));
        let mut count = 0;
        for (_, name) in named {
            assert!(ICONS.contains_key(name), "{name}");
            count += 1;
        }
        assert!(count > 100);
    }
}
