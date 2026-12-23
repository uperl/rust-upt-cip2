//! Locating the project and its configuration.

use std::io::ErrorKind;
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
            if exists(&path)? {
                return Self::with_config(dir.to_path_buf(), path);
            }
            // A repository boundary is the project root: a cip2.toml above it
            // belongs to something else.
            if exists(&dir.join(".git"))? {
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

/// Whether there is anything at `path`. A dangling symlink counts, so that
/// loading it reports the problem. Only a missing file is a "no": any other
/// failure is an error, rather than a reason to look elsewhere.
fn exists(path: &Path) -> Result<bool> {
    match path.symlink_metadata() {
        Ok(_) => Ok(true),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(false),
        Err(err) => Err(err).with_context(|| format!("looking for {}", path.display())),
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn only_a_missing_file_does_not_exist() {
        let manifest = Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
        assert!(exists(&manifest).unwrap());
        assert!(!exists(&manifest.with_file_name("no-such-file")).unwrap());
        // Not a directory, which is not the same as not found.
        assert!(exists(&manifest.join("cip2.toml")).is_err());
    }
}
