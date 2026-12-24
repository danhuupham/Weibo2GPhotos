//! Standalone Studio demo. Never install the native credential store or start the CLI.
use std::io::{self, Write};

use clap::{Parser, ValueEnum};
use w2g_db::demo::Scenario;

#[derive(Clone, Copy, ValueEnum)]
enum Library {
    Empty,
    Normal,
    Large,
    Errors,
    Edge,
}

#[derive(Parser)]
#[command(about = "Open a temporary Studio library offline. Large creates 2 million rows.")]
struct Args {
    #[arg(value_enum, default_value = "normal")]
    library: Library,
    /// Window size in logical pixels.
    #[arg(long, default_value = "1600x900", value_parser = ["960x560", "1440x900", "1600x900"])]
    size: String,
    /// Validate the library without opening a window.
    #[arg(long)]
    check: bool,
    /// Check native numeric shaping and Han fallback with an installed proportional font.
    #[arg(long, conflicts_with = "check")]
    check_typography: Option<String>,
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args = Args::parse();
    if let Some(family) = args.check_typography {
        return weibo2gphotos::desktop::demo::check_typography(family);
    }
    let scenario = match args.library {
        Library::Empty => Scenario::Empty,
        Library::Normal => Scenario::Normal,
        Library::Large => Scenario::Large,
        Library::Errors => Scenario::Errors,
        Library::Edge => Scenario::Edge,
    };
    let size = match args.size.as_str() {
        "960x560" => (960., 560.),
        "1440x900" => (1440., 900.),
        _ => (1600., 900.),
    };
    let (albums, per_album) = scenario.dimensions();
    writeln!(
        io::stdout(),
        "Offline demo {scenario:?} · {albums} albums · {} photos",
        albums * per_album
    )?;
    weibo2gphotos::desktop::demo::run(scenario, size, args.check)?;
    writeln!(io::stdout(), "Demo finished. Temporary library closed.")?;
    Ok(())
}
