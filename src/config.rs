//! The `cip2.toml` schema: parsing and the types it produces.
//!
//! This layer checks each value on its own. Rules that span settings (such as
//! conflicting build options) are applied when targets are resolved, in
//! [`crate::target`].

use std::collections::BTreeMap;
use std::fmt;
use std::path::Path;

use anyhow::{Context, Result, anyhow, bail};
use serde::de::{self, Deserializer, MapAccess, SeqAccess, Visitor, value};
use serde::{Deserialize, Serialize};

use crate::perl::Selector;
use crate::toolchain::Toolchains;

/// The only schema version this release understands.
pub const SCHEMA: i64 = 1;

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// Checked separately, before the rest of the file: see [`Config::parse`].
    #[serde(rename = "schema")]
    _schema: i64,
    #[serde(default)]
    pub build: Build,
    #[serde(default)]
    pub cpan: Cpan,
    #[serde(default)]
    pub test: Test,
    #[serde(default)]
    pub matrix: Matrix,
    #[serde(default)]
    pub profile: BTreeMap<String, Profile>,
    #[serde(default)]
    pub hooks: Hooks,
    /// Settings owned by the author tooling. CIP2 requires only that this is a
    /// table, and does not interpret what is in it.
    #[serde(default, rename = "author")]
    _author: toml::Table,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Build {
    /// Detected from the project's files when omitted.
    #[serde(rename = "type")]
    pub kind: Option<BuildType>,
    /// The authoring Perl, independent of every target's Perl.
    pub perl: Option<Selector>,
    /// Those of the authoring environment, independent of every target's.
    #[serde(default)]
    pub toolchains: Toolchains,
}

/// Where every environment gets CPAN modules.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Cpan {
    /// The base URL of a mirror to use instead of MetaCPAN.
    pub mirror: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum BuildType {
    DistZilla,
    ModuleBuild,
    Makemaker,
}

impl BuildType {
    /// Detect the build type from the files at the project root. A project
    /// with both `Build.PL` and `Makefile.PL` is Module::Build, as in
    /// `upt dist`.
    pub fn detect(root: &Path) -> Option<Self> {
        [
            ("dist.ini", BuildType::DistZilla),
            ("Build.PL", BuildType::ModuleBuild),
            ("Makefile.PL", BuildType::Makemaker),
        ]
        .into_iter()
        .find(|(file, _)| root.join(file).is_file())
        .map(|(_, kind)| kind)
    }
}

impl fmt::Display for BuildType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.serialize(f)
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Test {
    pub install_dependencies: bool,
    /// System packages for every target, in addition to the profile's own.
    #[serde(deserialize_with = "arguments")]
    pub packages: Vec<String>,
    /// CPAN modules for every target, in addition to the profile's own.
    #[serde(deserialize_with = "arguments")]
    pub cpan: Vec<String>,
    /// Toolchains for every target, unless the profile has another selector.
    pub toolchains: Toolchains,
}

impl Default for Test {
    fn default() -> Self {
        Test {
            install_dependencies: true,
            packages: Vec::new(),
            cpan: Vec::new(),
            toolchains: Toolchains::default(),
        }
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Matrix {
    pub perl: Vec<Selector>,
}

/// A named target that is not part of the matrix.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Profile {
    pub perl: Selector,
    pub arch: Option<Arch>,
    #[serde(default)]
    pub threads: bool,
    #[serde(default)]
    pub debug: bool,
    #[serde(default)]
    pub longdouble: bool,
    #[serde(default)]
    pub quadmath: bool,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// System packages, in the naming of the target's distribution.
    #[serde(default)]
    pub packages: Vec<String>,
    /// CPAN modules beyond the distribution's own prerequisites.
    #[serde(default)]
    pub cpan: Vec<String>,
    #[serde(default)]
    pub toolchains: Toolchains,
    #[serde(default)]
    pub post_test: Vec<Hook>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Arch {
    #[serde(rename = "x86_64")]
    X86_64,
    I686,
    Aarch64,
    Armv7,
    Ppc64le,
    Riscv64,
    S390x,
}

impl fmt::Display for Arch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.serialize(f)
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Hooks {
    /// Run in the authoring environment, before the distribution is built.
    pub pre_build: Vec<Hook>,
    /// Run in every target environment, before the profile's own `post_test`.
    pub post_test: Vec<Hook>,
}

/// A command to run: an argument vector, or a script for a named shell.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(untagged)]
pub enum Hook {
    Command(Vec<String>),
    Shell(ShellHook),
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ShellHook {
    pub shell: String,
    pub script: String,
}

impl Hook {
    /// The command that runs the hook.
    pub fn argv(&self) -> Vec<&str> {
        match self {
            Hook::Command(argv) => argv.iter().map(String::as_str).collect(),
            Hook::Shell(hook) => vec![&hook.shell, "-c", &hook.script],
        }
    }
}

impl fmt::Display for Hook {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Hook::Command(argv) => write!(f, "{argv:?}"),
            Hook::Shell(hook) => write!(f, "{}: {:?}", hook.shell, hook.script),
        }
    }
}

// Written by hand because a derived untagged enum reports every mistake as
// "data did not match any variant".
impl<'de> Deserialize<'de> for Hook {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct HookVisitor;

        impl<'de> Visitor<'de> for HookVisitor {
            type Value = Hook;

            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str(
                    "a command as an array of strings, or a table with `shell` and `script`",
                )
            }

            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Hook, A::Error> {
                let argv = Vec::<String>::deserialize(value::SeqAccessDeserializer::new(seq))?;
                if argv.first().is_none_or(String::is_empty) {
                    return Err(de::Error::custom("a hook command must name a program"));
                }
                reject_nul(&argv)?;
                Ok(Hook::Command(argv))
            }

            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Hook, A::Error> {
                let hook = ShellHook::deserialize(value::MapAccessDeserializer::new(map))?;
                if hook.shell.is_empty() {
                    return Err(de::Error::custom("a shell hook must name a shell"));
                }
                reject_nul([&hook.shell, &hook.script])?;
                Ok(Hook::Shell(hook))
            }
        }

        deserializer.deserialize_any(HookVisitor)
    }
}

/// Strings that are passed to a process as arguments.
fn arguments<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<String>, D::Error> {
    let strings = Vec::<String>::deserialize(deserializer)?;
    if strings.iter().any(|text| text.contains('\0')) {
        return Err(de::Error::custom("a value cannot contain a NUL character"));
    }
    Ok(strings)
}

/// The URL is written in a Dockerfile, a shell command and UPT's configuration, so
/// it can only have characters that mean nothing special in any of them. It is also
/// kept in images and shown in logs, so it cannot have a password, and no error
/// quotes it.
fn check_mirror(url: &str) -> Result<()> {
    // UPT cannot verify what a mirror serves, so the connection has to be secure.
    let Some(rest) = url.strip_prefix("https://") else {
        bail!("cpan.mirror must be an https:// URL");
    };
    let host = rest.split('/').next().unwrap_or_default();
    if host.contains('@') {
        bail!("cpan.mirror cannot contain a user name or password, which would not stay secret");
    }
    let plain = |c: char| c.is_ascii_alphanumeric() || "-._~:/%@+=,".contains(c);
    if host.is_empty() || !rest.chars().all(plain) {
        bail!("cpan.mirror is not a valid URL, or has characters that are not supported");
    }
    Ok(())
}

/// No process argument can contain a NUL.
fn reject_nul<'a, E: de::Error>(strings: impl IntoIterator<Item = &'a String>) -> Result<(), E> {
    if strings.into_iter().any(|text| text.contains('\0')) {
        return Err(E::custom("a hook cannot contain a NUL character"));
    }
    Ok(())
}

impl Config {
    pub fn load(path: &Path) -> Result<Self> {
        let text =
            std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        Self::parse(&text).with_context(|| format!("invalid configuration {}", path.display()))
    }

    pub fn parse(text: &str) -> Result<Self> {
        // The schema version comes first: a file written for a newer schema
        // should say so, not complain about settings this release lacks.
        let table: toml::Table = toml::from_str(text).map_err(|err| anyhow!("{err}"))?;
        match table.get("schema") {
            None => bail!("missing `schema`; add `schema = {SCHEMA}` at the top of the file"),
            Some(toml::Value::Integer(SCHEMA)) => {}
            Some(other) => {
                bail!("unsupported schema {other}; this version of upt-cip2 supports {SCHEMA}")
            }
        }
        let config: Self = toml::from_str(text).map_err(|err| anyhow!("{err}"))?;
        // Not while parsing: those errors quote the line they are about.
        if let Some(url) = &config.cpan.mirror {
            check_mirror(url)?;
        }
        Ok(config)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn error(body: &str) -> String {
        format!(
            "{:#}",
            Config::parse(&format!("schema = 1\n{body}")).unwrap_err()
        )
    }

    #[test]
    fn schema_is_required_and_checked_before_other_settings() {
        assert!(
            Config::parse("")
                .unwrap_err()
                .to_string()
                .contains("missing `schema`")
        );
        let err = Config::parse("schema = 2\nnovel = true")
            .unwrap_err()
            .to_string();
        assert!(err.contains("unsupported schema 2"), "{err}");
    }

    #[test]
    fn unknown_settings_are_rejected_outside_author() {
        for body in [
            "nope = 1",
            "[build]\nnope = 1",
            "[test]\nnope = 1",
            "[matrix]\nnope = 1",
            "[hooks]\nnope = 1",
            "[profile.x]\nperl = \"5.40\"\nnope = 1",
        ] {
            let err = error(body);
            assert!(err.contains("unknown field `nope`"), "{body}: {err}");
        }
        Config::parse("schema = 1\n[author.anything]\nnope = [1, 2]").unwrap();
    }

    #[test]
    fn unquoted_perl_version_is_explained() {
        let err = error("[matrix]\nperl = [5.40]");
        assert!(err.contains("must be a quoted string"), "{err}");
        assert!(err.contains("line 3"), "{err}");
    }

    #[test]
    fn hooks_are_commands_or_explicit_shell_scripts() {
        let config = Config::parse(
            r#"
            schema = 1
            [hooks]
            pre_build = [
                ["perl", "tools/generate.pl"],
                { shell = "bash", script = "a | b" },
            ]
            "#,
        )
        .unwrap();
        assert_eq!(
            config.hooks.pre_build,
            [
                Hook::Command(vec!["perl".into(), "tools/generate.pl".into()]),
                Hook::Shell(ShellHook {
                    shell: "bash".into(),
                    script: "a | b".into()
                }),
            ]
        );

        assert!(error("[hooks]\npost_test = [\"prove -l\"]").contains("array of strings"));
        assert!(error("[hooks]\npost_test = [[]]").contains("must name a program"));
        assert!(error("[hooks]\npost_test = [{ script = \"x\" }]").contains("shell"));
    }

    #[test]
    fn nul_is_rejected_in_shared_packages_and_modules() {
        for setting in ["packages", "cpan"] {
            let err = error(&format!("[test]\n{setting} = [\"a\\u0000b\"]"));
            assert!(err.contains("NUL"), "{setting}: {err}");
            assert!(err.contains("line 3"), "{setting}: {err}");
        }
    }

    #[test]
    fn toolchains_need_a_known_name_and_selector() {
        for section in ["build", "test", "profile.x"] {
            let with = |line: &str| {
                let perl = if section == "test" {
                    ""
                } else {
                    "perl = '5.40'\n"
                };
                format!("[{section}]\n{perl}toolchains.{line}")
            };
            Config::parse(&format!("schema = 1\n{}", with("rust = 'nightly'"))).unwrap();
            assert!(error(&with("python = 'stable'")).contains("unknown variant `python`"));
            assert!(error(&with("go = 'tip'")).contains("invalid go version 'tip'"));
            assert!(error(&with("go = 1.26")).contains("expected a string"));
        }
    }

    #[test]
    fn a_mirror_is_a_plain_https_url() {
        let with = |url: &str| format!("[cpan]\nmirror = {}", toml::Value::from(url));
        for url in ["https://cpan.example:8443/a%20b/~me/", "https://x/@y"] {
            let config = Config::parse(&format!("schema = 1\n{}", with(url))).unwrap();
            assert_eq!(config.cpan.mirror.as_deref(), Some(url));
        }
        for url in ["http://x/", "file:///srv/cpan", "x", ""] {
            assert!(error(&with(url)).contains("must be an https:// URL"));
        }
        for rest in ["", "/x", "x/'", "x/\"", "x/$y", "x/\\y", "x/ y", "x/\ny"] {
            let err = error(&with(&format!("https://{rest}")));
            assert!(err.contains("not a valid URL"), "{rest:?}: {err}");
        }
    }

    #[test]
    fn a_mirror_with_credentials_is_rejected_without_showing_them() {
        for url in [
            "https://user:hush@x/",
            "https://hush@x",
            "https://:hush@x/",
            "https://user:hu$sh@x/",
            "http://user:hush@x/",
        ] {
            let err = error(&format!("[cpan]\nmirror = {}", toml::Value::from(url)));
            assert!(err.starts_with("cpan.mirror"), "{err}");
            assert!(!err.contains("hush") && !err.contains("hu$sh"), "{err}");
        }
    }

    #[test]
    fn nul_is_rejected_in_every_part_of_a_hook() {
        for hook in [
            r#"["a\u0000b"]"#,
            r#"["perl", "a\u0000b"]"#,
            r#"{ shell = "a\u0000b", script = "x" }"#,
            r#"{ shell = "bash", script = "a\u0000b" }"#,
        ] {
            for body in [
                format!("[hooks]\npre_build = [{hook}]"),
                format!("[hooks]\npost_test = [{hook}]"),
                format!("[profile.x]\nperl = \"5.40\"\npost_test = [{hook}]"),
            ] {
                let result = Config::parse(&format!("schema = 1\n{body}"));
                let err = result.expect_err(&body).to_string();
                assert!(err.contains("NUL"), "{body}: {err}");
            }
        }
    }
}
