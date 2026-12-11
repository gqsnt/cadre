//! Operations commands and an extension point for application commands.

use std::{
    ffi::OsString,
    future::Future,
    io::{self, Write},
    path::{Path, PathBuf},
};

use cadre_jobs::shutdown_signal;
use clap::{Parser, Subcommand};
use tokio::net::TcpListener;

use crate::{App, Config, Error, Profile, Result};

/// Application commands mounted under the `cli` subcommand.
pub trait CliCommands: Subcommand + Send + Sync + 'static {
    fn run(self, app: &App) -> impl Future<Output = Result<()>> + Send;
}

/// The default command set for applications with only Cadre operations.
#[derive(Debug, Subcommand)]
pub enum NoCliCommands {}

impl CliCommands for NoCliCommands {
    async fn run(self, _: &App) -> Result<()> {
        match self {}
    }
}

/// Parsed application command line.
#[derive(Debug, Parser)]
pub struct Cli<C: Subcommand = NoCliCommands> {
    /// Explicit path to the Cadre configuration file.
    #[arg(long, global = true)]
    pub config: Option<PathBuf>,
    /// Explicit path to the Cadre secrets file.
    #[arg(long, global = true)]
    pub secrets: Option<PathBuf>,
    #[command(subcommand)]
    pub command: CadreCommand<C>,
}

impl<C: Subcommand> Cli<C> {
    /// Parses the process arguments, including clap's help and error handling.
    pub fn parse() -> Self {
        <Self as Parser>::parse()
    }

    /// Parses arguments including the binary name.
    pub fn try_parse_from<I, T>(iter: I) -> std::result::Result<Self, clap::Error>
    where
        I: IntoIterator<Item = T>,
        T: Into<OsString> + Clone,
    {
        <Self as Parser>::try_parse_from(iter)
    }

    /// Loads configuration with the current working directory as the default.
    pub fn load_config(&self) -> Result<Config> {
        self.load_config_from(Path::new("."))
    }

    /// Loads configuration, defaulting to `cadre.toml` under `default_dir`.
    pub fn load_config_from(&self, default_dir: &Path) -> Result<Config> {
        let config_path = self
            .config
            .clone()
            .unwrap_or_else(|| default_dir.join("cadre.toml"));
        Ok(Config::load_files(config_path, self.secrets.as_deref())?)
    }
}

/// Built-in operations and the namespace for application commands.
#[derive(Debug, Subcommand)]
pub enum CadreCommand<C: Subcommand = NoCliCommands> {
    /// Serve HTTP and start all configured workers and cron.
    Serve,
    /// Serve HTTP only.
    ServeHttp,
    /// Run worker pools.
    Worker {
        /// Comma-separated queue names. Defaults to all configured queues.
        #[arg(long, value_delimiter = ',')]
        queues: Vec<String>,
    },
    /// Run the cron scheduler.
    Cron,
    /// Apply database migrations.
    Migrate,
    /// Run the application's seeder in development or test.
    Seed,
    /// Probe all opened databases.
    Check,
    /// Show registered routes, databases, queues, jobs, and crons.
    #[command(alias = "routes")]
    Describe {
        /// Emit JSON.
        #[arg(long)]
        json: bool,
    },
    /// Run an application command.
    Cli {
        #[command(subcommand)]
        command: C,
    },
}

impl App {
    /// Runs an operations or application command, writing operations output to stdout.
    pub async fn run<C: CliCommands>(&self, cli: Cli<C>) -> Result<()> {
        self.run_with_output(cli, io::stdout()).await
    }

    /// Runs a command with an explicit destination for operations output.
    pub async fn run_with_output<C: CliCommands>(
        &self,
        cli: Cli<C>,
        mut output: impl Write,
    ) -> Result<()> {
        if self.supervisor_handle().is_draining()
            && matches!(
                &cli.command,
                CadreCommand::Serve
                    | CadreCommand::ServeHttp
                    | CadreCommand::Worker { .. }
                    | CadreCommand::Cron
            )
        {
            return Err(Error::msg("application is already draining"));
        }
        match cli.command {
            CadreCommand::Serve => self.serve_configured(true).await?,
            CadreCommand::ServeHttp => self.serve_configured(false).await?,
            CadreCommand::Worker { queues } => self.run_configured_workers(&queues).await?,
            CadreCommand::Cron => {
                self.run_cron_until_ref(shutdown_signal()).await?;
            }
            CadreCommand::Migrate => {
                self.migrate_all().await?;
            }
            CadreCommand::Seed => {
                if self.profile() == Profile::Production {
                    return Err(Error::msg("refusing to seed in Production"));
                }
                let seed = self
                    .seeder
                    .as_ref()
                    .ok_or_else(|| Error::msg("no seeder registered"))?;
                seed(self).await?;
            }
            CadreCommand::Check => {
                self.check_databases().await?;
                writeln!(output, "OK")?;
            }
            CadreCommand::Describe { json } => self.write_description(json, output)?,
            CadreCommand::Cli { command } => command.run(self).await?,
        }
        Ok(())
    }

    pub(crate) async fn serve_configured(&self, background: bool) -> Result<()> {
        let listener = TcpListener::bind(self.bind_addr()).await?;
        if background {
            self.serve_until_ref(listener, shutdown_signal()).await?;
        } else {
            self.serve_http_until_ref(listener, shutdown_signal())
                .await?;
        }
        Ok(())
    }

    pub(crate) async fn run_configured_workers(&self, queues: &[String]) -> Result<()> {
        if queues.is_empty() && self.queue_names().is_empty() {
            return Err(Error::msg("no worker queues configured"));
        }
        let names: Vec<_> = queues.iter().map(String::as_str).collect();
        let filter = (!names.is_empty()).then_some(names.as_slice());
        self.run_workers_until_ref(filter, shutdown_signal())
            .await?;
        Ok(())
    }

    pub(crate) fn write_description(&self, json: bool, mut out: impl Write) -> Result<()> {
        let description = self.describe();
        if json {
            serde_json::to_writer_pretty(&mut out, &description)?;
            writeln!(out)?;
        } else {
            write!(out, "{description}")?;
        }
        Ok(())
    }
}
