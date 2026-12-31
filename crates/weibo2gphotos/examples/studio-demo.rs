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

#[derive(Clone, Copy, ValueEnum)]
enum ReadmeTheme {
    Light,
    Dark,
}

impl From<ReadmeTheme> for w2g_studio::demo::ReadmeTheme {
    fn from(theme: ReadmeTheme) -> Self {
        match theme {
            ReadmeTheme::Light => Self::Light,
            ReadmeTheme::Dark => Self::Dark,
        }
    }
}

#[derive(Clone, Copy, ValueEnum)]
enum NativeScale {
    #[value(name = "125")]
    Percent125,
    #[value(name = "150")]
    Percent150,
}

impl NativeScale {
    const fn factor(self) -> f32 {
        match self {
            Self::Percent125 => 1.25,
            Self::Percent150 => 1.5,
        }
    }
}

#[derive(Parser)]
#[command(about = "Open a temporary Studio library offline. Large creates 2 million rows.")]
struct Args {
    #[arg(value_enum, default_value = "normal")]
    library: Library,
    /// Window size in logical pixels.
    #[arg(long, default_value = "1600x900", value_parser = ["960x560", "1280x720", "1440x900", "1600x900"])]
    size: String,
    /// Seed the matching English appearance for documentation screenshots.
    #[arg(long, value_enum, conflicts_with = "check_typography")]
    readme_theme: Option<ReadmeTheme>,
    /// Validate the library without opening a window.
    #[arg(long)]
    check: bool,
    /// Check native numeric shaping and Han fallback with an installed proportional font.
    #[arg(long, conflicts_with = "check")]
    check_typography: Option<String>,
    /// Require an actual native 125% or 150% scale, then wait for compositor Close.
    #[arg(long, requires = "check_typography", value_enum)]
    expect_native_scale: Option<NativeScale>,
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args = Args::parse();
    if let Some(family) = args.check_typography {
        return w2g_studio::demo::check_typography(
            family,
            args.expect_native_scale.map(NativeScale::factor),
        );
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
        "1280x720" => (1280., 720.),
        "1440x900" => (1440., 900.),
        _ => (1600., 900.),
    };
    let (albums, per_album) = scenario.dimensions();
    writeln!(
        io::stdout(),
        "Offline demo {scenario:?} · {albums} albums · {} photos",
        albums * per_album
    )?;
    w2g_studio::demo::run(
        scenario,
        size,
        args.check,
        args.readme_theme.map(Into::into),
    )?;
    writeln!(io::stdout(), "Demo finished. Temporary library closed.")?;
    Ok(())
}
