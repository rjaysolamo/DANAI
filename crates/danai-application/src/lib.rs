//! Application-level use cases and startup validation.

#![forbid(unsafe_code)]

use anyhow::Result;
use danai_config::DanaiConfig;

/// Read-only status exposed by the application layer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApplicationStatus {
    pub name: String,
    pub version: &'static str,
    pub workspace_root: String,
    pub max_parallel_tasks: usize,
}

/// Application facade with no hidden global state.
#[derive(Debug, Clone)]
pub struct Application {
    config: DanaiConfig,
}

impl Application {
    /// Creates an application after validating its runtime configuration.
    pub fn new(config: DanaiConfig) -> Result<Self> {
        config.validate()?;
        Ok(Self { config })
    }

    /// Returns a safe, read-only status snapshot.
    #[must_use]
    pub fn status(&self) -> ApplicationStatus {
        ApplicationStatus {
            name: self.config.app_name.clone(),
            version: env!("CARGO_PKG_VERSION"),
            workspace_root: self.config.workspace_root.display().to_string(),
            max_parallel_tasks: self.config.max_parallel_tasks,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_reports_validated_configuration() {
        let app = Application::new(DanaiConfig::default())
            .expect("default configuration should be valid");
        let status = app.status();
        assert_eq!(status.name, "DANAI");
        assert_eq!(status.max_parallel_tasks, 2);
    }
}
