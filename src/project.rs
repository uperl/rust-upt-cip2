//! Locating the project and its configuration.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

use crate::config::{BuildType, Config};

pub const CONFIG_FILE: &str = "cip2.toml";

pub struct Project {
    pub root: PathBuf,
    /// `None` when the project has no `cip2.toml` and defaults apply.
    pub config_path: Option<PathBuf>,
    pub config: Config,
}

impl Project {
    /// Load the configuration at `config`, or else the nearest `cip2.toml` at
    /// or above the current directory.
    pub fn open(config: Option<&Path>) -> Result<Self> {
        let cwd = std::env::current_dir().context("reading the current directory")?;
        if let Some(path) = config {
            let path = cwd.join(path);
            let root = path.parent().unwrap_or(&cwd).to_path_buf();
            return Self::with_config(root, path);
        }

        for dir in cwd.ancestors() {
            let path = dir.join(CONFIG_FILE);
            // Only a missing file moves on; any other failure is reported by
            // the load rather than mistaken for an unconfigured project.
            if path.symlink_metadata().is_ok() {
                return Self::with_config(dir.to_path_buf(), path);
            }
            // A repository boundary is the project root: a cip2.toml above it
            // belongs to something else.
            if dir.join(".git").exists() {
                return Self::without_config(dir);
            }
        }
        Self::without_config(&cwd)
    }

    fn with_config(root: PathBuf, path: PathBuf) -> Result<Self> {
        Ok(Project {
            root,
            config: Config::load(&path)?,
            config_path: Some(path),
        })
    }

    fn without_config(root: &Path) -> Result<Self> {
        if BuildType::detect(root).is_none() {
            bail!(
                "no {CONFIG_FILE} found, and {} does not look like a Perl distribution \
                 (no dist.ini, Build.PL or Makefile.PL)",
                root.display()
            );
        }
        Ok(Project {
            root: root.to_path_buf(),
            config_path: None,
            config: Config::default(),
        })
    }

    pub fn build_type(&self) -> Result<BuildType> {
        self.config
            .build
            .kind
            .or_else(|| BuildType::detect(&self.root))
            .with_context(|| {
                format!(
                    "cannot tell how to build {} (no dist.ini, Build.PL or Makefile.PL); \
                     set build.type",
                    self.root.display()
                )
            })
    }
}
