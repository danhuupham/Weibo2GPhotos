//! Inspect and edit the same typed configuration used by Studio.
use super::{OutputArgs, dispatch::CliIo};
use crate::error::AppError;
use clap::{Args, Subcommand};
use std::path::Path;
use w2g_core::config::{apply_config_fields, load_config_doc, render_config_toml};
use w2g_core::config_profiles::{
    COLLECTION_CHOICES, ConfigDocument, ConfigError, selected_collections, validate_config_doc,
};
use w2g_desktop::config_service::validate_schedule_trigger;
use w2g_platform::{desktop_config::edit_library_settings, lock::acquire_config_lock};

#[derive(Debug, Args)]
pub struct ConfigArgs {
    #[command(subcommand)]
    action: Action,
}

#[derive(Debug, Subcommand)]
enum Action {
    /// Show saved settings with defaults, including private search rules and album names.
    Show(OutputArgs),
    /// List the accepted --collection titles.
    Collections(OutputArgs),
    /// Apply one or more section.key=TOML assignments together.
    Set(Edits),
}

#[derive(Debug, Args)]
struct Edits {
    #[arg(value_name = "SECTION.KEY=VALUE")]
    fields: Vec<String>,
    /// Reset a key to its default. Repeat for more keys.
    #[arg(long, value_name = "SECTION.KEY")]
    unset: Vec<String>,
    /// Replace the collection list. Repeat once per selected title.
    #[arg(long = "collection", value_parser = clap::builder::PossibleValuesParser::new(COLLECTION_CHOICES), ignore_case = true)]
    collections: Vec<String>,
    #[command(flatten)]
    output: OutputArgs,
}

impl Edits {
    fn apply(&self, doc: &mut ConfigDocument) -> Result<(), ConfigError> {
        if self.fields.is_empty() && self.unset.is_empty() && self.collections.is_empty() {
            return Err(ConfigError::Validation(
                "Specify a setting, --collection or --unset.".into(),
            ));
        }
        let mut edited = apply_config_fields(doc, &self.fields, &self.unset)?;
        if !self.collections.is_empty() {
            if self
                .unset
                .iter()
                .any(|key| key.trim() == "search_trash.collections")
            {
                return Err(ConfigError::Validation(
                    "Cannot select and clear collections together.".into(),
                ));
            }
            edited.search_trash.collections = selected_collections(&self.collections)?;
        }
        let next = &edited.desktop;
        if next != &doc.desktop {
            validate_schedule_trigger(
                "Sync",
                next.auto_sync_enabled,
                &next.auto_sync_times,
                next.auto_sync_interval_hours,
            )?;
            validate_schedule_trigger(
                "Scheduled Cleanup",
                next.auto_trash_enabled,
                &next.auto_trash_times,
                next.auto_trash_interval_hours,
            )?;
        }
        *doc = edited;
        Ok(())
    }
}

impl ConfigArgs {
    pub(super) const fn output(&self) -> &OutputArgs {
        match &self.action {
            Action::Show(output) | Action::Collections(output) => output,
            Action::Set(args) => &args.output,
        }
    }

    pub(super) fn run(&self, path: &Path, io: &mut CliIo<'_>) -> Result<i32, AppError> {
        let doc = match &self.action {
            Action::Collections(_) => {
                if let Some(format) = io.format {
                    format.write(io.out, &COLLECTION_CHOICES)?;
                } else {
                    writeln!(io.out, "{}", COLLECTION_CHOICES.join("\n"))?;
                }
                return Ok(0);
            }
            Action::Show(_) => {
                let doc = load_config_doc(path)?;
                validate_config_doc(&doc)?;
                doc
            }
            Action::Set(args) => {
                let _guard = acquire_config_lock(path)?;
                edit_library_settings(path, |doc| args.apply(doc))?;
                if let Some(format) = io.format {
                    format.write(io.out, &serde_json::json!({"ok":true}))?;
                } else {
                    writeln!(io.out, "Saved {}", path.display())?;
                }
                return Ok(0);
            }
        };
        if let Some(format) = io.format {
            format.write(io.out, &doc)?;
        } else {
            write!(io.out, "{}", render_config_toml(&doc)?)?;
        }
        Ok(0)
    }
}
