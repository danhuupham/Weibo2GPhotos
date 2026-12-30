//! No library, credentials, configuration writes, network access or model download.
use super::{OutputArgs, dispatch::CliIo};
use crate::error::AppError;
use clap::{Args, Subcommand};
use serde::Serialize;
use std::path::PathBuf;
use w2g_core::config_profiles::InferenceDevice;
use w2g_sync::sync_run::{check_inference, inference_adapters};

#[derive(Debug, Args)]
pub struct InferenceArgs {
    #[command(subcommand)]
    action: Action,
}

#[derive(Debug, Subcommand)]
enum Action {
    /// List individually selectable, usable hardware GPUs and their configuration values.
    List(OutputArgs),
    /// Run a fixed synthetic portrait through a locally cached, verified YuNet model.
    Check {
        #[arg(long, value_name = "FILE")]
        model: PathBuf,
        /// auto, cpu, or a gpu:<adapter-key> value from inference list.
        #[arg(long, default_value = "auto", value_parser = device)]
        device: InferenceDevice,
        #[command(flatten)]
        output: OutputArgs,
    },
}

fn device(s: &str) -> Result<InferenceDevice, &'static str> {
    InferenceDevice::try_from(s.to_owned())
}

#[derive(Serialize)]
struct Adapter {
    device: InferenceDevice,
    name: String,
}

impl InferenceArgs {
    pub(super) const fn output(&self) -> &OutputArgs {
        match &self.action {
            Action::List(output) | Action::Check { output, .. } => output,
        }
    }

    pub(super) fn run(&self, io: &mut CliIo<'_>) -> Result<i32, AppError> {
        match &self.action {
            Action::List(_) => {
                let rows: Vec<_> = inference_adapters()
                    .map_err(w2g_sync::SyncError::from)?
                    .into_iter()
                    .map(|(key, name)| Adapter {
                        device: InferenceDevice::Gpu(key),
                        name,
                    })
                    .collect();
                if let Some(format) = io.format {
                    format.write(io.out, &rows)?;
                } else if rows.is_empty() {
                    writeln!(
                        io.out,
                        "No individually selectable GPUs. Auto and CPU remain available."
                    )?;
                } else {
                    for row in rows {
                        writeln!(io.out, "{}: {}", String::from(row.device), row.name)?;
                    }
                }
            }
            Action::Check { model, device, .. } => {
                let report = check_inference(model, device).map_err(w2g_sync::SyncError::from)?;
                if let Some(format) = io.format {
                    format.write(io.out, &serde_json::json!({"requested_device":device,"effective_backend":report.backend.as_str(),"effective_device":report.device,"face_count":report.face_count}))?;
                } else {
                    writeln!(
                        io.out,
                        "Requested: {}; effective: {} ({}); synthetic faces: {}",
                        String::from(device.clone()),
                        report
                            .device
                            .as_deref()
                            .unwrap_or("automatic GPU (no persistent identifier)"),
                        report.backend.as_str(),
                        report.face_count
                    )?;
                }
            }
        }
        Ok(0)
    }
}
