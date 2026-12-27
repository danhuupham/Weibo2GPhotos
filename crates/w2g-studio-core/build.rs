//! Notify Cargo when compile-time `rust-i18n` locale catalogs change.

fn main() {
    println!("cargo:rerun-if-changed=locales");
}
