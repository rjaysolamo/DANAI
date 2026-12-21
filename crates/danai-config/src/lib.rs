//! Configuration loading and validation for DANAI.

#![forbid(unsafe_code)]

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// Hard upper bound for configured parallel task execution.
pub const MAX_PARALLEL_TASKS: usize = 32;

/// Runtime configuration. Values are safe to print after validation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DanaiConfig {
    pub app_name: String,
    pub log_level: String,
    pub workspace_root: PathBuf,
    pub max_parallel_tasks: usize,
}

impl Default for DanaiConfig {
    fn default() -> Self {
        Self {
            app_name: "DANAI".to_owned(),
            log_level: "info".to_owned(),
            workspace_root: PathBuf::from("."),
            max_parallel_tasks: 2,
        }
    }
}

impl DanaiConfig {
    /// Loads TOML configuration, then applies supported environment overrides.
    pub fn load(path: Option<&Path>) -> Result<Self> {
        let mut config: Self = match path {
            Some(path) => {
                let contents = std::fs::read_to_string(path)
                    .with_context(|| format!("failed to read config file {}", path.display()))?;
                toml::from_str(&contents)
                    .with_context(|| format!("failed to parse config file {}", path.display()))?
            }
            None => Self::default(),
        };

        if let Ok(value) = std::env::var("DANAI_LOG_LEVEL") {
            config.log_level = value;
        }
        if let Ok(value) = std::env::var("DANAI_WORKSPACE_ROOT") {
            config.workspace_root = PathBuf::from(value);
        }
        if let Ok(value) = std::env::var("DANAI_MAX_PARALLEL_TASKS") {
            config.max_parallel_tasks = value
                .parse()
                .context("DANAI_MAX_PARALLEL_TASKS must be a positive integer")?;
        }

        config.validate()?;
        Ok(config)
    }

    /// Rejects unsupported or unsafe runtime settings before startup.
    pub fn validate(&self) -> Result<()> {
        if self.app_name.trim().is_empty() {
            bail!("app_name must not be empty");
        }

        if !matches!(
            self.log_level.to_ascii_lowercase().as_str(),
            "trace" | "debug" | "info" | "warn" | "error"
        ) {
            bail!("log_level must be trace, debug, info, warn, or error");
        }

        if self.max_parallel_tasks == 0 || self.max_parallel_tasks > MAX_PARALLEL_TASKS {
            bail!("max_parallel_tasks must be between 1 and {MAX_PARALLEL_TASKS}");
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_valid() {
        let config = DanaiConfig::default();
        assert!(config.validate().is_ok());
        assert_eq!(config.max_parallel_tasks, 2);
    }

    #[test]
    fn zero_parallel_tasks_are_rejected() {
        let config = DanaiConfig {
            max_parallel_tasks: 0,
            ..DanaiConfig::default()
        };
        assert!(config.validate().is_err());
    }

    #[test]
    fn maximum_parallel_tasks_is_accepted() {
        let config = DanaiConfig {
            max_parallel_tasks: MAX_PARALLEL_TASKS,
            ..DanaiConfig::default()
        };
        assert!(config.validate().is_ok());
    }

    #[test]
    fn excessive_parallel_tasks_are_rejected() {
        let config = DanaiConfig {
            max_parallel_tasks: MAX_PARALLEL_TASKS + 1,
            ..DanaiConfig::default()
        };
        assert!(config.validate().is_err());
    }

    #[test]
    fn invalid_log_level_is_rejected() {
        let config = DanaiConfig {
            log_level: "verbose".to_owned(),
            ..DanaiConfig::default()
        };
        assert!(config.validate().is_err());
    }
}
