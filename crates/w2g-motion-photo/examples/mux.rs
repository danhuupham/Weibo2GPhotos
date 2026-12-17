//! Local example for testing the muxed output in an independent reader.

use std::{env, fs, io::Write};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let paths: Vec<_> = env::args_os().skip(1).collect();
    let [still, clip, output] = paths.as_slice() else {
        return Err("usage: mux STILL.jpg CLIP.mp4 OUTPUT.jpg".into());
    };
    let bytes = w2g_motion_photo::mux_jpeg(&fs::read(still)?, &fs::read(clip)?)?;
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(output)?
        .write_all(&bytes)?;
    Ok(())
}
