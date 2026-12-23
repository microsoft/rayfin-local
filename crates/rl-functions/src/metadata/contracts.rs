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
    inputs: Arc<Mutex<Vec<PathBuf>>>,
}

#[derive(Deserialize)]
struct Generated {
    available: bool,
    reason: Option<String>,
    #[serde(default)]
    inputs: Vec<PathBuf>,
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
        self.inputs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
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
        *self
            .inputs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = result
            .inputs
            .into_iter()
            .flat_map(|path| {
                let canonical = std::fs::canonicalize(&path)
                    .ok()
                    .filter(|other| other != &path);
                std::iter::once(path).chain(canonical)
            })
            .collect();
        Ok(())
    }
}

/// Include app-local referenced types/configs and the generator's secret declarations.
pub(crate) fn project_root(functions_dir: &Path) -> PathBuf {
    functions_dir
        .ancestors()
        .find(|dir| dir.join("rayfin/rayfin.yml").is_file())
        .unwrap_or(functions_dir)
        .to_owned()
}
