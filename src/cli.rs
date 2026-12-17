//! Command-line surface, redacted parsing, and argument-combination checks.

use std::ffi::OsString;
use std::net::{Ipv4Addr, SocketAddrV4};
use std::path::PathBuf;

use clap::error::ErrorKind;
use clap::{Parser, Subcommand};

use crate::error::{AppError, ErrorCode};
use crate::transport::{parse_relay_listen, parse_relay_target, parse_send_listen};

#[derive(Parser)]
#[command(
    name = "phrase-ferry",
    bin_name = "phrase-ferry",
    version,
    about = "Send files and folders with one shared phrase over a LAN or self-hosted relay",
    disable_help_subcommand = true,
    propagate_version = true,
    color = clap::ColorChoice::Never
)]
struct RawCli {
    #[command(subcommand)]
    command: RawSubcommand,
}

#[derive(Subcommand)]
enum RawSubcommand {
    /// Send one local file or directory.
    Send {
        /// Local file or directory to send.
        #[arg(value_name = "PATH")]
        path: PathBuf,

        /// Direct-listen IPv4 address and port (default 127.0.0.1:0).
        #[arg(long, value_name = "IP:PORT", conflicts_with = "relay")]
        listen: Option<String>,

        /// Relay IPv4 address and port.
        #[arg(long, value_name = "IP:PORT", conflicts_with = "listen")]
        relay: Option<String>,

        /// Skip this side's confirmation.
        #[arg(short = 'y', long = "yes")]
        yes: bool,

        /// Disable periodic progress output.
        #[arg(long)]
        quiet: bool,
    },
    /// Receive a transfer using a shared phrase.
    Receive {
        /// Existing output directory (default current directory).
        #[arg(short = 'o', long = "output", value_name = "DIR")]
        output: Option<PathBuf>,

        /// Resume a matching partial batch.
        #[arg(long)]
        resume: bool,

        /// Skip this side's confirmation.
        #[arg(short = 'y', long = "yes")]
        yes: bool,

        /// Read one phrase line from stdin; requires -y.
        #[arg(long = "phrase-stdin")]
        phrase_stdin: bool,

        /// Disable periodic progress output.
        #[arg(long)]
        quiet: bool,
    },
    /// Run a self-hosted pairing relay.
    Relay {
        /// Listen IPv4 address and port (default 127.0.0.1:7447).
        #[arg(long, value_name = "IP:PORT")]
        listen: Option<String>,
    },
}

#[derive(Clone, Copy)]
pub(crate) enum SendRoute {
    Direct { listen: SocketAddrV4 },
    Relay { endpoint: SocketAddrV4 },
}

pub(crate) struct SendOptions {
    pub(crate) path: PathBuf,
    pub(crate) route: SendRoute,
    pub(crate) yes: bool,
    pub(crate) quiet: bool,
}

pub(crate) struct ReceiveOptions {
    pub(crate) output: PathBuf,
    pub(crate) resume: bool,
    pub(crate) yes: bool,
    pub(crate) phrase_stdin: bool,
    pub(crate) quiet: bool,
}

pub(crate) struct RelayOptions {
    pub(crate) listen: SocketAddrV4,
}

pub(crate) enum Invocation {
    Send(SendOptions),
    Receive(ReceiveOptions),
    Relay(RelayOptions),
}

pub(crate) enum CliAction {
    Run(Invocation),
    ExitSuccess(String),
}

pub(crate) fn parse_env() -> Result<CliAction, AppError> {
    parse_from(std::env::args_os())
}

pub(crate) fn parse_from<I, T>(arguments: I) -> Result<CliAction, AppError>
where
    I: IntoIterator<Item = T>,
    T: Into<OsString> + Clone,
{
    match RawCli::try_parse_from(arguments) {
        Ok(raw) => Ok(CliAction::Run(convert(raw)?)),
        Err(error) => match error.kind() {
            ErrorKind::DisplayHelp | ErrorKind::DisplayVersion => Ok(CliAction::ExitSuccess(error.to_string())),
            ErrorKind::MissingSubcommand => Err(usage("A subcommand is required; use --help for usage")),
            _ => Err(usage("Invalid command line; use --help for usage")),
        },
    }
}

fn convert(raw: RawCli) -> Result<Invocation, AppError> {
    match raw.command {
        RawSubcommand::Send {
            path,
            listen,
            relay,
            yes,
            quiet,
        } => {
            let route = match (listen, relay) {
                (None, Some(relay)) => SendRoute::Relay {
                    endpoint: parse_relay_target(&relay)?,
                },
                (Some(listen), None) => SendRoute::Direct {
                    listen: parse_send_listen(&listen)?,
                },
                (None, None) => SendRoute::Direct {
                    listen: SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0),
                },
                (Some(_), Some(_)) => {
                    return Err(usage("Options --listen and --relay cannot be used together"));
                }
            };
            Ok(Invocation::Send(SendOptions {
                path,
                route,
                yes,
                quiet,
            }))
        }
        RawSubcommand::Receive {
            output,
            resume,
            yes,
            phrase_stdin,
            quiet,
        } => {
            if phrase_stdin && !yes {
                return Err(usage("Option --phrase-stdin requires -y"));
            }
            Ok(Invocation::Receive(ReceiveOptions {
                output: output.unwrap_or_else(|| PathBuf::from(".")),
                resume,
                yes,
                phrase_stdin,
                quiet,
            }))
        }
        RawSubcommand::Relay { listen } => {
            let listen = match listen {
                Some(value) => parse_relay_listen(&value)?,
                None => SocketAddrV4::new(Ipv4Addr::LOCALHOST, 7447),
            };
            Ok(Invocation::Relay(RelayOptions { listen }))
        }
    }
}

fn usage(message: &'static str) -> AppError {
    AppError::new(ErrorCode::Usage, message)
}
