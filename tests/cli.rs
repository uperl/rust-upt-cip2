//! Integration tests that run the `upt-cip2` executable in scratch projects.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU32, Ordering};

/// A self-deleting scratch project. It is its own repository root, so the
/// search for `cip2.toml` never leaves it.
struct Scratch(PathBuf);

impl Scratch {
    fn new(files: &[(&str, &str)]) -> Self {
        static COUNT: AtomicU32 = AtomicU32::new(0);
        let path = std::env::temp_dir().join(format!(
            "upt-cip2-it-{}-{}",
            std::process::id(),
            COUNT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(path.join(".git")).unwrap();
        for (name, text) in files {
            let file = path.join(name);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, text).unwrap();
        }
        Scratch(path)
    }

    fn run(&self, args: &[&str]) -> Output {
        run_in(&self.0, args)
    }

    fn ok(&self, args: &[&str]) -> String {
        let out = self.run(args);
        let stderr = String::from_utf8(out.stderr).unwrap();
        assert!(out.status.success(), "{args:?} failed: {stderr}");
        assert_eq!(stderr, "");
        String::from_utf8(out.stdout).unwrap()
    }

    fn fails(&self, args: &[&str]) -> String {
        let out = self.run(args);
        assert_eq!(out.status.code(), Some(1), "{args:?}");
        assert!(out.stdout.is_empty(), "{args:?} wrote to stdout");
        String::from_utf8(out.stderr).unwrap()
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn run_in(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_upt-cip2"))
        .args(args)
        .current_dir(dir)
        .output()
        .expect("running upt-cip2")
}

/// The FFI::Platypus example from the design document.
fn design_example() -> &'static str {
    let design = include_str!("../docs/DESIGN.md");
    let start = design.find("schema = 1").expect("example in DESIGN.md");
    let len = design[start..].find("```").expect("end of example");
    &design[start..start + len]
}

#[test]
fn design_example_is_valid_and_expands() {
    let project = Scratch::new(&[("cip2.toml", design_example())]);
    let check = project.ok(&["check"]);
    assert!(check.contains("dist-zilla, with Perl 5.44."), "{check}");

    let json: serde_json::Value = serde_json::from_str(&project.ok(&["matrix", "--json"])).unwrap();
    let targets = json["targets"].as_array().unwrap();
    assert_eq!(targets.len(), 22 + 7);
    assert_eq!(targets[0]["id"], "perl-5.8.4");
    assert_eq!(targets[0]["profile"], serde_json::Value::Null);

    let debug32 = targets.iter().find(|t| t["id"] == "debug32").unwrap();
    assert_eq!(debug32["arch"], "i686");
    assert_eq!(debug32["perl"]["debug"], true);
    assert_eq!(debug32["perl"]["selector"], "5.44");
}

#[test]
fn show_selects_by_profile_or_perl() {
    let project = Scratch::new(&[("cip2.toml", design_example())]);
    let shown = project.ok(&["show", "--profile", "call-plan"]);
    assert!(shown.contains("ALIEN_INSTALL_TYPE=share"), "{shown}");
    let shown = project.ok(&["show", "--perl", "5.6.1"]);
    assert!(shown.contains("perl-5.6.1"), "{shown}");

    assert!(project.fails(&["show"]).contains("29 targets"));
    let err = project.fails(&["show", "--profile", "nope"]);
    assert!(err.contains("available: call-plan, debug32"), "{err}");
    let both = project.run(&["show", "--profile", "threads", "--perl", "5.40"]);
    assert_eq!(both.status.code(), Some(2));
}

#[test]
fn a_single_target_is_the_default() {
    let toml = "schema = 1\n[matrix]\nperl = [\"5.8.4\"]";
    let project = Scratch::new(&[("cip2.toml", toml)]);
    assert!(project.ok(&["show"]).contains("perl-5.8.4"));
}

#[test]
fn a_passed_variable_cannot_select_a_toolchain() {
    let project = Scratch::new(&[(
        "cip2.toml",
        "schema = 1\n[matrix]\nperl = ['5.40']\n[test.toolchains]\ngo = 'stable'",
    )]);
    let out = Command::new(env!("CARGO_BIN_EXE_upt-cip2"))
        .args(["test", "--pass-env", "GOTOOLCHAIN"])
        .env("GOTOOLCHAIN", "auto")
        .current_dir(&project.0)
        .output()
        .unwrap();
    let err = String::from_utf8(out.stderr).unwrap();
    assert!(!out.status.success());
    assert!(
        err.contains("GOTOOLCHAIN would select another toolchain"),
        "{err}"
    );
}

#[test]
fn unconfigured_project_has_defaults_but_no_matrix() {
    let project = Scratch::new(&[("dist.ini", "")]);
    let check = project.ok(&["check"]);
    assert!(check.contains("using defaults"), "{check}");
    assert!(check.contains("dist-zilla"), "{check}");
    assert!(project.fails(&["matrix"]).contains("no targets"));
    assert!(project.ok(&["show", "--perl", "5.8"]).contains("5.8.9"));
}

#[test]
fn a_directory_that_is_not_a_distribution_is_an_error() {
    let project = Scratch::new(&[]);
    assert!(project.fails(&["check"]).contains("no cip2.toml found"));
}

#[test]
fn config_is_found_from_a_subdirectory_but_not_across_repositories() {
    let toml = "schema = 1\n[build]\ntype = \"makemaker\"";
    let project = Scratch::new(&[
        ("cip2.toml", toml),
        ("lib/Foo.pm", ""),
        ("vendor/Build.PL", ""),
        ("vendor/.git/HEAD", ""),
    ]);
    let out = run_in(&project.0.join("lib"), &["check"]);
    assert!(String::from_utf8_lossy(&out.stdout).contains("makemaker"));
    let out = run_in(&project.0.join("vendor"), &["check"]);
    assert!(String::from_utf8_lossy(&out.stdout).contains("module-build"));
}

#[test]
fn an_explicit_config_must_exist() {
    let project = Scratch::new(&[("dist.ini", "")]);
    let err = project.fails(&["check", "--config", "other.toml"]);
    assert!(err.contains("other.toml"), "{err}");
}

#[test]
fn invalid_authoring_perl_fails_check() {
    let toml = "schema = 1\n[build]\ntype = \"makemaker\"\nperl = \"5.4\"";
    let project = Scratch::new(&[("cip2.toml", toml)]);
    assert!(project.fails(&["check"]).contains("build.perl"));
}

#[test]
fn a_profile_cannot_share_an_identity_with_a_plain_perl() {
    let toml = "schema = 1\n[profile.\"perl-5.40\"]\nperl = \"5.40\"\nthreads = true";
    let project = Scratch::new(&[("cip2.toml", toml)]);
    for selection in [["--profile", "perl-5.40"], ["--perl", "5.40"]] {
        let err = project.fails(&["show", selection[0], selection[1]]);
        assert!(err.contains("reserved"), "{err}");
    }
}

/// A directory that cannot be searched must not be passed over in favor of an
/// ancestor's configuration. (Root can search every directory.)
#[cfg(unix)]
#[test]
fn discovery_errors_are_reported() {
    let toml = "schema = 1\n[build]\ntype = \"makemaker\"";
    let project = Scratch::new(&[("cip2.toml", toml), ("private/sub/x", "")]);
    let script = r#"chmod 600 ..; "$0" check; status=$?; chmod 700 ..; exit $status"#;
    let out = Command::new("sh")
        .args(["-c", script, env!("CARGO_BIN_EXE_upt-cip2")])
        .current_dir(project.0.join("private/sub"))
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert!(stderr.contains("Permission denied"), "{stderr}");
    assert!(stderr.contains("private"), "{stderr}");
}

#[test]
fn test_rejects_selections_that_make_no_sense() {
    let project = Scratch::new(&[("cip2.toml", design_example())]);
    assert!(project.fails(&["test"]).contains("29 targets"));
    assert!(
        project
            .fails(&["test", "--author"])
            .contains("not a test target")
    );
    let both = project.run(&["test", "--all", "--perl", "5.40"]);
    assert_eq!(both.status.code(), Some(2));
    let err = project.fails(&["test", "--perl", "5.40", "--archive", "none.tar.gz"]);
    assert!(err.contains("none.tar.gz"), "{err}");
    let empty = Scratch::new(&[("dist.ini", "")]);
    assert!(
        empty
            .fails(&["test", "--all"])
            .contains("no targets are configured")
    );
}

#[test]
fn only_usable_variables_can_be_passed() {
    let project = Scratch::new(&[("cip2.toml", design_example())]);
    for (name, want) in [
        ("CIP2_TEST_UNSET", "CIP2_TEST_UNSET is not set"),
        ("PATH", "PATH is set by CIP2"),
        // The value would be visible in the arguments.
        ("A=B", "invalid environment variable name"),
        ("", "invalid environment variable name"),
    ] {
        let err = project.fails(&["test", "--all", "--pass-env", name]);
        assert!(err.contains(want), "{name}: {err}");
    }
}
