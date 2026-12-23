//! The app-installed shared generator owns frontend contracts and worker metadata together.

use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use rl_node::{Helper, LineSink, NodeRuntime};
use serde::Deserialize;

use super::{MetadataError, node_path};

const HELPER: Helper = Helper::new(
    "functions-contracts",
    include_str!("../../../../js/functions-contracts.mjs"),
);

#[derive(Clone, Debug)]
pub struct ContractsConfig {
    pub node: NodeRuntime,
    pub cache_dir: PathBuf,
    inputs: Arc<Mutex<Inputs>>,
}

#[derive(Debug, Default)]
struct Inputs {
    last_good: Vec<PathBuf>,
    discovered: Vec<PathBuf>,
}

#[derive(Deserialize)]
struct Generated {
    available: bool,
    reason: Option<String>,
    inputs: Option<Vec<PathBuf>>,
    error: Option<String>,
}

impl ContractsConfig {
    pub fn new(node: NodeRuntime, cache_dir: PathBuf) -> Self {
        Self {
            node,
            cache_dir,
            inputs: Arc::default(),
        }
    }

    pub(crate) fn inputs(&self) -> Vec<PathBuf> {
        let inputs = self
            .inputs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut paths = inputs.last_good.clone();
        paths.extend(inputs.discovered.iter().cloned());
        paths.sort();
        paths.dedup();
        paths
    }

    pub(crate) fn built(&self) {
        let mut inputs = self
            .inputs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        inputs.last_good = inputs.discovered.clone();
    }

    async fn run(
        &self,
        functions_dir: &Path,
        sink: LineSink,
        probe: bool,
    ) -> Result<Generated, MetadataError> {
        let dir = node_path(functions_dir);
        rl_node::run_helper(
            &self.node,
            &HELPER,
            &self.cache_dir,
            &dir,
            &serde_json::json!({ "functionsDir": dir, "probe": probe }),
            sink,
        )
        .await
        .map_err(|source| MetadataError::Node { dir, source })
    }

    pub async fn available(
        &self,
        functions_dir: &Path,
        sink: LineSink,
    ) -> Result<bool, MetadataError> {
        let result = self.run(functions_dir, sink, true).await?;
        if !result.available {
            tracing::warn!(
                "{}; frontend Functions contracts are NOT generated. Install an \
                 @microsoft/rayfin-tools-common version exporting \
                 generateFunctionsContracts in the app or Functions package and restart \
                 rayfin-local. Using legacy \
                 runtime metadata only.",
                result.reason.unwrap_or_default()
            );
        }
        Ok(result.available)
    }

    pub async fn generate(
        &self,
        functions_dir: &Path,
        sink: LineSink,
    ) -> Result<(), MetadataError> {
        let result = self.run(functions_dir, sink, false).await?;
        if !result.available {
            return Err(MetadataError::Generate {
                dir: functions_dir.to_owned(),
                message: "the shared Functions generator is no longer installed; restore \
                          @microsoft/rayfin-tools-common in the app dependencies"
                    .into(),
            });
        }
        if let Some(inputs) = result.inputs {
            self.inputs
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .discovered = inputs.iter().flat_map(|path| path_forms(path)).collect();
        }
        if let Some(message) = result.error {
            return Err(MetadataError::Generate {
                dir: functions_dir.to_owned(),
                message,
            });
        }
        Ok(())
    }
}

/// Keep both configured paths and real paths, even when a missing suffix cannot be canonicalized.
pub(crate) fn path_forms(path: &Path) -> Vec<PathBuf> {
    let mut forms = vec![path.to_owned()];
    if let Some(canonical) = path.ancestors().find_map(|ancestor| {
        std::fs::canonicalize(ancestor).ok().map(|base| {
            let suffix = path.strip_prefix(ancestor).unwrap();
            if suffix.as_os_str().is_empty() {
                base
            } else {
                base.join(suffix)
            }
        })
    }) && canonical != path
    {
        forms.push(canonical);
    }
    forms
}

/// Locate the app's config directories, including when rayfin.yml has not been created yet.
pub(crate) fn project_root(functions_dir: &Path) -> PathBuf {
    functions_dir
        .ancestors()
        .find(|dir| dir.join("rayfin").is_dir())
        .or_else(|| {
            functions_dir
                .ancestors()
                .skip(1)
                .find(|dir| dir.join("package.json").is_file())
        })
        .unwrap_or(functions_dir)
        .to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_inputs_keep_both_configured_and_canonical_parent_paths() {
        let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
        let real = dir.path().join("real");
        let alias = dir.path().join("alias");
        std::fs::create_dir(&real).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&real, &alias).unwrap();
        #[cfg(windows)]
        assert!(
            std::process::Command::new("cmd")
                .args(["/d", "/c", "mklink", "/J"])
                .arg(&alias)
                .arg(&real)
                .stdout(std::process::Stdio::null())
                .status()
                .unwrap()
                .success()
        );
        let missing = alias.join("nested").join("dto.ts");
        let forms = path_forms(&missing);
        assert!(forms.contains(&missing));
        assert!(
            forms.contains(
                &std::fs::canonicalize(&real)
                    .unwrap()
                    .join("nested")
                    .join("dto.ts")
            )
        );
        std::fs::remove_dir(&alias)
            .or_else(|_| std::fs::remove_file(&alias))
            .unwrap();
    }
}
