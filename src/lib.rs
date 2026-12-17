//! Crate root: module wiring, dispatch, exit status, and panic boundary.

#![cfg_attr(not(windows), deny(unsafe_code))]

mod cli;
mod crypto;
mod error;
mod fsutil;
mod limits;
mod manifest;
mod output;
mod path;
mod phrase;
mod receive;
mod relay;
mod send;
mod source;
mod staging;
mod sys;
mod terminal;
mod transport;

use std::io::{self, IsTerminal, Write};
use std::panic::{self, AssertUnwindSafe};
use std::process::ExitCode;

use crate::cli::{CliAction, Invocation};
use crate::error::{AppError, EXIT_OK, ErrorCode};
use crate::output::Output;

/// Run the selected command and return its stable exit status.
pub fn run() -> ExitCode {
    let status = run_protected(|| execute_action(cli::parse_env()?));
    ExitCode::from(status)
}

/// Hidden process-level hooks for integration tests.
#[doc(hidden)]
pub mod test_support {
    use std::ffi::OsString;

    use super::{cli, execute_action, run_protected};

    /// Execute explicit clap-style arguments (program name first).
    pub fn run_arguments<I, T>(arguments: I) -> u8
    where
        I: IntoIterator<Item = T>,
        T: Into<OsString> + Clone,
    {
        run_protected(move || execute_action(cli::parse_from(arguments)?))
    }
}

fn execute_action(action: CliAction) -> Result<(), AppError> {
    let quiet = match &action {
        CliAction::Run(Invocation::Send(options)) => options.quiet,
        CliAction::Run(Invocation::Receive(options)) => options.quiet,
        _ => false,
    };
    output::configure_quiet(quiet);
    check_terminal_requirements(&action)?;
    match action {
        CliAction::ExitSuccess(text) => write_stdout(&text),
        CliAction::Run(Invocation::Send(options)) => send::run(options),
        CliAction::Run(Invocation::Receive(options)) => receive::run(options),
        CliAction::Run(Invocation::Relay(options)) => relay::run(options.listen),
    }
}

fn write_stdout(text: &str) -> Result<(), AppError> {
    let mut stdout = io::stdout().lock();
    stdout
        .write_all(text.as_bytes())
        .map_err(|_| AppError::from_code(ErrorCode::Io))?;
    stdout.flush().map_err(|_| AppError::from_code(ErrorCode::Io))
}

fn check_terminal_requirements(action: &CliAction) -> Result<(), AppError> {
    let CliAction::Run(invocation) = action else {
        return Ok(());
    };
    let confirmation_needed = match invocation {
        Invocation::Send(options) => !options.yes,
        Invocation::Receive(options) => !options.yes,
        Invocation::Relay(_) => false,
    };
    if confirmation_needed && (!io::stdin().is_terminal() || !io::stderr().is_terminal()) {
        return Err(AppError::new(
            ErrorCode::Tty,
            "Confirmation requires terminal stdin and stderr; run in a terminal or pass -y explicitly",
        ));
    }
    Ok(())
}

fn run_protected<F>(operation: F) -> u8
where
    F: FnOnce() -> Result<(), AppError>,
{
    let previous_hook = panic::take_hook();
    panic::set_hook(Box::new(|_| {}));
    let caught = panic::catch_unwind(AssertUnwindSafe(move || finish(operation())));
    let status = match caught {
        Ok(status) => status,
        Err(_) => finish(Err(AppError::from_code(ErrorCode::Internal))),
    };
    panic::set_hook(previous_hook);
    status
}

fn finish(result: Result<(), AppError>) -> u8 {
    match result {
        Ok(()) => EXIT_OK,
        Err(error) => {
            let status = error.exit_code();
            Output::new(false).error(&error);
            status
        }
    }
}
