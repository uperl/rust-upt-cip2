//! Resolving configured and requested targets into concrete ones.

use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Result, anyhow, bail};
use serde::Serialize;

use crate::config::{Arch, BuildType, Config, Hook, Profile};
use crate::perl::{Release, Selector};
use crate::toolchain::Toolchains;

/// First stable series whose `Configure` supports quadmath.
const QUADMATH_MINOR: u32 = 22;

/// Starts the identity of every plain Perl target. No profile may use it: any
/// plain Perl can be requested, so checking only the matrix is not enough.
const PERL_ID_PREFIX: &str = "perl-";

/// The identity of the authoring environment, also closed to profiles.
pub const AUTHOR_ID: &str = "author";

/// Variables that CIP2 sets to provide the target's Perl, its modules and UPT.
/// A project cannot override them. Others, such as `PERL5OPT`, are the
/// project's to use, provided that Perl and UPT still work.
const PROVISIONED_ENV: &[&str] = &[
    "HOME",
    "PATH",
    "PERL5LIB",
    "PERL_MB_OPT",
    "PERL_MM_OPT",
    "XDG_CONFIG_HOME",
];

/// Check that a variable can be passed to a target from CIP2's own environment.
fn check_passed_env(name: &str) -> Result<()> {
    if name.is_empty() || name.contains('=') {
        bail!("invalid environment variable name {name:?}");
    }
    if PROVISIONED_ENV.contains(&name) {
        bail!("{name} is set by CIP2 to provide Perl and UPT, and cannot be passed");
    }
    // Docker would leave it out without saying so.
    if std::env::var_os(name).is_none() {
        bail!("{name} is not set, so it cannot be passed");
    }
    Ok(())
}

/// One fully resolved test target.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Target {
    /// Stable job identity: the profile name, or `perl-<selector>`. It is built
    /// from the selector rather than the release, so that a new Perl release
    /// does not rename a job.
    pub id: String,
    pub profile: Option<String>,
    pub perl: PerlTarget,
    /// `None` leaves the choice to the backend: its native architecture.
    pub arch: Option<Arch>,
    pub install_dependencies: bool,
    pub env: BTreeMap<String, String>,
    pub packages: Vec<String>,
    pub cpan: Vec<String>,
    /// Compilers from upstream, as they were asked for. What that means is found out
    /// when the target's environment is created.
    #[serde(skip_serializing_if = "Toolchains::is_empty")]
    pub toolchains: Toolchains,
    /// The CPAN mirror that modules come from, if not from MetaCPAN.
    pub cpan_mirror: Option<String>,
    pub post_test: Vec<Hook>,
    /// Hooks that can install modules, in the authoring environment.
    #[serde(skip)]
    pub pre_build: Vec<Hook>,
    /// Whether modules are installed for Dist::Zilla, rather than for a
    /// distribution being tested.
    #[serde(skip)]
    pub dist_zilla: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PerlTarget {
    pub selector: Selector,
    pub release: Release,
    pub threads: bool,
    pub debug: bool,
    pub longdouble: bool,
    pub quadmath: bool,
}

impl Target {
    /// The command line option that selects this target.
    pub fn option(&self) -> String {
        match &self.profile {
            Some(name) => format!("--profile {name}"),
            None if self.id == AUTHOR_ID => "--author".to_string(),
            None => format!("--perl {}", self.perl.selector),
        }
    }
}

impl PerlTarget {
    /// The non-default build options, by their configuration names.
    pub fn options(&self) -> Vec<&'static str> {
        [
            ("threads", self.threads),
            ("debug", self.debug),
            ("longdouble", self.longdouble),
            ("quadmath", self.quadmath),
        ]
        .into_iter()
        .filter_map(|(name, on)| on.then_some(name))
        .collect()
    }
}

/// Expand the whole configuration: matrix entries in the order they are
/// written, then profiles by name. Reports every problem, not just the first.
pub fn expand(config: &Config) -> Result<Vec<Target>> {
    let mut targets = Vec::new();
    let mut problems = Vec::new();

    let entries = config
        .matrix
        .perl
        .iter()
        .map(|&perl| for_perl(config, perl));
    let profiles = config
        .profile
        .iter()
        .map(|(name, profile)| for_profile(config, name, profile));
    for result in entries.chain(profiles) {
        match result {
            Ok(target) => targets.push(target),
            Err(found) => problems.extend(found),
        }
    }

    let mut seen = BTreeSet::new();
    for target in &targets {
        if !seen.insert(&target.id) {
            problems.push(format!("more than one target is named '{}'", target.id));
        }
    }

    match problems.as_slice() {
        [] => Ok(targets),
        [problem] => Err(anyhow!("{problem}")),
        _ => bail!("{} problems:\n  {}", problems.len(), problems.join("\n  ")),
    }
}

/// Check that a variable can be passed to all of these targets.
pub fn check_passed_env_for(targets: &[Target], name: &str) -> Result<()> {
    check_passed_env(name)?;
    match targets
        .iter()
        .find(|target| target.toolchains.reserve(name))
    {
        Some(target) => bail!(
            "{name} would select another toolchain than `toolchains` does for '{}'",
            target.id
        ),
        None => Ok(()),
    }
}

/// The identity of the target for a plain Perl.
pub fn perl_id(perl: Selector) -> String {
    format!("{PERL_ID_PREFIX}{perl}")
}

/// The target for a plain Perl, whether or not it is in the matrix.
pub fn for_perl(config: &Config, perl: Selector) -> Result<Target, Vec<String>> {
    plain(config, perl_id(perl), perl)
}

/// The environment the distribution is built in. It is not a test target, so
/// the test settings do not apply to it.
pub fn author(config: &Config, kind: BuildType) -> Result<Target, String> {
    let perl = config.build.perl.unwrap_or_else(Selector::latest_stable);
    let mut target = plain(config, AUTHOR_ID.to_string(), perl)
        .map_err(|problems| format!("build.perl: {}", problems.join("; ")))?;
    target.install_dependencies = false;
    target.dist_zilla = kind == BuildType::DistZilla;
    // Author tools commonly need Git, and the images do not have it.
    target.packages = vec!["git".to_string()];
    target.cpan.clear();
    target.toolchains = config.build.toolchains.clone();
    target.post_test.clear();
    target.pre_build = config.hooks.pre_build.clone();
    Ok(target)
}

fn plain(config: &Config, id: String, perl: Selector) -> Result<Target, Vec<String>> {
    let profile = Profile {
        perl,
        arch: None,
        threads: false,
        debug: false,
        longdouble: false,
        quadmath: false,
        env: BTreeMap::new(),
        packages: Vec::new(),
        cpan: Vec::new(),
        toolchains: Toolchains::default(),
        post_test: Vec::new(),
    };
    let mut target = resolve(config, id, &profile)?;
    target.profile = None;
    Ok(target)
}

fn for_profile(config: &Config, name: &str, profile: &Profile) -> Result<Target, Vec<String>> {
    let mut problems = Vec::new();
    if name.starts_with(PERL_ID_PREFIX) {
        problems.push(format!(
            "names starting with '{PERL_ID_PREFIX}' are reserved for plain Perl targets"
        ));
    }
    if name == AUTHOR_ID {
        problems.push("this name is reserved for the authoring environment".to_string());
    }
    let target = resolve(config, name.to_string(), profile)
        .map_err(|found| problems.extend(found))
        .ok();
    target.filter(|_| problems.is_empty()).ok_or_else(|| {
        problems
            .into_iter()
            .map(|problem| format!("profile '{name}': {problem}"))
            .collect()
    })
}

fn resolve(config: &Config, id: String, profile: &Profile) -> Result<Target, Vec<String>> {
    let mut problems = Vec::new();

    if !valid_id(&id) {
        problems.push(
            "the name must start with a letter or digit and contain only \
             letters, digits, '.', '_' and '-'"
                .to_string(),
        );
    }
    if profile.longdouble && profile.quadmath {
        problems.push("longdouble and quadmath cannot be combined".to_string());
    }
    let toolchains = config.test.toolchains.with(&profile.toolchains);
    for (name, value) in &profile.env {
        if name.is_empty() || name.contains(['=', '\0']) {
            problems.push(format!("invalid environment variable name {name:?}"));
        }
        if PROVISIONED_ENV.contains(&name.as_str()) {
            problems.push(format!(
                "env.{name} is set by CIP2 to provide Perl and UPT, and cannot be overridden"
            ));
        }
        if toolchains.reserve(name) {
            problems.push(format!(
                "env.{name} would select another toolchain than `toolchains` does"
            ));
        }
        if value.contains('\0') {
            problems.push(format!("the value of env.{name} contains a NUL character"));
        }
    }
    for (setting, values) in [("packages", &profile.packages), ("cpan", &profile.cpan)] {
        if values.iter().any(|value| value.contains('\0')) {
            problems.push(format!("{setting} contains a NUL character"));
        }
    }

    let release = profile
        .perl
        .resolve()
        .map_err(|problem| problems.push(problem))
        .ok();
    if let Some(release) = release
        && profile.quadmath
        && release.minor < QUADMATH_MINOR
    {
        problems.push(format!(
            "quadmath needs Perl 5.{QUADMATH_MINOR} or newer, not {release}"
        ));
    }

    let Some(release) = release.filter(|_| problems.is_empty()) else {
        return Err(problems);
    };
    Ok(Target {
        profile: Some(id.clone()),
        id,
        perl: PerlTarget {
            selector: profile.perl,
            release,
            threads: profile.threads,
            debug: profile.debug,
            longdouble: profile.longdouble,
            quadmath: profile.quadmath,
        },
        arch: profile.arch,
        install_dependencies: config.test.install_dependencies,
        env: profile.env.clone(),
        packages: combine(&config.test.packages, &profile.packages),
        cpan: combine(&config.test.cpan, &profile.cpan),
        toolchains,
        cpan_mirror: config.cpan.mirror.clone(),
        pre_build: Vec::new(),
        dist_zilla: false,
        post_test: [&config.hooks.post_test[..], &profile.post_test[..]].concat(),
    })
}

/// The shared values, then the profile's own, each only once.
fn combine(shared: &[String], own: &[String]) -> Vec<String> {
    let mut seen = BTreeSet::new();
    shared
        .iter()
        .chain(own)
        .filter(|value| seen.insert(*value))
        .cloned()
        .collect()
}

/// Identities end up in container names, paths and CI job names.
pub fn valid_id(id: &str) -> bool {
    id.starts_with(|c: char| c.is_ascii_alphanumeric())
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn expand_str(body: &str) -> Result<Vec<Target>> {
        expand(&Config::parse(&format!("schema = 1\n{body}")).unwrap())
    }

    fn error(body: &str) -> String {
        expand_str(body).unwrap_err().to_string()
    }

    #[test]
    fn toolchains_are_inherited_and_overridden_one_by_one() {
        let config = Config::parse(
            r#"
            schema = 1
            [build.toolchains]
            zig = "master"
            [test.toolchains]
            rust = "stable"
            go = "1.26"
            [matrix]
            perl = ["5.40"]
            [profile.x]
            perl = "5.40"
            toolchains.rust = "nightly"
            "#,
        )
        .unwrap();
        let targets = expand(&config).unwrap();
        assert_eq!(targets[0].toolchains.to_string(), "go 1.26, rust stable");
        assert_eq!(targets[1].toolchains.to_string(), "go 1.26, rust nightly");
        let author = author(&config, BuildType::Makemaker).unwrap();
        assert_eq!(author.toolchains.to_string(), "zig master");
    }

    #[test]
    fn variables_cannot_select_another_toolchain() {
        let with = |toolchains: &str| {
            format!("[profile.x]\nperl = '5.40'\n{toolchains}\nenv.GOTOOLCHAIN = 'auto'")
        };
        assert!(error(&with("toolchains.go = 'stable'")).contains("env.GOTOOLCHAIN"));
        expand_str(&with("toolchains.rust = 'stable'")).unwrap();
        expand_str(&with("")).unwrap();
    }

    #[test]
    fn expansion_order_is_matrix_then_profiles_by_name() {
        let targets = expand_str(
            r#"
            [profile.b]
            perl = "5.40"
            [profile.a]
            perl = "5.40"
            threads = true
            [matrix]
            perl = ["5.40", "5.8.4", "5.8"]
            "#,
        )
        .unwrap();
        let got: Vec<_> = targets
            .iter()
            .map(|t| (t.id.as_str(), t.perl.release.to_string()))
            .collect();
        let want = [
            ("perl-5.40", "5.40.5"),
            ("perl-5.8.4", "5.8.4"),
            ("perl-5.8", "5.8.9"),
            ("a", "5.40.5"),
            ("b", "5.40.5"),
        ];
        assert_eq!(got, want.map(|(id, release)| (id, release.to_string())));
        assert_eq!(targets[3].perl.options(), ["threads"]);
    }

    #[test]
    fn no_configured_targets_expands_to_nothing() {
        assert_eq!(expand_str("").unwrap(), []);
    }

    #[test]
    fn duplicate_identities_are_rejected() {
        assert!(error("[matrix]\nperl = [\"5.40\", \"5.40\"]").contains("'perl-5.40'"));
    }

    #[test]
    fn generated_identities_are_reserved() {
        // Rejected even with no matrix: `--perl 5.40` would generate the same
        // identity for a different Perl.
        let err = error("[profile.\"perl-5.40\"]\nperl = \"5.40\"\nthreads = true");
        assert!(err.contains("profile 'perl-5.40'"), "{err}");
        assert!(err.contains("reserved"), "{err}");
        assert!(error("[profile.author]\nperl = '5.40'").contains("reserved"));
    }

    #[test]
    fn the_authoring_environment_ignores_test_settings() {
        let text = "schema = 1\n[build]\nperl = '5.42'\n[hooks]\npost_test = [['x']]\n\
                    [test]\npackages = ['ed']\ncpan = ['Text::Glob']";
        let target = author(&Config::parse(text).unwrap(), BuildType::Makemaker).unwrap();
        assert_eq!(target.perl.selector.to_string(), "5.42");
        assert_eq!(target.option(), "--author");
        assert!(target.post_test.is_empty() && !target.install_dependencies);
        assert_eq!(target.packages, ["git"]);
        assert!(target.cpan.is_empty());
    }

    #[test]
    fn provisioned_variables_cannot_be_overridden() {
        for name in PROVISIONED_ENV {
            let err = error(&format!("[profile.x]\nperl = '5.40'\nenv.{name} = '/x'"));
            assert!(err.contains(&format!("env.{name} is set by CIP2")), "{err}");
        }
        expand_str("[profile.x]\nperl = '5.40'\nenv.PERL5OPT = '-w'").unwrap();
    }

    #[test]
    fn nul_is_rejected_in_strings_passed_to_processes() {
        for setting in [
            r#"env.X = "a\u0000b""#,
            r#"packages = ["a\u0000b"]"#,
            r#"cpan = ["a\u0000b"]"#,
        ] {
            let err = error(&format!("[profile.x]\nperl = \"5.40\"\n{setting}"));
            assert!(err.contains("NUL"), "{setting}: {err}");
        }
    }

    #[test]
    fn every_problem_is_reported() {
        let err = error(
            r#"
            [matrix]
            perl = ["5.4"]
            [profile.both]
            perl = "5.40"
            longdouble = true
            quadmath = true
            [profile.old]
            perl = "5.20"
            quadmath = true
            [profile."a b"]
            perl = "5.40"
            env."X=Y" = "1"
            "#,
        );
        for want in [
            "5 problems",
            "series 5.4 ",
            "profile 'both': longdouble and quadmath",
            "profile 'old': quadmath needs Perl 5.22",
            "profile 'a b': the name must",
            "\"X=Y\"",
        ] {
            assert!(err.contains(want), "missing {want:?} in {err}");
        }
    }

    #[test]
    fn shared_packages_and_modules_apply_to_every_target() {
        let text = r#"
            schema = 1
            [test]
            packages = ["libffi-dev", "ed"]
            cpan = ["version"]
            [matrix]
            perl = ["5.40"]
            [profile.plain]
            perl = "5.40"
            [profile.x]
            perl = "5.40"
            packages = ["zsh", "ed"]
            cpan = ["forks", "version"]
        "#;
        let config = Config::parse(text).unwrap();
        let mut targets = expand(&config).unwrap();
        // A Perl that is not in the matrix.
        targets.push(for_perl(&config, "5.42".parse().unwrap()).unwrap());
        let got: Vec<_> = targets
            .iter()
            .map(|t| (t.id.as_str(), t.packages.join(" "), t.cpan.join(" ")))
            .collect();
        let want = [
            ("perl-5.40", "libffi-dev ed", "version"),
            ("plain", "libffi-dev ed", "version"),
            ("x", "libffi-dev ed zsh", "version forks"),
            ("perl-5.42", "libffi-dev ed", "version"),
        ];
        assert_eq!(got, want.map(|(id, p, c)| (id, p.into(), c.into())));
    }

    #[test]
    fn global_post_test_hooks_run_before_the_profiles() {
        let targets = expand_str(
            r#"
            [hooks]
            post_test = [["global"]]
            [profile.x]
            perl = "5.40"
            post_test = [["profile"]]
            "#,
        )
        .unwrap();
        let hooks: Vec<_> = targets[0].post_test.iter().map(Hook::to_string).collect();
        assert_eq!(hooks, [r#"["global"]"#, r#"["profile"]"#]);
    }
}
