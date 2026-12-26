//! Tests that create real containers. They need Docker, network access and,
//! the first time, several minutes to pull images, so they run only on request:
//!
//!     cargo test -- --ignored

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};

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

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_upt-cip2"));
        command
            .args(args)
            .current_dir(&self.0)
            .env("UPT_CIP2_CACHE_DIR", self.cache())
            // For the locks.
            .env("XDG_STATE_HOME", self.cache().join("state"));
        command
    }

    fn run_in(&self, dir: &Path, args: &[&str]) -> Output {
        self.command(args).current_dir(dir).output().unwrap()
    }

    /// Not in the project, which gets copied and mounted.
    fn cache(&self) -> PathBuf {
        self.0.with_extension("cache")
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
        let _ = std::fs::remove_dir_all(self.cache());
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
    assert_eq!(project.ok(&["exec", "--", "upt", "--version"]), "upt 0.1.7");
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
        .env("UPT_CIP2_CACHE_DIR", project.cache())
        .env("XDG_STATE_HOME", project.cache().join("state"))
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

/// Build, and return the archive's file name and contents listing.
fn build(project: &Project) -> (String, String) {
    let json: serde_json::Value =
        serde_json::from_str(&project.ok(&["build", "--output", "out", "--json"])).unwrap();
    let path = json["path"].as_str().unwrap();
    let sum = Command::new("sha256sum").arg(path).output().unwrap();
    let sum = String::from_utf8(sum.stdout).unwrap();
    assert_eq!(sum.split(' ').next(), json["sha256"].as_str());
    let list = Command::new("tar").args(["tzf", path]).output().unwrap();
    assert!(list.status.success(), "{list:?}");
    let name = Path::new(path).file_name().unwrap().to_str().unwrap();
    (name.to_string(), String::from_utf8(list.stdout).unwrap())
}

fn write_module(project: &Project, version: &str) {
    let text = format!("package Foo;\n# ABSTRACT: Test\nour $VERSION = '{version}';\n1;\n");
    std::fs::write(project.0.join("lib/Foo.pm"), text).unwrap();
}

const MAKEFILE_PL: &str = "use ExtUtils::MakeMaker;
WriteMakefile(NAME => 'Foo', VERSION_FROM => 'lib/Foo.pm');
";

#[test]
#[ignore = "needs docker"]
fn makemaker_builds_the_current_tree_and_leaves_it_alone() {
    let hooks = "[hooks]
        pre_build = [
            ['touch', 'lib/A B.pm'],
            { shell = 'bash', script = 'echo $((1 + 1)) > lib/two.txt' },
        ]";
    let project = Project::new("mm", &format!("[build]\nperl = '5.44.0'\n{hooks}"));
    write_module(&project, "1.00");
    std::fs::write(project.0.join("Makefile.PL"), MAKEFILE_PL).unwrap();
    std::fs::write(project.0.join("Foo-0.99.tar.gz"), "stale").unwrap();
    let (name, list) = build(&project);
    assert_eq!(name, "Foo-1.00.tar.gz");
    assert!(!list.contains(".tar.gz"), "{list}");
    for file in ["lib/Foo.pm", "lib/two.txt", "META.json"] {
        assert!(list.contains(&format!("Foo-1.00/{file}\n")), "{list}");
    }
    let mut left: Vec<_> = std::fs::read_dir(&project.0)
        .unwrap()
        .chain(std::fs::read_dir(project.0.join("lib")).unwrap())
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    left.sort();
    assert_eq!(
        left,
        [
            "Foo-0.99.tar.gz",
            "Foo.pm",
            "Makefile.PL",
            "cip2.toml",
            "lib",
            "out"
        ]
    );

    // A changed tree is never answered with the previous archive.
    write_module(&project, "1.01");
    let (name, list) = build(&project);
    assert_eq!(name, "Foo-1.01.tar.gz");
    // Nor does it contain the previous one, which is in the project's `out`.
    assert!(!list.contains(".tar.gz"), "{list}");
    let status = project.ok(&["status"]);
    assert!(
        status.starts_with("author ") && status.ends_with("running"),
        "{status}"
    );
    assert_eq!(
        project.ok(&[
            "exec",
            "--author",
            "--",
            "sh",
            "-c",
            "ls -d ~/build.* | wc -l"
        ]),
        "0"
    );
}

#[test]
#[ignore = "needs docker"]
fn module_build_builds() {
    let project = Project::new("mb", "[build]\nperl = '5.44.0'");
    write_module(&project, "1.00");
    let build_pl = "use Module::Build;
        Module::Build->new(module_name => 'Foo', license => 'perl', dist_author => 'x',
            dist_abstract => 'x')
            ->create_build_script;";
    std::fs::write(project.0.join("Build.PL"), build_pl).unwrap();
    let (name, list) = build(&project);
    assert_eq!(name, "Foo-1.00.tar.gz");
    assert!(list.contains("Foo-1.00/META.json\n"), "{list}");
}

#[test]
#[ignore = "needs docker"]
fn dist_zilla_builds_with_a_plugin_that_is_not_in_the_image() {
    let project = Project::new("dzil", "[build]\nperl = '5.44.0'");
    write_module(&project, "1.00");
    let ini = "name = Foo\nversion = 1.00\nauthor = x\nlicense = Perl_5
copyright_holder = x\n[@Basic]\n[OnlyCorePrereqs]\n";
    std::fs::write(project.0.join("dist.ini"), ini).unwrap();
    let (name, list) = build(&project);
    assert_eq!(name, "Foo-1.00.tar.gz");
    assert!(list.contains("Foo-1.00/Makefile.PL\n"), "{list}");
}

#[test]
#[ignore = "needs docker"]
fn an_alienfile_can_use_modules_that_are_not_in_the_image() {
    let project = Project::new("alienfile", "[build]\nperl = '5.44.0'");
    write_module(&project, "1.00");
    let ini = "name = Foo\nversion = 1.00\nauthor = x\nlicense = Perl_5
copyright_holder = x\n[@Basic]\n";
    std::fs::write(project.0.join("dist.ini"), ini).unwrap();
    let write = |uses: &str| {
        let alienfile = format!(
            "use alienfile;\n{uses}\nprobe sub {{ 'share' }};\nshare {{
    plugin 'Download::GitHub' => (github_user => 'x', github_repo => 'y');
}};"
        );
        std::fs::write(project.0.join("alienfile"), alienfile).unwrap();
    };
    write("use Convert::Base32;");
    let (_, list) = build(&project);
    assert!(list.contains("Foo-1.00/alienfile\n"), "{list}");

    // Any other mistake is reported as it is.
    write("die 'broken alienfile';");
    let err = project.fails(&["build"]);
    assert!(err.contains("broken alienfile at "), "{err}");

    // So is a module that cannot be installed, with where it is used.
    write("use CIP2::No::Such::Module;");
    let err = project.fails(&["build"]);
    assert!(err.contains("locate CIP2/No/Such/Module.pm"), "{err}");
    assert!(err.contains("alienfile line 2"), "{err}");
}

#[test]
#[ignore = "needs docker"]
fn modules_that_do_not_load_once_installed_are_not_retried_forever() {
    let project = Project::new("alienfile-cycle", "[build]\nperl = '5.44.0'");
    write_module(&project, "1.00");
    let ini = "name = Foo\nversion = 1.00\nauthor = x\nlicense = Perl_5
copyright_holder = x\n[@Basic]\n";
    std::fs::write(project.0.join("dist.ini"), ini).unwrap();
    // Each module is missing whenever the other one was the last time.
    let alienfile = r#"use alienfile;
my $module = -e 'flip' ? 'Text/Glob' : 'Convert/Base32';
-e 'flip' ? unlink 'flip' : do { open my $fh, '>', 'flip' };
die "Can't locate $module.pm in \@INC, still";
"#;
    std::fs::write(project.0.join("alienfile"), alienfile).unwrap();
    let err = project.fails(&["build"]);
    assert_eq!(err.matches("alienfile uses ").count(), 2, "{err}");
    assert!(
        err.contains("locate Convert/Base32.pm in @INC, still"),
        "{err}"
    );
}

#[test]
#[ignore = "needs docker"]
fn a_failed_build_can_be_investigated() {
    let project = Project::new(
        "fail",
        "[build]\nperl = '5.44.0'\n[hooks]\npre_build = [['false']]",
    );
    std::fs::write(project.0.join("Makefile.PL"), MAKEFILE_PL).unwrap();
    let err = project.fails(&["build"]);
    assert!(err.contains("pre_build hook [\"false\"] failed"), "{err}");
    let dir = err.split("see ").nth(1).unwrap().split(' ').next().unwrap();
    project.ok(&[
        "exec",
        "--author",
        "--",
        "test",
        "-f",
        &format!("{dir}/src/Makefile.PL"),
    ]);
}

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .args(["-c", "user.name=x", "-c", "user.email=x@example.com"])
        .args([
            "-c",
            "protocol.file.allow=always",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {out:?}");
}

#[test]
#[ignore = "needs docker"]
fn archives_are_told_apart_by_purpose_and_not_by_date() {
    let project = Project::new("dates", "[build]\nperl = '5.44.0'");
    write_module(&project, "1.00");
    std::fs::write(project.0.join("Makefile.PL"), MAKEFILE_PL).unwrap();
    std::fs::create_dir_all(project.0.join("corpus")).unwrap();
    std::fs::create_dir_all(project.0.join("Foo-0.98/lib")).unwrap();
    std::fs::write(project.0.join("Foo-0.98/lib/Foo.pm"), "stale").unwrap();
    let future = std::time::SystemTime::now() + std::time::Duration::from_secs(86400 * 365);
    for name in [
        "Foo-0.99.tar.gz",
        "Foo-1.00.tar.gz",
        "Bar-1.00.tar.gz",
        "corpus/Foo-0.01.tar.gz",
        "corpus/Bar-0.01.tar.gz",
    ] {
        let file = std::fs::File::create(project.0.join(name)).unwrap();
        file.set_modified(future).unwrap();
    }
    git(&project.0, &["init", "-q"]);
    git(&project.0, &["add", "corpus/Foo-0.01.tar.gz"]);

    let (name, list) = build(&project);
    assert_eq!(name, "Foo-1.00.tar.gz");
    let mut archives: Vec<_> = list.lines().filter(|l| l.ends_with(".gz")).collect();
    archives.sort();
    assert_eq!(
        archives,
        [
            "Foo-1.00/Bar-1.00.tar.gz",
            "Foo-1.00/corpus/Bar-0.01.tar.gz",
            "Foo-1.00/corpus/Foo-0.01.tar.gz",
        ]
    );
    assert!(!list.contains("Foo-0.98"), "{list}");
}

#[test]
#[ignore = "needs docker"]
fn hooks_and_shells_install_modules_where_dist_zilla_finds_them() {
    let project = Project::new(
        "dzil-hook",
        "[build]\nperl = '5.44.0'
[hooks]\npre_build = [['upt', 'cpan', 'install', '--no-test', 'Convert::Base32']]",
    );
    write_module(&project, "1.00");
    std::fs::create_dir_all(project.0.join("inc")).unwrap();
    let plugin = "package inc::Needy;\nuse Moose;\nuse Convert::Base32;
with 'Dist::Zilla::Role::BeforeBuild';\nsub before_build { }\n1;\n";
    std::fs::write(project.0.join("inc/Needy.pm"), plugin).unwrap();
    let ini = "name = Foo\nversion = 1.00\nauthor = x\nlicense = Perl_5
copyright_holder = x\n[@Basic]\n[=inc::Needy]\n";
    std::fs::write(project.0.join("dist.ini"), ini).unwrap();
    std::fs::write(project.0.join("Foo-0.99.tar.gz"), "stale").unwrap();
    let (_, list) = build(&project);
    assert!(!list.contains(".tar.gz"), "{list}");

    let load = [
        "exec",
        "--author",
        "--",
        "perl",
        "-MDist::Zilla",
        "-MConvert::Base32",
        "-e1",
    ];
    project.ok(&load);
}

/// Build in a checkout whose `.git` is a file, with a hook that needs Git.
fn build_with_git(checkout: &Path) {
    let project = Project(checkout.to_path_buf());
    assert!(checkout.join(".git").is_file());
    project.configure(
        "[build]\nperl = '5.44.0'\n[hooks]
pre_build = [{ shell = 'sh', script = 'set -e; git status; git log -1 --format=%s > lib/subject; git branch --show-current >> lib/subject' }]",
    );
    let (_, list) = build(&project);
    assert!(list.contains("lib/subject\n"), "{list}");
    let archive = project.0.join("out/Foo-1.00.tar.gz");
    let out = Command::new("tar")
        .args(["xzOf", archive.to_str().unwrap(), "Foo-1.00/lib/subject"])
        .output()
        .unwrap();
    assert_eq!(String::from_utf8_lossy(&out.stdout), "second\nside\n");
}

#[test]
#[ignore = "needs docker"]
fn git_works_in_linked_worktrees_and_submodules() {
    let main = Project::new("git", "");
    write_module(&main, "1.00");
    std::fs::write(main.0.join("Makefile.PL"), MAKEFILE_PL).unwrap();
    git(&main.0, &["init", "-q", "-b", "main"]);
    git(&main.0, &["add", "."]);
    git(&main.0, &["commit", "-qm", "first"]);

    let outer = Project::new("git-outer", "");
    let worktree = outer.0.join("worktree");
    git(
        &main.0,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "side",
            worktree.to_str().unwrap(),
        ],
    );
    git(
        &worktree,
        &["commit", "-q", "--allow-empty", "-m", "second"],
    );
    git(&outer.0, &["init", "-q"]);
    let source = main.0.to_str().unwrap();
    git(
        &outer.0,
        &["submodule", "add", "-q", "-b", "side", source, "submodule"],
    );

    build_with_git(&worktree);
    build_with_git(&outer.0.join("submodule"));
}

#[test]
#[ignore = "needs docker"]
fn archives_listed_in_manifest_are_kept() {
    let project = Project::new("manifest", "[build]\nperl = '5.44.0'");
    write_module(&project, "1.00");
    std::fs::write(project.0.join("Makefile.PL"), MAKEFILE_PL).unwrap();
    std::fs::create_dir_all(project.0.join("test data")).unwrap();
    for name in [
        "test data/Foo-0.99.tar.gz",
        "Foo-0.98.tar.gz",
        "Foo-0.97.tar.gz",
    ] {
        std::fs::write(project.0.join(name), "fixture").unwrap();
    }
    // Not a Git repository, so only MANIFEST says what is intended.
    let manifest = "MANIFEST\nMakefile.PL\nlib/Foo.pm
'test data/Foo-0.99.tar.gz'\tquoted, with a comment\nFoo-0.98.tar.gz  plain\n";
    std::fs::write(project.0.join("MANIFEST"), manifest).unwrap();

    let out = project.run_in(&project.0, &["build", "--output", "out"]);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{stderr}");
    let pruned: Vec<_> = stderr
        .lines()
        .filter(|l| l.contains("leaving out"))
        .collect();
    assert_eq!(
        pruned,
        ["upt-cip2: leaving out an earlier build: Foo-0.97.tar.gz"]
    );

    let list = build(&project).1;
    for file in ["test data/Foo-0.99.tar.gz", "Foo-0.98.tar.gz"] {
        assert!(list.contains(&format!("Foo-1.00/{file}\n")), "{list}");
    }
}

/// A distribution whose tests check what they are run with.
fn testable(name: &str, toml: &str, test: &str) -> Project {
    let project = Project::new(name, &format!("[build]\nperl = '5.44.0'\n{toml}"));
    write_module(&project, "1.00");
    // Test::More is always present, and Convert::Base32 never is.
    let makefile = "use ExtUtils::MakeMaker;
WriteMakefile(NAME => 'Foo', VERSION_FROM => 'lib/Foo.pm',
    PREREQ_PM => { 'Test::More' => 0, 'Convert::Base32' => '0.02' });";
    std::fs::write(project.0.join("Makefile.PL"), makefile).unwrap();
    std::fs::create_dir_all(project.0.join("t")).unwrap();
    let test = format!("use Test::More tests => 1;\nuse Foo;\nuse Convert::Base32;\n{test}\n");
    std::fs::write(project.0.join("t/foo.t"), test).unwrap();
    project
}

#[test]
#[ignore = "needs docker"]
fn every_target_tests_the_same_archive_and_one_failure_does_not_stop_the_rest() {
    let project = testable(
        "test-all",
        "[matrix]\nperl = ['5.8.4', '5.44.0']
[profile.broken]\nperl = '5.44.0'\nenv.BREAK = '1'
[profile.a-hook]\nperl = '5.44.0'\npost_test = [['test', '-f', 'blib/lib/Foo.pm'], ['false']]",
        "ok !$ENV{BREAK};",
    );
    let out = project.run_in(&project.0, &["test", "--all"]);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{stderr}");
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "PASS  perl-5.8.4   5.8.4
PASS  perl-5.44.0  5.44.0
FAIL  a-hook       5.44.0
FAIL  broken       5.44.0\n",
        "{stderr}"
    );
    assert_eq!(
        stderr.matches("building with ExtUtils::MakeMaker").count(),
        1
    );
    assert!(
        stderr.contains("post_test hook [\"false\"] failed"),
        "{stderr}"
    );
    assert!(stderr.contains("2 of 4 targets failed"), "{stderr}");

    // Only failures leave a directory, and the message says where it is.
    let count = ["--", "sh", "-c", "ls -d ~/test.* 2> /dev/null | wc -l"];
    let left = |select: [&str; 2]| project.ok(&[&["exec"], &select[..], &count[..]].concat());
    assert_eq!(left(["--perl", "5.8.4"]), "0");
    assert_eq!(left(["--profile", "broken"]), "1");
    let dir = stderr
        .split("broken: to look into it, see ")
        .nth(1)
        .unwrap();
    let test = format!("{}/t/foo.t", dir.split(' ').next().unwrap());
    project.ok(&["exec", "--profile", "broken", "--", "test", "-f", &test]);
}

#[test]
#[ignore = "needs docker"]
fn a_supplied_archive_is_tested_without_the_project() {
    let source = testable("archive-source", "", "ok 1;");
    build(&source);
    let archive = source.0.join("out/Foo-1.00.tar.gz");
    let archive = archive.to_str().unwrap();

    // Nothing here could be built, and no authoring environment is made.
    let project = Project::new("archive", PLAIN);
    assert_eq!(
        project.ok(&["test", "--archive", archive]),
        "PASS  perl-5.44.0  5.44.0"
    );
    assert!(!project.ok(&["status"]).contains("author"));

    let bad = project.0.join("bad.tar.gz");
    std::fs::write(&bad, "not an archive").unwrap();
    let err = project.fails(&["test", "--archive", bad.to_str().unwrap()]);
    assert!(err.contains("unpacking"), "{err}");
}

#[test]
#[ignore = "needs docker"]
fn dependencies_are_installed_only_when_asked_for_and_needed() {
    let project = testable(
        "deps",
        &format!("[test]\ninstall_dependencies = false\n{PLAIN}"),
        "ok 1;",
    );
    let err = project.fails(&["test"]);
    assert!(err.contains("Can't locate Convert/Base32.pm"), "{err}");
    assert!(!err.contains("installing dependencies"), "{err}");

    project.configure(&format!("[build]\nperl = '5.44.0'\n{PLAIN}"));
    let test = || {
        let out = project.run_in(&project.0, &["test"]);
        assert!(out.status.success(), "{out:?}");
        String::from_utf8(out.stderr).unwrap()
    };
    let first = test();
    assert!(
        first.contains("installing dependencies: Convert::Base32\n"),
        "{first}"
    );
    let second = test();
    assert!(!second.contains("perl-5.44.0: installing"), "{second}");

    // `cpan` modules are installed as well as the distribution's own.
    project.configure(
        "[build]\nperl = '5.44.0'\n[profile.x]\nperl = '5.44.0'\ncpan = ['Text::Glob']
post_test = [['perl', '-MText::Glob', '-e1']]",
    );
    test();
}

#[test]
#[ignore = "needs docker"]
fn modules_come_from_the_configured_mirror() {
    let toml = format!("[cpan]\nmirror = 'https://cpan.metacpan.org/'\n{PLAIN}");
    let project = Project::new("mirror", &toml);
    let install = |module: &str| {
        let args = ["exec", "--", "upt", "cpan", "install", "--no-test", module];
        let out = project.run_in(&project.0, &args);
        let stderr = String::from_utf8(out.stderr).unwrap();
        (out.status.success(), stderr)
    };
    let (ok, err) = install("Text::Glob");
    assert!(ok, "{err}");
    project.ok(&["exec", "--", "perl", "-MText::Glob", "-e1"]);
    // UPT says this only of a mirror's index.
    let (ok, err) = install("No::Such::Module::Here");
    assert!(
        !ok && err.contains("not in the mirror package index"),
        "{err}"
    );
}

/// Runs `test` with more arguments, and returns whether it passed and its messages.
fn test_with(project: &Project, args: &[&str]) -> (bool, String) {
    let out = project.run_in(&project.0, &[&["test"], args].concat());
    (out.status.success(), String::from_utf8(out.stderr).unwrap())
}

/// Every file in the project's caches, by path.
fn cached(project: &Project) -> Vec<PathBuf> {
    fn add(dir: &Path, found: &mut Vec<PathBuf>) {
        for entry in std::fs::read_dir(dir).into_iter().flatten() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                add(&path, found);
            } else {
                found.push(path);
            }
        }
    }
    let mut found = Vec::new();
    add(&project.cache().join("dependencies"), &mut found);
    found.sort();
    found
}

#[test]
#[ignore = "needs docker"]
fn installed_modules_outlive_the_container_until_cleaned() {
    let project = testable("cache", PLAIN, "ok 1;");
    let (ok, cold) = test_with(&project, &[]);
    assert!(ok && cold.contains("no cached modules"), "{cold}");
    assert!(cold.contains("installing dependencies: Convert::Base32\n"));
    assert!(cold.contains("cached the modules in"), "{cold}");
    let files = cached(&project);
    assert_eq!(files.len(), 1, "{files:?}");
    let shown = project.ok(&["cache"]);
    assert!(shown.starts_with(files[0].to_str().unwrap()), "{shown}");
    assert!(shown.contains("sha256"), "{shown}");

    // Nothing is installed again, and nothing is saved again.
    project.ok(&["stop-all"]);
    let (ok, warm) = test_with(&project, &[]);
    assert!(ok && warm.contains("using the modules in"), "{warm}");
    assert!(!warm.contains("installing dependencies"), "{warm}");
    assert!(!warm.contains("cached the modules in"), "{warm}");

    // What is tested is never from the cache.
    project.ok(&["stop-all"]);
    let test = "use Test::More tests => 1;\nuse Foo;\nok 0;\n";
    std::fs::write(project.0.join("t/foo.t"), test).unwrap();
    assert!(!test_with(&project, &[]).0);
    std::fs::write(project.0.join("t/foo.t"), test.replace("ok 0", "ok 1")).unwrap();

    // A cache can be left out, and one that is damaged is not used.
    project.ok(&["stop-all"]);
    let (ok, without) = test_with(&project, &["--no-cache"]);
    assert!(
        ok && without.contains("installing dependencies"),
        "{without}"
    );
    assert!(!without.contains("the modules in"), "{without}");
    project.ok(&["stop-all"]);
    let whole = std::fs::read(&files[0]).unwrap();
    std::fs::write(&files[0], &whole[..whole.len() / 2]).unwrap();
    let (ok, damaged) = test_with(&project, &[]);
    assert!(ok && damaged.contains("deleting"), "{damaged}");
    assert!(damaged.contains("installing dependencies"), "{damaged}");
    assert!(damaged.contains("cached the modules in"), "{damaged}");

    project.ok(&["clean", "--perl", "5.44.0"]);
    assert!(project.ok(&["status"]).starts_with("author "));
    assert_eq!(cached(&project), Vec::<PathBuf>::new());
    assert!(
        test_with(&project, &[])
            .1
            .contains("installing dependencies")
    );
    project.ok(&["clean-all"]);
    assert_eq!(project.ok(&["status"]), "");
    assert_eq!(cached(&project), Vec::<PathBuf>::new());
}

#[test]
#[ignore = "needs docker"]
fn a_cache_follows_changes_to_what_is_required() {
    let project = testable("cache-changes", PLAIN, "ok 1;");
    assert!(test_with(&project, &[]).0);
    let makefile = std::fs::read_to_string(project.0.join("Makefile.PL")).unwrap();
    let require = |modules: &str| {
        let text = makefile.replace("'Convert::Base32' => '0.02'", modules);
        std::fs::write(project.0.join("Makefile.PL"), text).unwrap();
        project.ok(&["stop-all"]);
        test_with(&project, &[])
    };

    // Only what is new is installed.
    let (ok, more) = require("'Convert::Base32' => '0.02', 'Text::Glob' => 0");
    assert!(ok && more.contains("using the modules in"), "{more}");
    assert!(more.contains("installing dependencies: Text::Glob\n"));
    assert!(more.contains("cached the modules in"), "{more}");

    // An installation that fails does not replace the cache.
    let before = std::fs::read(&cached(&project)[0]).unwrap();
    let (ok, failed) = require(
        "'Convert::Base32' => '0.02', 'Text::Glob' => 0, 'Number::Compare' => 0, \
         'No::Such::Module::Here' => 0",
    );
    assert!(
        !ok && failed.contains("installing dependencies failed"),
        "{failed}"
    );
    assert_eq!(std::fs::read(&cached(&project)[0]).unwrap(), before);

    // The tests still use a module that is no longer required. The cache must not
    // hide that.
    let (ok, less) = require("'Text::Glob' => 0");
    assert!(
        less.contains("no longer required: Convert::Base32\n"),
        "{less}"
    );
    assert!(
        !ok && less.contains("Can't locate Convert/Base32.pm"),
        "{less}"
    );
}

#[test]
#[ignore = "needs docker"]
fn only_what_cip2_installed_is_cached() {
    let project = testable("cache-manual", PLAIN, "ok 1;");
    let install = ["upt", "cpan", "install", "--no-test", "Text::Glob"];
    project.ok(&[&["exec", "--"], &install[..]].concat());
    let (ok, manual) = test_with(&project, &[]);
    assert!(ok && manual.contains("not caching"), "{manual}");
    assert_eq!(cached(&project), Vec::<PathBuf>::new());

    // Looking around changes nothing.
    project.ok(&["stop-all"]);
    project.ok(&["exec", "--", "perl", "-V"]);
    let (ok, looked) = test_with(&project, &[]);
    assert!(ok && looked.contains("cached the modules in"), "{looked}");

    // Nor is a cache used for another target, even with the same Perl.
    project.configure(
        "[build]\nperl = '5.44.0'\n[profile.share]\nperl = '5.44.0'\n\
         env.ALIEN_INSTALL_TYPE = 'share'\n[profile.system]\nperl = '5.44.0'\n\
         env.ALIEN_INSTALL_TYPE = 'system'",
    );
    for profile in ["share", "system"] {
        let (ok, err) = test_with(&project, &["--profile", profile]);
        assert!(ok && err.contains("no cached modules"), "{err}");
    }
    assert_eq!(cached(&project).len(), 3);
    project.ok(&["clean", "--profile", "share"]);
    assert_eq!(cached(&project).len(), 2);
}

#[test]
#[ignore = "needs docker"]
fn the_authoring_environment_has_its_own_cache() {
    let project = Project::new(
        "cache-author",
        "[build]\nperl = '5.44.0'
[hooks]\npre_build = [['upt', 'cpan', 'install', '--no-test', 'Convert::Base32']]",
    );
    write_module(&project, "1.00");
    std::fs::write(project.0.join("Makefile.PL"), MAKEFILE_PL).unwrap();
    let build = || {
        let out = project.run_in(&project.0, &["build", "--output", "out"]);
        assert!(out.status.success(), "{out:?}");
        String::from_utf8(out.stderr).unwrap()
    };
    let cold = build();
    assert!(cold.contains("author: cached the modules in"), "{cold}");
    project.ok(&["stop", "--author"]);
    let warm = build();
    assert!(warm.contains("author: using the modules in"), "{warm}");
    assert!(!warm.contains("cached the modules in"), "{warm}");
    project.ok(&["exec", "--author", "--", "perl", "-MConvert::Base32", "-e1"]);
}

#[test]
#[ignore = "needs docker"]
fn other_system_packages_need_another_cache() {
    // Nothing else uses an image with this package, so it can be replaced.
    let project = testable("cache-packages", "", "ok 1;");
    project.configure(
        "[build]\nperl = '5.44.0'\n[test]\npackages = ['hello']\n[matrix]\nperl = ['5.44.0']",
    );
    assert!(test_with(&project, &[]).0);
    let before = project.ok(&["cache"]);
    assert!(before.contains("sha256"), "{before}");
    let id = project.ok(&["exec", "--", "hostname"]);
    let docker = |args: &[&str]| {
        let out = Command::new("docker").args(args).output().unwrap();
        assert!(out.status.success(), "docker {args:?}: {out:?}");
        String::from_utf8(out.stdout).unwrap().trim().to_string()
    };
    let image = docker(&["container", "inspect", "--format", "{{.Config.Image}}", &id]);
    let tag = docker(&[
        "image",
        "inspect",
        "--format",
        "{{index .RepoTags 0}}",
        &image,
    ]);
    project.ok(&["stop-all"]);

    // The same recipe and base, built after a new version was released.
    let made = docker(&[
        "run",
        "--detach",
        "--user",
        "root",
        &tag,
        "sed",
        "-i",
        "/^Package: hello$/,/^$/s/^Version: .*/&+newer/",
        "/var/lib/dpkg/status",
    ]);
    docker(&["wait", &made]);
    docker(&["commit", "--change", "USER cip", &made, &tag]);
    docker(&["rm", &made]);
    let after = project.ok(&["cache"]);
    let (ok, err) = test_with(&project, &[]);
    project.ok(&["stop-all"]);
    docker(&["rmi", &tag]);
    assert!(after.contains("none yet"), "{before}\n{after}");
    assert!(ok && err.contains("no cached modules"), "{err}");
}

#[test]
#[ignore = "needs docker"]
fn modules_are_not_shared_with_runs_that_pass_variables() {
    let project = testable(
        "cache-passed",
        &format!(
            "{PLAIN}\n[hooks]\npost_test = [['sh', '-c', 'echo \"type=$ALIEN_INSTALL_TYPE\"']]"
        ),
        "ok 1;",
    );
    assert!(test_with(&project, &[]).0);
    let files = cached(&project);
    let saved = std::fs::read(&files[0]).unwrap();
    let passed = || {
        let out = project
            .command(&["test", "--pass-env", "ALIEN_INSTALL_TYPE"])
            .env("ALIEN_INSTALL_TYPE", "system")
            .output()
            .unwrap();
        let err = String::from_utf8(out.stderr).unwrap();
        assert!(out.status.success(), "{err}");
        assert!(err.contains("type=system"), "{err}");
        assert!(
            err.contains("installing dependencies: Convert::Base32\n"),
            "{err}"
        );
        assert!(!err.contains("the modules in"), "{err}");
        err
    };

    // Neither in a container that has modules, nor in a new one with a warm cache.
    assert!(passed().contains("--pass-env may have an effect"));
    assert!(passed().contains("--pass-env may have an effect"));
    project.ok(&["stop-all"]);
    passed();
    assert_eq!(cached(&project), files);
    assert_eq!(std::fs::read(&files[0]).unwrap(), saved);

    // Nor does a later run use what was installed with the variable.
    let (ok, after) = test_with(&project, &[]);
    assert!(ok && after.contains("for another configuration"), "{after}");
    assert!(
        after.contains("installing dependencies: Convert::Base32\n"),
        "{after}"
    );

    // A token has no such effect.
    let out = project
        .command(&["test", "--pass-env", "GITHUB_TOKEN"])
        .env("GITHUB_TOKEN", "not a real one")
        .output()
        .unwrap();
    let token = String::from_utf8(out.stderr).unwrap();
    assert!(out.status.success(), "{token}");
    assert!(!token.contains("installing"), "{token}");
}

#[test]
#[ignore = "needs docker"]
fn modules_that_were_installed_do_not_outlast_that_setting() {
    let project = testable("cache-opt-out", PLAIN, "ok 1;");
    let configure = |install: bool| {
        project.configure(&format!(
            "[build]\nperl = '5.44.0'\n[test]\ninstall_dependencies = {install}\n{PLAIN}"
        ));
    };
    assert!(test_with(&project, &[]).0);

    // First in the same container, then in a new one that could use the cache.
    configure(false);
    let (ok, kept) = test_with(&project, &[]);
    assert!(kept.contains("for another configuration"), "{kept}");
    assert!(
        !ok && kept.contains("Can't locate Convert/Base32.pm"),
        "{kept}"
    );
    project.ok(&["stop-all"]);
    let (ok, new) = test_with(&project, &[]);
    assert!(new.contains("no cached modules"), "{new}");
    assert!(
        !ok && new.contains("Can't locate Convert/Base32.pm"),
        "{new}"
    );

    configure(true);
    let (ok, again) = test_with(&project, &[]);
    assert!(ok && again.contains("installing dependencies"), "{again}");
}

#[test]
#[ignore = "needs docker"]
fn concurrent_runs_install_and_save_one_at_a_time() {
    let project = testable("cache-concurrent", PLAIN, "ok 1;");
    let start = || {
        project
            .command(&["test"])
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap()
    };
    let runs: Vec<Child> = (0..3).map(|_| start()).collect();
    let errs: Vec<String> = runs
        .into_iter()
        .map(|run| {
            let out = run.wait_with_output().unwrap();
            let err = String::from_utf8(out.stderr).unwrap();
            assert!(out.status.success(), "{err}");
            err
        })
        .collect();
    let count = |what: &str| errs.iter().filter(|err| err.contains(what)).count();
    assert!(count("waiting for another command") >= 2, "{errs:?}");
    assert_eq!(count("installing dependencies"), 1, "{errs:?}");
    assert_eq!(count("cached the modules in"), 1, "{errs:?}");
    assert_eq!(count("not caching"), 0, "{errs:?}");
    assert_eq!(cached(&project).len(), 1);

    project.ok(&["stop-all"]);
    let (ok, warm) = test_with(&project, &[]);
    assert!(ok && warm.contains("using the modules in"), "{warm}");
    assert!(!warm.contains("installing dependencies"), "{warm}");
}

/// Leaves a command running in the environment. Returns once it runs.
fn open_session(project: &Project) -> Child {
    let mut child = project
        .command(&["exec", "--", "sh", "-c", "echo up; exec sleep 300"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut up = [0; 3];
    let out = child.stdout.as_mut().unwrap();
    std::io::Read::read_exact(out, &mut up).unwrap();
    child
}

#[test]
#[ignore = "needs docker"]
fn modules_are_not_removed_while_another_command_could_use_them() {
    let project = testable("cache-in-use", PLAIN, "ok 1;");
    assert!(test_with(&project, &[]).0);
    project.ok(&["stop-all"]);
    let makefile = std::fs::read_to_string(project.0.join("Makefile.PL")).unwrap();
    let without = makefile.replace(", 'Convert::Base32' => '0.02'", "");
    assert_ne!(makefile, without);
    std::fs::write(project.0.join("Makefile.PL"), without).unwrap();

    // This has the modules from the cache.
    let mut session = open_session(&project);
    let (ok, err) = test_with(&project, &[]);
    let present = ["exec", "--", "perl", "-MConvert::Base32", "-e1"];
    let kept = project.run_in(&project.0, &present).status.success();
    project.ok(&["stop-all"]);
    let _ = session.kill();
    let _ = session.wait();
    assert!(
        !ok && err.contains("no longer required: Convert::Base32;"),
        "{err}"
    );
    assert!(err.contains("close that first"), "{err}");
    assert!(kept, "{err}");

    // Without it, they are removed, and the test finds that one is missing.
    let (ok, err) = test_with(&project, &[]);
    assert!(
        !ok && err.contains("Can't locate Convert/Base32.pm"),
        "{err}"
    );
}

#[test]
#[ignore = "needs docker"]
fn modules_are_not_saved_if_system_packages_change_meanwhile() {
    let project = Project::new(
        "cache-meanwhile",
        "[build]\nperl = '5.44.0'
[hooks]\npre_build = [
  ['upt', 'cpan', 'install', '--no-test', 'Convert::Base32'],
  ['sh', '-c', 'touch /work/ready; until [ -e /work/go ]; do sleep 0.1; done'],
]",
    );
    write_module(&project, "1.00");
    std::fs::write(project.0.join("Makefile.PL"), MAKEFILE_PL).unwrap();
    let build = |args: &[&str]| {
        let out = project.run_in(&project.0, &[&["build", "--output", "out"], args].concat());
        assert!(out.status.success(), "{out:?}");
        String::from_utf8(out.stderr).unwrap()
    };
    let id = project.ok(&["exec", "--author", "--", "hostname"]);

    let running = project
        .command(&["build", "--output", "out"])
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);
    while !project.0.join("ready").exists() {
        assert!(std::time::Instant::now() < deadline, "the hook did not run");
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    let edit = "0,/^Version: /s/^Version: .*/&+newer/";
    let changed = Command::new("docker")
        .args(["exec", "--user", "root", &id, "sed", "-i", edit])
        .arg("/var/lib/dpkg/status")
        .output()
        .unwrap();
    std::fs::write(project.0.join("go"), "").unwrap();
    let out = running.wait_with_output().unwrap();
    assert!(changed.status.success(), "{changed:?}");
    let err = String::from_utf8(out.stderr).unwrap();
    assert!(out.status.success(), "{err}");
    assert!(
        err.contains("as the system packages changed in the meantime"),
        "{err}"
    );
    assert_eq!(cached(&project), Vec::<PathBuf>::new());

    // Nor does the next build in this container use them.
    assert!(build(&[]).contains("for another configuration"));
    // A new one has the packages of the image again.
    project.ok(&["clean", "--author"]);
    assert!(build(&[]).contains("author: cached the modules in"));
}

#[test]
#[ignore = "needs docker"]
fn commands_with_different_caches_still_wait_for_each_other() {
    let project = testable("cache-two", PLAIN, "ok 1;");
    let runs = ["one", "two"].map(|name| {
        project
            .command(&["test"])
            .env("UPT_CIP2_CACHE_DIR", project.cache().join(name))
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap()
    });
    let errs = runs.map(|run| {
        let out = run.wait_with_output().unwrap();
        let err = String::from_utf8(out.stderr).unwrap();
        assert!(out.status.success(), "{err}");
        err
    });
    let count = |what: &str| errs.iter().filter(|err| err.contains(what)).count();
    assert!(count("waiting for another command") >= 1, "{errs:?}");
    assert_eq!(count("installing dependencies"), 1, "{errs:?}");
    assert_eq!(count("not caching"), 0, "{errs:?}");
}

#[test]
#[ignore = "needs docker"]
fn modules_are_not_saved_while_another_command_could_change_them() {
    let project = testable("cache-session", PLAIN, "ok 1;");
    let refused = "not caching the installed modules, as another command is running";

    // Both an open command and what is left of one that was killed.
    for killed in [false, true] {
        let mut session = open_session(&project);
        if killed {
            session.kill().unwrap();
            session.wait().unwrap();
        }
        let (ok, err) = test_with(&project, &[]);
        assert!(ok && err.contains(refused), "{err}");
        assert_eq!(cached(&project), Vec::<PathBuf>::new());
        // It does not keep the environment from being removed.
        project.ok(&["stop-all"]);
        let _ = session.kill();
        let _ = session.wait();
    }
    let (ok, err) = test_with(&project, &[]);
    assert!(ok && err.contains("cached the modules in"), "{err}");
}

/// A `PATH` with a `docker` that first looks for its arguments in these cases of a
/// shell's `case`.
fn intercept_docker(project: &Project, cases: &str) -> String {
    let real = Command::new("sh")
        .args(["-c", "command -v docker"])
        .output()
        .unwrap();
    let real = String::from_utf8(real.stdout).unwrap();
    let dir = project.cache().join("bin");
    std::fs::create_dir_all(&dir).unwrap();
    let script = format!(
        "#!/bin/sh\ncase \" $* \" in {cases} esac\nexec {} \"$@\"\n",
        real.trim()
    );
    std::fs::write(dir.join("docker"), script).unwrap();
    let executable = Command::new("chmod")
        .arg("+x")
        .arg(dir.join("docker"))
        .status();
    assert!(executable.unwrap().success());
    format!("{}:{}", dir.display(), std::env::var("PATH").unwrap())
}

fn wait_for(file: &Path) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);
    while !file.exists() {
        assert!(std::time::Instant::now() < deadline, "no {file:?}");
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
}

#[test]
#[ignore = "needs docker"]
fn only_one_command_starts_an_environment_that_cache_created() {
    let project = testable("cache-start", PLAIN, "ok 1;");
    assert!(test_with(&project, &[]).0);
    project.ok(&["stop", "--perl", "5.44.0"]);

    // `cache` stays at listing the packages of the image, which it does once there is
    // a container. Restoring the modules takes a while.
    let (listing, go) = (project.cache().join("listing"), project.cache().join("go"));
    let path = intercept_docker(
        &project,
        &format!(
            "*' run --rm '*dpkg-query*) touch '{}'; until [ -e '{}' ]; do sleep 0.1; done;;
             *' --interactive '*restore.XXXX*) sleep 3;;",
            listing.display(),
            go.display()
        ),
    );
    let start = |args: &[&str]| {
        project
            .command(args)
            .env("PATH", &path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap()
    };
    let lookup = start(&["cache"]);
    wait_for(&listing);
    assert!(project.ok(&["status"]).contains("created"));
    let present = ["exec", "--", "perl", "-MConvert::Base32", "-e1"];
    let users = [start(&present), start(&present), start(&["test"])];
    let outs = users.map(|user| user.wait_with_output().unwrap());
    std::fs::write(&go, "").unwrap();
    assert!(lookup.wait_with_output().unwrap().status.success());

    let mut restored = 0;
    for out in outs {
        let err = String::from_utf8(out.stderr).unwrap();
        assert!(out.status.success(), "{err}");
        assert!(!err.contains("perl-5.44.0: installing"), "{err}");
        restored += err.matches("perl-5.44.0: using the modules in").count();
    }
    assert_eq!(restored, 1);
}

#[test]
#[ignore = "needs docker"]
fn a_first_start_that_was_killed_is_done_again() {
    let project = testable("cache-killed", PLAIN, "ok 1;");
    assert!(test_with(&project, &[]).0);
    project.ok(&["stop-all"]);
    let restoring = project.cache().join("restoring");
    let path = intercept_docker(
        &project,
        &format!(
            "*' --interactive '*restore.XXXX*) touch '{}'; exec sleep 5;;",
            restoring.display()
        ),
    );
    let mut killed = project
        .command(&["exec", "--", "true"])
        .env("PATH", path)
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    wait_for(&restoring);
    killed.kill().unwrap();
    killed.wait().unwrap();
    assert!(project.ok(&["status"]).ends_with("running"));
    project.ok(&["exec", "--", "perl", "-MConvert::Base32", "-e1"]);
    let (ok, err) = test_with(&project, &[]);
    assert!(ok && !err.contains("perl-5.44.0: installing"), "{err}");
}

#[test]
#[ignore = "needs docker"]
fn an_environment_from_before_there_were_toolchains_is_still_cached() {
    let project = testable("cache-older", PLAIN, "ok 1;");
    project.ok(&["exec", "--", "rm", "/home/cip/.upt-cip2/toolchains"]);
    let (ok, err) = test_with(&project, &[]);
    assert!(
        ok && err.contains("perl-5.44.0: cached the modules in"),
        "{err}"
    );
}

#[test]
#[ignore = "needs docker"]
fn modules_are_installed_again_after_toolchains_were_changed() {
    let project = testable(
        "toolchains-reused",
        &format!("[test.toolchains]\nrust = '1.85.1'\n{PLAIN}"),
        "ok 1;",
    );
    let (ok, err) = test_with(&project, &[]);
    assert!(ok && err.contains("cached the modules in"), "{err}");
    let before = std::fs::read(&cached(&project)[0]).unwrap();
    let again = "installing everything again, as something changed the toolchains";

    // Both for modules that were installed here and for those from the cache.
    for change in [
        "echo '[build]' > ~/.cargo/config.toml",
        "echo >> \"$(rustup which rustc)\"",
    ] {
        project.ok(&["exec", "--", "sh", "-c", change]);
        let (ok, err) = test_with(&project, &[]);
        assert!(ok && err.contains(again), "{change}: {err}");
        assert!(err.contains("installing dependencies: Convert::Base32"));
        assert!(err.contains("not caching"), "{change}: {err}");

        // Those are for the toolchains as they are now, so they can stay.
        let (ok, err) = test_with(&project, &[]);
        assert!(ok && !err.contains("installing"), "{change}: {err}");
        assert!(err.contains("not caching"), "{change}: {err}");

        // The cache is still the one for toolchains that were not changed.
        assert_eq!(cached(&project).len(), 1, "{change}");
        assert_eq!(std::fs::read(&cached(&project)[0]).unwrap(), before);
        project.ok(&["stop-all"]);
        let (ok, err) = test_with(&project, &[]);
        assert!(ok && err.contains("using the modules in"), "{err}");
        assert!(!err.contains("installing"), "{change}: {err}");
    }
}

/// Compiles and runs a program with each toolchain, in a new directory. Both a
/// `rust-toolchain.toml` and a `go.mod` ask for a version that is not there.
const COMPILE: &str = r#"
set -e
cd "$(mktemp -d)"
export ZIG_GLOBAL_CACHE_DIR=$PWD/zig-cache
printf '[toolchain]\nchannel = "1.70.0"\n' > rust-toolchain.toml
printf 'fn main() {\n    println!("rust works");\n}\n' > a.rs
rustc a.rs
./a
cargo --version
rustfmt --check a.rs
printf 'module a\ngo 1.20\ntoolchain go1.99.0\n' > go.mod
printf 'package main\nfunc main() { println("go works") }\n' > a.go
go run . 2>&1
echo 'int puts(const char *); int main(void) { return puts("zig works") < 0; }' > a.c
zig cc -o z a.c
./z
for tool in rustc go zig; do command -v "$tool"; done
"#;

fn compile(project: &Project, target: &[&str]) {
    let args = [&["exec"], target, &["--", "sh", "-c", COMPILE]].concat();
    let out = project.ok(&args);
    for want in [
        "rust works",
        "cargo 1.85.1 ",
        "go works",
        "zig works",
        "/home/cip/.cargo/bin/rustc\n/opt/cip2/go/bin/go\n/opt/cip2/zig/zig",
    ] {
        assert!(out.contains(want), "{want}: {out}");
    }
}

#[test]
#[ignore = "needs docker"]
fn toolchains_compile_in_the_test_and_authoring_environments() {
    let toolchains = "rust = '1.85.1'\ngo = '1.26'\nzig = '0.14.1'";
    let hook = "['sh', '-c', 'go version; rustc --version; zig version']";
    let project = testable(
        "toolchains",
        &format!(
            "[build.toolchains]\n{toolchains}\n[test.toolchains]\n{toolchains}\n{PLAIN}\n\
             [hooks]\npre_build = [{hook}]\npost_test = [{hook}]"
        ),
        "ok 1;",
    );
    // The distribution's own configuration can use them, so its prerequisites can.
    let makefile = std::fs::read_to_string(project.0.join("Makefile.PL")).unwrap();
    let makefile = format!("system('go', 'version') and die;\n{makefile}");
    std::fs::write(project.0.join("Makefile.PL"), makefile).unwrap();

    let shown = project.ok(&["show"]);
    assert!(
        shown.contains("go 1.26, rust 1.85.1, zig 0.14.1"),
        "{shown}"
    );
    assert!(!shown.contains("installed:"), "{shown}");
    let (ok, err) = test_with(&project, &[]);
    assert!(ok, "{err}");
    // Once for both environments, which have the same version then.
    assert_eq!(
        err.matches("upt-cip2: go 1.26 is 1.26.").count(),
        2,
        "{err}"
    );
    for id in ["author", "perl-5.44.0"] {
        assert!(
            err.contains(&format!("upt-cip2: {id}: with go 1.26.")),
            "{err}"
        );
    }
    compile(&project, &[]);
    compile(&project, &["--author"]);

    // What is installed, also for one that was asked for by series.
    for shown in [project.ok(&["show"]), project.ok(&["status"])] {
        assert!(shown.contains("rust 1.85.1, zig 0.14.1"), "{shown}");
        assert!(shown.contains("go 1.26."), "{shown}");
    }
    let json: serde_json::Value = serde_json::from_str(&project.ok(&["show", "--json"])).unwrap();
    assert_eq!(json["toolchains"]["go"], "1.26");
    let installed = json["installed_toolchains"]["go"].as_str().unwrap();
    assert!(installed.starts_with("1.26."), "{json}");

    // The environment keeps them, and refuses to be used for others.
    let (ok, again) = test_with(&project, &[]);
    assert!(ok && !again.contains("go 1.26 is"), "{again}");
    project.configure(&format!("[test.toolchains]\ngo = '1.25'\n{PLAIN}"));
    let err = project.fails(&["exec", "--", "true"]);
    assert!(err.contains("different configuration"), "{err}");
}

#[test]
#[ignore = "needs docker"]
fn toolchains_are_native_in_a_32_bit_environment() {
    let _tag = BaseTag::new("5.44.0-debug32", DEBUG32);
    let project = Project::new(
        "toolchains32",
        "[profile.x]\nperl = '5.44.0'\narch = 'i686'\ndebug = true\n\
         toolchains = { rust = '1.85.1', go = '1.26', zig = '0.14.1' }",
    );
    compile(&project, &[]);
    let out = project.ok(&["exec", "--", "sh", "-c", "go version; rustc -vV; zig env"]);
    assert!(out.contains("linux/386"), "{out}");
    assert!(out.contains("host: i686-unknown-linux-gnu"), "{out}");
}

#[test]
#[ignore = "needs docker"]
fn an_environment_has_the_toolchains_that_its_cache_was_looked_up_for() {
    let project = testable(
        "toolchains-moved",
        &format!("[test.toolchains]\ngo = '1.26'\n{PLAIN}"),
        "ok 1;",
    );
    // From now on, the index can have only one other release, which does not exist.
    let index = serde_json::json!([{
        "version": "go1.26.999", "stable": true, "files": [{
            "filename": "go1.26.999.linux-amd64.tar.gz", "os": "linux", "arch": "amd64",
            "sha256": "0".repeat(64), "kind": "archive",
        }],
    }]);
    let file = project.cache().join("index");
    std::fs::create_dir_all(project.cache()).unwrap();
    std::fs::write(&file, index.to_string()).unwrap();
    let serve = format!("*' curl '*) exec cat '{}';;", file.display());
    let path = intercept_docker(&project, &serve);
    let moved = |args: &[&str]| {
        let out = project.command(args).env("PATH", &path).output().unwrap();
        let err = String::from_utf8(out.stderr).unwrap();
        (String::from_utf8(out.stdout).unwrap(), err)
    };

    let before = project.ok(&["cache", "--json"]);
    assert!(project.ok(&["status"]).ends_with("created"));
    let entry: serde_json::Value = serde_json::from_str(&before).unwrap();
    let (_, err) = moved(&["test"]);
    assert!(!err.contains("1.26.999"), "{err}");
    assert!(err.contains("no cached modules"), "{err}");
    let file = PathBuf::from(entry["path"].as_str().unwrap());
    assert_eq!(cached(&project), [file]);
    assert_eq!(moved(&["cache", "--json"]).0.trim(), before);

    // A cache that is put there before the first start is used.
    project.ok(&["stop-all"]);
    project.ok(&["cache"]);
    let (_, err) = moved(&["test"]);
    assert!(err.contains("using the modules in"), "{err}");
    assert!(!err.contains("installing dependencies"), "{err}");

    // The next environment does see the other release.
    project.ok(&["stop-all"]);
    let (_, err) = moved(&["cache"]);
    assert!(err.contains("go 1.26 is 1.26.999"), "{err}");
}

#[test]
#[ignore = "needs docker"]
fn modules_are_not_saved_after_toolchains_were_changed() {
    let toolchains = "rust = '1.85.1'\ngo = '1.26'\nzig = '0.14.1'";
    let project = testable(
        "toolchains-changed",
        &format!("[test.toolchains]\n{toolchains}\n{PLAIN}"),
        "ok 1;",
    );
    let refused = "as something changed the toolchains or their configuration";
    for change in [
        "echo >> \"$(rustup which rustc)\"",
        "cp ~/.cargo/bin/rustup ~/.cargo/bin/new; mv ~/.cargo/bin/new ~/.cargo/bin/rustc",
        "echo '[build]' > ~/.cargo/config.toml",
        "go env -w GOFLAGS=-trimpath",
    ] {
        project.ok(&["exec", "--", "sh", "-c", change]);
        let (ok, err) = test_with(&project, &[]);
        assert!(ok && err.contains(refused), "{change}: {err}");
        assert_eq!(cached(&project), Vec::<PathBuf>::new(), "{change}");
        project.ok(&["stop-all"]);
    }

    // Other things that they keep, and a restart, do not matter.
    project.ok(&["exec", "--", "sh", "-c", COMPILE]);
    let other =
        "mkdir -p ~/.cargo/registry && touch ~/.cargo/registry/x && rustup set profile default";
    project.ok(&["exec", "--", "sh", "-c", other]);
    let id = project.ok(&["exec", "--", "hostname"]);
    let stopped = Command::new("docker")
        .args(["stop", "-t", "1", &id])
        .output()
        .unwrap();
    assert!(stopped.status.success());
    let (ok, err) = test_with(&project, &[]);
    assert!(ok && err.contains("cached the modules in"), "{err}");
}

#[test]
#[ignore = "needs docker"]
fn modules_are_not_saved_if_installing_them_changes_a_toolchain() {
    let project = Project::new(
        "toolchains-hook",
        "[build]\nperl = '5.44.0'\ntoolchains.rust = '1.85.1'
[hooks]\npre_build = [
  ['upt', 'cpan', 'install', '--no-test', 'Convert::Base32'],
  ['sh', '-c', 'echo >> \"$(rustup which rustc)\"'],
]",
    );
    write_module(&project, "1.00");
    std::fs::write(project.0.join("Makefile.PL"), MAKEFILE_PL).unwrap();
    let out = project.run_in(&project.0, &["build", "--output", "out"]);
    let err = String::from_utf8(out.stderr).unwrap();
    assert!(out.status.success(), "{err}");
    assert!(err.contains("something changed the toolchains"), "{err}");
    assert_eq!(cached(&project), Vec::<PathBuf>::new());
}

#[test]
#[ignore = "needs docker"]
fn a_toolchain_that_does_not_exist_leaves_nothing_behind() {
    for (toolchain, want) in [
        ("go = '1.26.999'", "there is no Go release for '1.26.999'"),
        ("zig = '0.14.99'", "there is no Zig release for '0.14.99'"),
        ("rust = '1.85.99'", "docker build failed"),
        ("rust = '1.999'", "there may be no Rust release for '1.999'"),
    ] {
        let project = Project::new(
            "no-toolchain",
            &format!("[test.toolchains]\n{toolchain}\n{PLAIN}"),
        );
        let err = project.fails(&["exec", "--", "true"]);
        assert!(err.contains(want), "{err}");
        assert_eq!(project.ok(&["status"]), "");
    }
}

#[test]
#[ignore = "needs docker"]
fn a_passed_variable_reaches_the_tests_and_is_not_kept() {
    let project = testable(
        "pass-env",
        &format!("{PLAIN}\n[hooks]\npost_test = [['sh', '-c', 'test \"$SECRET\" = hush']]"),
        "is $ENV{SECRET}, 'hush';",
    );
    let out = project
        .command(&["test", "--pass-env", "SECRET"])
        .env("SECRET", "hush")
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{stderr}");
    let env = project.ok(&["exec", "--", "env"]);
    assert!(env.contains("PATH=") && !env.contains("SECRET"), "{env}");
}

#[test]
#[ignore = "needs docker"]
fn an_unsupported_perl_is_a_failure_even_without_installing_dependencies() {
    let project = testable("old-perl", "", "ok 1;");
    // Nothing else is missing, so that only the Perl version can fail.
    let makefile = "use ExtUtils::MakeMaker;
WriteMakefile(NAME => 'Foo', VERSION_FROM => 'lib/Foo.pm', MIN_PERL_VERSION => '5.010');";
    std::fs::write(project.0.join("Makefile.PL"), makefile).unwrap();
    std::fs::write(project.0.join("t/foo.t"), "print qq{1..1\\nok 1\\n};").unwrap();
    for install in [true, false] {
        project.configure(&format!(
            "[build]\nperl = '5.44.0'\n[test]\ninstall_dependencies = {install}
[matrix]\nperl = ['5.8.4', '5.44.0']"
        ));
        let out = project.run_in(&project.0, &["test", "--all"]);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            "FAIL  perl-5.8.4   5.8.4\nPASS  perl-5.44.0  5.44.0\n",
            "install_dependencies = {install}: {stderr}"
        );
        assert!(
            stderr.contains("the distribution requires Perl 5.010, and this is 5.8.4"),
            "{stderr}"
        );
    }
}

#[test]
#[cfg(unix)]
#[ignore = "needs docker"]
fn an_archive_cannot_redirect_the_test_to_the_checkout() {
    let project = testable("symlink", PLAIN, "ok 1;");
    let files = || {
        let out = Command::new("find").arg(&project.0).output().unwrap();
        let mut files: Vec<_> = out.stdout.split(|b| *b == b'\n').map(Vec::from).collect();
        files.sort();
        files
    };
    let scratch = project.0.join("scratch");
    std::fs::create_dir_all(scratch.join("Foo-1.00")).unwrap();
    std::os::unix::fs::symlink("/work", scratch.join("link")).unwrap();
    std::os::unix::fs::symlink("Foo-1.00", scratch.join("alias")).unwrap();
    let archive = project.0.join("bad.tar.gz");
    std::fs::write(&archive, "").unwrap();
    let before = files();
    for entries in [&["link"][..], &["Foo-1.00", "alias"], &["Foo-1.00", "link"]] {
        let status = Command::new("tar")
            .arg("-czf")
            .arg(&archive)
            .arg("-C")
            .arg(&scratch)
            .args(entries)
            .status()
            .unwrap();
        assert!(status.success());
        let err = project.fails(&["test", "--archive", archive.to_str().unwrap()]);
        // Before the assertion on the message: this is what matters.
        assert_eq!(files(), before, "{entries:?} changed the checkout: {err}");
        assert!(
            err.contains("the archive does not contain exactly one directory"),
            "{entries:?}: {err}"
        );
    }
    let left = project.ok(&[
        "exec",
        "--",
        "sh",
        "-c",
        "ls -d ~/test.* 2> /dev/null | wc -l",
    ]);
    assert_eq!(left, "0");
}
