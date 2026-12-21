//! Records the commit this binary was built from, so `/version` can report it.
//!
//! The variables are absent when git is unavailable, or when the sources were
//! copied without a `.git` directory, as the container image build does. The
//! page then says "unknown" rather than failing.

use std::collections::hash_map::DefaultHasher;
use std::fs;
use std::hash::{Hash, Hasher};
use std::path::Path;
use std::process::Command;

fn main() {
    // All assets in a build share a namespace, including relative ES module
    // imports. Hash the files rather than relying on a tag or Git being present
    // (Docker and source archives have no .git directory).
    let mut hasher = DefaultHasher::new();
    hash_assets(Path::new("assets"), &mut hasher);
    println!(
        "cargo:rustc-env=GRAPHO_ASSET_VERSION={:016x}",
        hasher.finish()
    );

    let commands: [(&str, &[&str]); 3] = [
        (
            "GRAPHO_TAG",
            &["describe", "--tags", "--exact-match", "HEAD"],
        ),
        ("GRAPHO_COMMIT", &["rev-parse", "--short=10", "HEAD"]),
        (
            "GRAPHO_COMMIT_DATE",
            &["show", "-s", "--format=%cs", "HEAD"],
        ),
    ];

    for (variable, arguments) in commands {
        if let Some(value) = git(arguments) {
            println!("cargo:rustc-env={variable}={value}");
        }
    }
}

fn hash_assets(directory: &Path, hasher: &mut DefaultHasher) {
    let mut entries: Vec<_> = fs::read_dir(directory)
        .expect("read bundled assets")
        .map(|entry| entry.expect("read asset entry").path())
        .collect();
    entries.sort();
    for path in entries {
        path.file_name().hash(hasher);
        if path.is_dir() {
            hash_assets(&path, hasher);
        } else {
            fs::read(&path).expect("read asset bytes").hash(hasher);
        }
    }
}

fn git(arguments: &[&str]) -> Option<String> {
    let output = Command::new("git").args(arguments).output().ok()?;
    if !output.status.success() {
        return None;
    }

    let text = String::from_utf8(output.stdout).ok()?.trim().to_owned();
    (!text.is_empty()).then_some(text)
}
