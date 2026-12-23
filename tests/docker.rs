//! Tests that create real containers. They need Docker, network access and,
//! the first time, several minutes to compile UPT, so they run only on request:
//!
//!     cargo test --test docker -- --ignored

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

/// A scratch project whose environments are discarded with it.
struct Project(PathBuf);

impl Project {
    fn new(name: &str, toml: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("cip2-docker-{name}-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("lib")).unwrap();
        let project = Project(dir);
        project.configure(toml);
        project
    }

    fn configure(&self, toml: &str) {
        std::fs::write(self.0.join("cip2.toml"), format!("schema = 1\n{toml}")).unwrap();
    }

    fn run_in(&self, dir: &Path, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_upt-cip2"))
            .args(args)
            .current_dir(dir)
            .output()
            .unwrap()
    }

    fn ok(&self, args: &[&str]) -> String {
        let out = self.run_in(&self.0, args);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "{args:?} failed: {stderr}");
        String::from_utf8(out.stdout).unwrap().trim().to_string()
    }

    fn fails(&self, args: &[&str]) -> String {
        let out = self.run_in(&self.0, args);
        assert!(!out.status.success(), "{args:?} succeeded");
        String::from_utf8(out.stderr).unwrap()
    }
}

impl Drop for Project {
    fn drop(&mut self) {
        self.run_in(&self.0, &["stop-all"]);
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// An exact release, so that neither a new Perl nor a rebuilt image changes
/// what these tests mean.
const PLAIN: &str = "[matrix]\nperl = ['5.44.0']";

/// Perl 5.44.0, 32-bit, with debugging. There is no tag for the exact release.
const DEBUG32: &str =
    "plicease/ciperl@sha256:40b0898cca516ddb1b95922119fa3198230187d0e9cc85634ac410ca0a1d14da";

/// A local `plicease/ciperl` tag for a known image, removed when dropped. A
/// tag that already exists is left alone.
struct BaseTag(Option<String>);

impl BaseTag {
    fn new(tag: &str, source: &str) -> Self {
        let docker = |args: &[&str]| {
            let out = Command::new("docker").args(args).output().unwrap();
            assert!(out.status.success(), "docker {args:?}: {out:?}");
            out.stdout
        };
        let name = format!("plicease/ciperl:{tag}");
        if !docker(&["images", "--quiet", &name]).is_empty() {
            return BaseTag(None);
        }
        if docker(&["images", "--quiet", source]).is_empty() {
            docker(&["pull", "--quiet", source]);
        }
        docker(&["tag", source, &name]);
        BaseTag(Some(name))
    }
}

impl Drop for BaseTag {
    fn drop(&mut self) {
        if let Some(name) = &self.0 {
            let _ = Command::new("docker").args(["rmi", name]).output();
        }
    }
}

#[test]
#[ignore = "needs docker"]
fn environments_persist_until_stopped() {
    let project = Project::new("persist", PLAIN);
    project.ok(&[
        "exec",
        "--",
        "touch",
        "/home/cip/marker",
        "/work/from-container",
    ]);
    project.ok(&["exec", "--", "test", "-e", "/home/cip/marker"]);
    assert!(project.0.join("from-container").exists());
    let status = project.ok(&["status"]);
    assert!(
        status.contains("perl-5.44.0") && status.ends_with("running"),
        "{status}"
    );

    // A container that is not running is restarted, with its contents.
    let id = project.ok(&["exec", "--", "hostname"]);
    let stopped = Command::new("docker")
        .args(["stop", "-t", "1", &id])
        .output()
        .unwrap();
    assert!(stopped.status.success());
    assert!(project.ok(&["status"]).ends_with("exited"));
    project.ok(&["exec", "--", "test", "-e", "/home/cip/marker"]);

    project.ok(&["stop", "--perl", "5.44.0"]);
    assert_eq!(project.ok(&["status"]), "");
    project.fails(&["exec", "--", "test", "-e", "/home/cip/marker"]);
    assert!(project.0.join("from-container").exists());
}

#[test]
#[ignore = "needs docker"]
fn commands_run_in_the_matching_directory_and_keep_their_status() {
    let project = Project::new("exec", PLAIN);
    let out = project.run_in(
        &project.0.join("lib"),
        &["exec", "--", "sh", "-c", "pwd; exit 42"],
    );
    assert_eq!(String::from_utf8_lossy(&out.stdout), "/work/lib\n");
    assert_eq!(out.status.code(), Some(42));
}

#[test]
#[ignore = "needs docker"]
fn upt_installs_modules_for_the_target_perl() {
    let project = Project::new("upt", PLAIN);
    assert_eq!(project.ok(&["exec", "--", "upt", "--version"]), "upt 0.1.5");
    let version = project.ok(&["exec", "--", "upt", "perl", "exec", "--", "-e", "print $^V"]);
    assert_eq!(version, "v5.44.0");
    project.ok(&[
        "exec",
        "--",
        "upt",
        "cpan",
        "install",
        "--no-test",
        "Convert::Base32",
    ]);
    let path = "print $INC{'Convert/Base32.pm'}";
    let path = project.ok(&["exec", "--", "perl", "-MConvert::Base32", "-e", path]);
    assert!(path.starts_with("/home/cip/perl5/"), "{path}");
}

#[test]
#[ignore = "needs docker"]
fn projects_are_isolated() {
    let a = Project::new("isolated-a", PLAIN);
    let b = Project::new("isolated-b", PLAIN);
    a.ok(&["exec", "--", "touch", "/home/cip/marker"]);
    b.fails(&["exec", "--", "test", "-e", "/home/cip/marker"]);
    b.ok(&["stop-all"]);
    assert_eq!(b.ok(&["status"]), "");
    a.ok(&["exec", "--", "test", "-e", "/home/cip/marker"]);
}

#[test]
#[ignore = "needs docker"]
fn a_changed_configuration_does_not_reuse_the_environment() {
    let project = Project::new("stale", "[profile.x]\nperl = '5.44.0'\nenv.WHICH = 'old'");
    let which = ["exec", "--", "printenv", "WHICH"];
    assert_eq!(project.ok(&which), "old");
    project.configure("[profile.x]\nperl = '5.44.0'\nenv.WHICH = 'new'");
    let err = project.fails(&which);
    assert!(err.contains("stop --profile x"), "{err}");
    assert!(project.ok(&["status"]).ends_with("(stale)"));
    project.ok(&["stop", "--profile", "x"]);
    assert_eq!(project.ok(&which), "new");

    // A broken configuration does not prevent cleaning up.
    project.configure("nonsense = 1");
    project.ok(&["stop-all"]);
}

#[test]
#[ignore = "needs docker"]
fn thirty_two_bit_debug_perl_works_with_networking() {
    let _base = BaseTag::new("5.44.0-debug32", DEBUG32);
    let project = Project::new(
        "debug32",
        "[profile.x]\nperl = '5.44.0'\ndebug = true\narch = 'i686'",
    );
    let size = project.ok(&[
        "exec",
        "--",
        "perl",
        "-MConfig",
        "-e",
        "print $Config{ptrsize}",
    ]);
    assert_eq!(size, "4");
    project.ok(&["exec", "--", "upt", "--version"]);
    project.ok(&[
        "exec",
        "--",
        "curl",
        "-sSfo",
        "/dev/null",
        "https://www.cpan.org/",
    ]);
}

#[test]
#[ignore = "needs docker"]
fn system_packages_are_installed() {
    let project = Project::new(
        "packages",
        "[profile.x]\nperl = '5.44.0'\npackages = ['zsh']",
    );
    assert!(
        project
            .ok(&["exec", "--", "zsh", "--version"])
            .starts_with("zsh ")
    );
}

#[test]
#[ignore = "needs docker"]
fn an_image_with_a_different_perl_is_refused() {
    // A release that will never exist, unique to this run.
    let version = format!("5.44.{}", 1_000_000 + std::process::id());
    let _base = BaseTag::new(&version, "plicease/ciperl:5.44.0");
    let project = Project::new("mismatch", &format!("[matrix]\nperl = ['{version}']"));
    let err = project.fails(&["exec", "--", "perl", "-v"]);
    assert!(
        err.contains(&format!("it has Perl 5.44.0, not {version}")),
        "{err}"
    );
    assert_eq!(project.ok(&["status"]), "");
}

#[test]
#[ignore = "needs docker"]
fn an_environment_that_breaks_the_toolchain_is_refused() {
    let project = Project::new(
        "broken-env",
        "[profile.x]\nperl = '5.44.0'\nenv.PERL5OPT = '-MNo::Such::Module'",
    );
    let err = project.fails(&["exec", "--", "true"]);
    assert!(
        err.contains("does not work in the target's environment"),
        "{err}"
    );
    assert_eq!(project.ok(&["status"]), "");

    project.configure("[profile.x]\nperl = '5.44.0'\nenv.PERL5OPT = '-w'");
    assert_eq!(project.ok(&["exec", "--", "perl", "-e", "print $^W"]), "1");
}

#[test]
#[ignore = "needs docker"]
fn a_cached_image_is_checked_before_use() {
    // Packages make this image distinct from the other tests'.
    let project = Project::new("cached", "[profile.x]\nperl = '5.44.0'\npackages = ['ed']");
    project.ok(&["exec", "--", "true"]);
    let id = project.ok(&["exec", "--", "hostname"]);
    let docker = |args: &[&str]| {
        let out = Command::new("docker").args(args).output().unwrap();
        assert!(out.status.success(), "docker {args:?}: {out:?}");
        String::from_utf8(out.stdout).unwrap().trim().to_string()
    };
    let label = "{{index .Config.Labels \"org.uperl.cip2.image\"}}";
    let image = docker(&["container", "inspect", "--format", label, &id]);
    project.ok(&["stop"]);

    // Put something else behind the prepared image's name.
    docker(&["tag", "plicease/ciperl:5.44.0", &image]);
    let err = project.fails(&["exec", "--", "true"]);
    docker(&["rmi", &image]);
    assert!(
        err.contains("does not work in the target's environment"),
        "{err}"
    );
    project.ok(&["exec", "--", "true"]);
}

#[test]
#[ignore = "needs docker"]
fn shells_get_a_terminal_and_missing_ones_are_explained() {
    let project = Project::new("shell", PLAIN);
    let err = project.fails(&["zsh"]);
    assert!(err.contains("'zsh' is not available"), "{err}");

    // script(1) supplies the terminal.
    let mut child = Command::new("script")
        .args([
            "-qec",
            concat!(env!("CARGO_BIN_EXE_upt-cip2"), " bash"),
            "/dev/null",
        ])
        .current_dir(&project.0)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    use std::io::Write;
    let mut stdin = child.stdin.take().unwrap();
    stdin
        .write_all(b"test -t 0 && test -t 1 && exit 7\n")
        .unwrap();
    let out = child.wait_with_output().unwrap();
    drop(stdin);
    assert_eq!(out.status.code(), Some(7), "{out:?}");
    // The shell's exit leaves the environment running.
    assert!(project.ok(&["status"]).ends_with("running"));
}
