use super::{CliIo, CliPaths};
use crate::cli::AuthSubcommand;
use crate::cli::auth::{
    cmd_auth_clear, cmd_auth_google_login_with_reader, cmd_auth_qr_login, cmd_auth_set_with_reader,
    cmd_auth_status,
};
use crate::error::AppError;
use std::sync::Arc;
use w2g_core::shutdown::GracefulShutdown;
use w2g_platform::signal::install_signal_handler;

pub(super) fn dispatch_auth_command(
    paths: &CliPaths,
    auth_cmd: &crate::cli::AuthCmdArgs,
    io: &mut CliIo<'_>,
) -> Result<i32, AppError> {
    let store = w2g_core::credentials::default_credential_store();
    match &auth_cmd.action {
        AuthSubcommand::Status(_) => cmd_auth_status(&paths.app_home, store, io.format, io.out),
        AuthSubcommand::Set(args) => {
            let stdin = std::io::stdin();
            let mut locked = stdin.lock();
            cmd_auth_set_with_reader(store.as_ref(), args.target, &mut locked, io.format, io.out)
        }
        AuthSubcommand::Clear(args) => {
            cmd_auth_clear(store.as_ref(), args.target, io.format, io.out)
        }
        AuthSubcommand::QrLogin(_) => {
            let shutdown = Arc::new(GracefulShutdown::new());
            let _signal_guard = install_signal_handler(&shutdown);
            let stop = shutdown.stop_event.clone();
            cmd_auth_qr_login(store.as_ref(), &stop, io.format, io.out, io.err)
        }
        AuthSubcommand::GoogleLogin(args) => {
            let shutdown = Arc::new(GracefulShutdown::new());
            let _signal_guard = install_signal_handler(&shutdown);
            let stop = shutdown.stop_event.clone();
            let stdin = std::io::stdin();
            let mut locked = stdin.lock();
            cmd_auth_google_login_with_reader(
                store.as_ref(),
                &paths.app_home,
                &paths.db_path,
                args,
                &mut locked,
                &stop,
                io.format,
                io.out,
            )
        }
    }
}
