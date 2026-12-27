//! Developer-only native fixture, never accepts a user database or credentials.

fn main() -> Result<(), Box<dyn std::error::Error>> {
    w2g_studio::demo::run_active_vacuum_close_fixture()
}
