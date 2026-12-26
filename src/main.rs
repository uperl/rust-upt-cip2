//! `upt-cip2` — CI Perl Mark II, also available as `upt cip2`.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, anyhow, bail};
use clap::{Args, Parser, Subcommand};
use serde::Serialize;

mod build;
mod cache;
mod config;
mod docker;
mod environment;
mod git;
mod image;
mod lock;
mod perl;
mod project;
mod requirement;
mod target;
mod testing;
mod toolchain;

use build::Archive;
use cache::Cache;
use perl::Selector;
use project::{Location, Project};
use target::Target;
use toolchain::Tool;

/// Develop and test Perl distributions across Perl versions and configurations
#[derive(Parser)]
#[command(name = "upt-cip2", version)]
struct Cli {
    /// Use this configuration file instead of searching for cip2.toml
    #[arg(long, global = true, value_name = "FILE")]
    config: Option<PathBuf>,

    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Validate the project configuration
    Check,
    /// List every configured test target
    Matrix {
        /// Print JSON, for use by CI
        #[arg(long)]
        json: bool,
    },
    /// Show one test target, fully resolved
    Show {
        #[command(flatten)]
        selection: Selection,
        /// Print JSON
        #[arg(long)]
        json: bool,
    },
    /// Build the distribution archive and print its path
    Build {
        /// Put the archive in this directory
        #[arg(long, value_name = "DIR", default_value = ".")]
        output: PathBuf,
        /// Print JSON, including the archive's checksum
        #[arg(long)]
        json: bool,
        /// Neither use nor save cached modules
        #[arg(long)]
        no_cache: bool,
    },
    /// Test the distribution in the environment of each selected target
    Test {
        #[command(flatten)]
        selection: Selection,
        /// Test every configured target
        #[arg(long, conflicts_with = "Selection")]
        all: bool,
        /// Test this archive instead of building one
        #[arg(long, value_name = "FILE")]
        archive: Option<PathBuf>,
        /// Pass this environment variable to the tests, and to the installation
        /// of what they need, without saving it; may be repeated
        #[arg(long, value_name = "NAME")]
        pass_env: Vec<String>,
        /// Neither use nor save cached modules
        #[arg(long)]
        no_cache: bool,
    },
    /// Run a command in a target's environment
    Exec {
        #[command(flatten)]
        selection: Selection,
        #[arg(required = true, last = true, value_name = "COMMAND")]
        command: Vec<String>,
    },
    /// Open an interactive shell in a target's environment
    Shell {
        #[command(flatten)]
        selection: Selection,
        /// The shell to run
        #[arg(long, default_value = "bash")]
        shell: String,
    },
    /// Same as `shell --shell bash`
    Bash {
        #[command(flatten)]
        selection: Selection,
    },
    /// Same as `shell --shell zsh`
    Zsh {
        #[command(flatten)]
        selection: Selection,
    },
    /// List this project's environments
    Status,
    /// Show where a target's installed modules are cached
    Cache {
        #[command(flatten)]
        selection: Selection,
        /// Print JSON, for use by CI
        #[arg(long)]
        json: bool,
    },
    /// Discard a target's environment, but not its cached modules
    Stop {
        #[command(flatten)]
        selection: Selection,
    },
    /// Discard all of this project's environments, but not their cached modules
    StopAll,
    /// Discard a target's environment and its cached modules
    Clean {
        #[command(flatten)]
        selection: Selection,
    },
    /// Discard all of this project's environments and cached modules
    CleanAll,
}

#[derive(Args)]
#[group(multiple = false)]
struct Selection {
    /// Select the target of a named profile
    #[arg(long, value_name = "NAME")]
    profile: Option<String>,
    /// Select a plain Perl, whether or not it is in the matrix
    #[arg(long, value_name = "VERSION")]
    perl: Option<Selector>,
    /// Select the authoring environment, where the distribution is built
    #[arg(long)]
    author: bool,
}

impl Selection {
    /// The identity of the selected target, whether or not it is configured.
    fn id(&self) -> Option<String> {
        if self.author {
            return Some(target::AUTHOR_ID.to_string());
        }
        let perl = self.perl.map(target::perl_id);
        self.profile.clone().or(perl)
    }

    /// The selected target. With no selection, a project's only target is
    /// used; there is no default among several.
    fn select(&self, project: &Project) -> Result<Target> {
        let targets = target::expand(&project.config)?;
        if self.author {
            return project.author();
        }
        if let Some(perl) = self.perl {
            return target::for_perl(&project.config, perl)
                .map_err(|problems| anyhow!(problems.join("; ")));
        }
        if let Some(name) = &self.profile {
            return targets
                .iter()
                .find(|target| target.profile.as_ref() == Some(name))
                .cloned()
                .ok_or_else(|| {
                    let known: Vec<_> = targets
                        .iter()
                        .filter_map(|t| t.profile.as_deref())
                        .collect();
                    if known.is_empty() {
                        anyhow!("no profile named '{name}'; none are configured")
                    } else {
                        anyhow!("no profile named '{name}'; available: {}", known.join(", "))
                    }
                });
        }
        match targets.as_slice() {
            [only] => Ok(only.clone()),
            [] => bail!("no targets are configured; select one with --perl VERSION"),
            _ => bail!(
                "{} targets are configured; select one with --perl VERSION or --profile NAME \
                 (see 'upt cip2 matrix')",
                targets.len()
            ),
        }
    }
}

fn main() -> ExitCode {
    // clap exits by itself for --help, --version and usage errors (status 2).
    match run(Cli::parse()) {
        Ok(status) => ExitCode::from(status),
        Err(err) => {
            eprintln!("upt-cip2: {err:#}");
            ExitCode::FAILURE
        }
    }
}

fn run(cli: Cli) -> Result<u8> {
    let location = Location::find(cli.config.as_deref())?;
    // These work without a valid configuration, so that a broken one does not
    // stop environments from being cleaned up.
    match &cli.command {
        Command::Stop { selection } => {
            environment::stop(&location.root, selection.id().as_deref())?;
            return Ok(0);
        }
        Command::StopAll => {
            environment::stop_all(&location.root)?;
            return Ok(0);
        }
        Command::Clean { selection } => {
            environment::clean(&location.root, selection.id().as_deref(), &Cache::new()?)?;
            return Ok(0);
        }
        Command::CleanAll => {
            environment::clean_all(&location.root, &Cache::new()?)?;
            return Ok(0);
        }
        _ => {}
    }

    let project = location.load()?;
    let shell = |selection: Selection, shell: &str| {
        environment::shell(
            &project.root,
            &selection.select(&project)?,
            &Cache::new()?,
            shell,
        )
    };
    let output = match cli.command {
        Command::Check => check(&project)?,
        Command::Matrix { json } => matrix(&project, json)?,
        Command::Show { selection, json } => {
            let target = selection.select(&project)?;
            // Without Docker, the rest is still worth showing.
            let installed = environment::toolchains(&project.root, &target).unwrap_or_default();
            if json {
                #[derive(Serialize)]
                struct Shown {
                    #[serde(flatten)]
                    target: Target,
                    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
                    installed_toolchains: BTreeMap<Tool, String>,
                }
                to_json(&Shown {
                    target,
                    installed_toolchains: installed,
                })?
            } else {
                describe(&target, &installed)?
            }
        }
        Command::Build {
            output,
            json,
            no_cache,
        } => {
            // Settings that only testing uses should still not be found
            // invalid after a long build.
            target::expand(&project.config)?;
            let archive = build::build(&project, &output, &cache(no_cache)?)?;
            if json {
                to_json(&archive)?
            } else {
                eprintln!("upt-cip2: sha256 {}", archive.sha256);
                format!("{}\n", archive.path.display())
            }
        }
        Command::Test {
            selection,
            all,
            archive,
            pass_env,
            no_cache,
        } => {
            let cache = cache(no_cache)?;
            return test(
                &project,
                &selection,
                all,
                archive.as_deref(),
                &pass_env,
                &cache,
            );
        }
        Command::Exec { selection, command } => {
            return environment::exec(
                &project.root,
                &selection.select(&project)?,
                &Cache::new()?,
                &command,
            );
        }
        Command::Shell {
            selection,
            shell: name,
        } => return shell(selection, &name),
        Command::Bash { selection } => return shell(selection, "bash"),
        Command::Zsh { selection } => return shell(selection, "zsh"),
        Command::Status => status(&project)?,
        Command::Cache { selection, json } => {
            let target = selection.select(&project)?;
            let entry = environment::cache_entry(&project.root, &target, &Cache::new()?)?
                .context("caching is off")?;
            if json {
                to_json(&entry)?
            } else {
                format!("{}\n{}\n", entry.path.display(), cache::describe(&entry))
            }
        }
        Command::Stop { .. } | Command::StopAll | Command::Clean { .. } | Command::CleanAll => {
            unreachable!("handled above")
        }
    };
    print(&output)?;
    Ok(0)
}

fn cache(disabled: bool) -> Result<Cache> {
    if disabled {
        Ok(Cache::disabled())
    } else {
        Cache::new()
    }
}

fn print(output: &str) -> Result<()> {
    match std::io::stdout().write_all(output.as_bytes()) {
        // The reader (such as `head`) has seen enough.
        Err(err) if err.kind() == std::io::ErrorKind::BrokenPipe => Ok(()),
        result => Ok(result?),
    }
}

/// Test one archive in every selected target, and print a line for each. A
/// target that fails does not stop the others.
fn test(
    project: &Project,
    selection: &Selection,
    all: bool,
    archive: Option<&Path>,
    pass_env: &[String],
    cache: &Cache,
) -> Result<u8> {
    let targets = if all {
        configured(project)?
    } else if selection.author {
        bail!("the authoring environment is not a test target");
    } else {
        vec![selection.select(project)?]
    };
    for name in pass_env {
        target::check_passed_env_for(&targets, name).context("--pass-env")?;
    }

    // Deleted when it goes out of scope, after the last test.
    let built;
    let archive = match archive {
        Some(path) => Archive::open(path)?,
        None => {
            built = TempDir::new()?;
            build::build(project, &built.0, cache)?
        }
    };
    let name = archive.path.file_name().unwrap_or_default().display();
    eprintln!("upt-cip2: testing {name}, sha256 {}", archive.sha256);

    let width = targets.iter().map(|t| t.id.len()).max().unwrap_or(0);
    let mut out = String::new();
    let mut failed = 0;
    for target in &targets {
        let id = &target.id;
        let release = target.perl.release.to_string();
        let options = target.perl.options().join(" ");
        eprintln!("upt-cip2: {id}: Perl {release} {options}");
        let result = match testing::test(&project.root, target, &archive, pass_env, cache) {
            Ok(()) => "PASS",
            Err(err) => {
                eprintln!("upt-cip2: {id}: {err:#}");
                failed += 1;
                "FAIL"
            }
        };
        writeln!(out, "{result}  {id:width$}  {release}")?;
    }
    print(&out)?;
    if failed > 0 {
        eprintln!("upt-cip2: {failed} of {} targets failed", targets.len());
    }
    Ok(u8::from(failed > 0))
}

/// A directory that is deleted when dropped.
struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Result<Self> {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
        let name = format!("upt-cip2-{}-{nanos}", std::process::id());
        let path = std::env::temp_dir().join(name);
        // Fails if it exists, so it cannot be someone else's.
        std::fs::create_dir(&path).with_context(|| format!("creating {}", path.display()))?;
        Ok(TempDir(path))
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Every configured target. Having none is an error, so that CI does not pass
/// by testing nothing.
fn configured(project: &Project) -> Result<Vec<Target>> {
    let targets = target::expand(&project.config)?;
    if targets.is_empty() {
        bail!("no targets are configured; add [matrix] or [profile.NAME] to cip2.toml");
    }
    Ok(targets)
}

fn status(project: &Project) -> Result<String> {
    let targets = target::expand(&project.config)?;
    let all = environment::status(&project.root, |id| {
        // An environment made with --perl need not be in the matrix.
        if id == target::AUTHOR_ID {
            return project.author().ok();
        }
        let configured = targets.iter().find(|target| target.id == id).cloned();
        configured.or_else(|| {
            let perl = id.strip_prefix("perl-")?.parse().ok()?;
            target::for_perl(&project.config, perl).ok()
        })
    })?;
    let width = all.iter().map(|s| s.target.len()).max().unwrap_or(0);
    let mut out = String::new();
    for env in &all {
        let mut state = env.state.clone();
        if !env.toolchains.is_empty() {
            state = format!("{}  {state}", env.toolchains);
        }
        writeln!(
            out,
            "{:width$}  perl {:8} upt {:8} {state}",
            env.target, env.perl, env.upt
        )?;
    }
    Ok(out)
}

fn check(project: &Project) -> Result<String> {
    let targets = target::expand(&project.config)?;
    let build_type = project.build_type()?;
    let release = project.author()?.perl.release;

    let mut out = String::new();
    match &project.config_path {
        Some(path) => writeln!(out, "config:   {}", path.display())?,
        None => writeln!(out, "config:   none, using defaults")?,
    }
    writeln!(out, "build:    {build_type}, with Perl {release}")?;
    writeln!(out, "targets:  {}", targets.len())?;
    Ok(out)
}

fn matrix(project: &Project, json: bool) -> Result<String> {
    #[derive(Serialize)]
    struct Matrix {
        targets: Vec<Target>,
    }

    let targets = configured(project)?;
    if json {
        return to_json(&Matrix { targets });
    }

    let width = targets.iter().map(|t| t.id.len()).max().unwrap_or(0);
    let mut out = String::new();
    for target in &targets {
        let mut details = target.perl.options().join(" ");
        if let Some(arch) = target.arch {
            write!(details, " {arch}")?;
        }
        for (name, value) in &target.env {
            write!(details, " {name}={value}")?;
        }
        let line = format!(
            "{:width$}  {:8}  {}",
            target.id,
            target.perl.release.to_string(),
            details.trim_start()
        );
        writeln!(out, "{}", line.trim_end())?;
    }
    Ok(out)
}

fn describe(target: &Target, installed: &BTreeMap<Tool, String>) -> Result<String> {
    let mut out = String::new();
    let mut field = |name: &str, value: String| {
        if !value.is_empty() {
            let _ = writeln!(out, "{:14}{value}", format!("{name}:"));
        }
    };
    field("target", target.id.clone());
    field("perl", target.perl.release.to_string());
    field("options", target.perl.options().join(" "));
    field(
        "arch",
        target
            .arch
            .map_or_else(|| "native".to_string(), |arch| arch.to_string()),
    );
    field(
        "dependencies",
        if target.install_dependencies {
            "installed"
        } else {
            "not installed"
        }
        .to_string(),
    );
    field("packages", target.packages.join(" "));
    field("cpan", target.cpan.join(" "));
    field("toolchains", target.toolchains.to_string());
    field("installed", environment::list(installed));
    field(
        "cpan mirror",
        target.cpan_mirror.clone().unwrap_or_default(),
    );
    for (name, value) in &target.env {
        field("env", format!("{name}={value}"));
    }
    for hook in &target.post_test {
        field("post_test", hook.to_string());
    }
    Ok(out)
}

fn to_json(value: &impl Serialize) -> Result<String> {
    Ok(serde_json::to_string_pretty(value)? + "\n")
}
