//! Tests of `.github/scripts/major-tag.sh`, which the release workflow runs, against
//! scratch repositories.
#![cfg(target_os = "linux")]

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

/// A self-deleting directory with the repository `origin`, where each release is a
/// commit with its own tag.
struct Origin(PathBuf);

impl Origin {
    fn new(name: &str, releases: &[&str]) -> Self {
        let path = std::env::temp_dir().join(format!("upt-cip2-tag-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&path).unwrap();
        let origin = Origin(path);
        let work = origin.0.join("work");
        git(&origin.0, &["init", "--quiet", "--bare", "origin"]);
        git(&origin.0, &["init", "--quiet", "work"]);
        for version in releases {
            std::fs::write(
                work.join("Cargo.toml"),
                format!("[package]\nname = \"x\"\nversion = \"{version}\"\n"),
            )
            .unwrap();
            git(&work, &["add", "Cargo.toml"]);
            git(&work, &["commit", "--quiet", "-m", version]);
            git(&work, &["tag", &format!("v{version}")]);
        }
        git(&work, &["push", "--quiet", "--tags", "../origin"]);
        origin
    }

    /// Runs the script as the release job of `version` does, in a fresh clone.
    fn promote(&self, version: &str) -> Output {
        let clone = self.clone_of(version);
        promote_in(&clone, version)
    }

    fn clone_of(&self, version: &str) -> PathBuf {
        let clone = self.0.join("clone");
        let _ = std::fs::remove_dir_all(&clone);
        git(&self.0, &["clone", "--quiet", "origin", "clone"]);
        git(&clone, &["checkout", "--quiet", &format!("v{version}")]);
        clone
    }

    fn commit(&self, tag: &str) -> String {
        let commit = format!("refs/tags/{tag}^{{commit}}");
        git(&self.0.join("origin"), &["rev-parse", &commit])
    }

    fn has(&self, tag: &str) -> bool {
        !git(&self.0.join("origin"), &["tag", "--list", tag]).is_empty()
    }
}

impl Drop for Origin {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn promote_in(clone: &Path, version: &str) -> Output {
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join(".github/scripts/major-tag.sh");
    Command::new(script)
        .arg(version)
        .current_dir(clone)
        .output()
        .expect("running major-tag.sh")
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(["-c", "user.name=x", "-c", "user.email=x@example.com"])
        .args(["-c", "commit.gpgsign=false", "-c", "tag.gpgsign=false"])
        .args(args)
        .current_dir(dir)
        .output()
        .expect("running git");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "git {args:?} failed: {stderr}");
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

#[track_caller]
fn ok(out: Output) -> String {
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{stderr}");
    String::from_utf8(out.stdout).unwrap()
}

#[test]
fn the_tag_is_created_and_follows_newer_releases() {
    // 0.10.0 is newer than 0.9.0, though not as a string.
    let origin = Origin::new("newer", &["0.9.0", "0.10.0"]);
    ok(origin.promote("0.9.0"));
    assert_eq!(origin.commit("v0"), origin.commit("v0.9.0"));
    ok(origin.promote("0.10.0"));
    assert_eq!(origin.commit("v0"), origin.commit("v0.10.0"));
    // Running the jobs of the same release again changes nothing.
    ok(origin.promote("0.10.0"));
    assert_eq!(origin.commit("v0"), origin.commit("v0.10.0"));
}

#[test]
fn an_older_release_that_finishes_later_does_not_move_the_tag_back() {
    let origin = Origin::new("older", &["0.9.0", "0.10.0"]);
    ok(origin.promote("0.10.0"));
    let stdout = ok(origin.promote("0.9.0"));
    assert_eq!(stdout, "v0 stays at 0.10.0, which is newer than 0.9.0\n");
    assert_eq!(origin.commit("v0"), origin.commit("v0.10.0"));
}

#[test]
fn each_major_version_has_its_own_tag() {
    let origin = Origin::new("major", &["0.9.0", "1.0.0", "0.9.1"]);
    ok(origin.promote("0.9.0"));
    ok(origin.promote("1.0.0"));
    ok(origin.promote("0.9.1"));
    assert_eq!(origin.commit("v0"), origin.commit("v0.9.1"));
    assert_eq!(origin.commit("v1"), origin.commit("v1.0.0"));
}

#[test]
fn a_pre_release_does_not_get_the_tag() {
    let origin = Origin::new("pre", &["1.0.0-rc.1"]);
    ok(origin.promote("1.0.0-rc.1"));
    assert!(!origin.has("v1"));
}

#[test]
fn a_tag_that_moved_since_it_was_fetched_is_left_alone() {
    let origin = Origin::new("race", &["0.1.0", "0.2.0", "0.3.0"]);
    ok(origin.promote("0.1.0"));
    let clone = origin.clone_of("0.2.0");
    git(&origin.0.join("origin"), &["tag", "-f", "v0", "v0.3.0"]);
    assert!(!promote_in(&clone, "0.2.0").status.success());
    assert_eq!(origin.commit("v0"), origin.commit("v0.3.0"));
}
