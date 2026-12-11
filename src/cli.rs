// SPDX-License-Identifier: AGPL-3.0-only

use clap::{Parser, Subcommand};

#[derive(Parser)]
#[command(
    name = "paperwing",
    version,
    about = "Paperwing email marketing platform"
)]
pub struct Cli {
    /// Defaults to `serve` when omitted.
    #[command(subcommand)]
    pub command: Option<Command>,
}

#[derive(Subcommand)]
pub enum Command {
    /// Run the HTTP server (default). Does NOT send: run `paperwing worker` or `paperwing all` for that
    Serve,
    /// Run the send worker alone
    Worker,
    /// Run the HTTP server and the send worker in one process
    All,
    /// Apply pending database migrations and exit
    Migrate,
    /// Print the OpenAPI spec as JSON and exit
    Openapi,
    /// Manage the secret key
    #[command(subcommand)]
    Keys(KeysCommand),
    /// Account administration (reads the password from the first line of stdin)
    #[command(subcommand)]
    Admin(AdminCommand),
    /// Move another system's lists, contacts, unsubscribes and bounces into a workspace
    #[command(subcommand)]
    Import(ImportCommand),
}

#[derive(Subcommand)]
pub enum ImportCommand {
    /// Read an Interspire Email Marketer 6 database (read-only)
    Interspire {
        /// MySQL URL; prefer the environment variable, a URL on the command line shows in `ps`
        #[arg(long, env = "PAPERWING_IMPORT_MYSQL_URL", hide_env_values = true)]
        mysql_url: String,
        #[arg(long, default_value = "email_")]
        table_prefix: String,
        /// Slug of the workspace to import into
        #[arg(long)]
        workspace: String,
        /// Do everything, report the counts, and roll it back
        #[arg(long)]
        dry_run: bool,
    },
    /// Read a listmonk (v2 or later) Postgres database (read-only)
    Listmonk {
        #[arg(long, env = "PAPERWING_IMPORT_LISTMONK_URL", hide_env_values = true)]
        database_url: String,
        #[arg(long)]
        workspace: String,
        #[arg(long)]
        dry_run: bool,
    },
}

#[derive(Subcommand)]
pub enum KeysCommand {
    /// Print a new random PAPERWING_SECRET_KEY value
    Generate,
}

#[derive(Subcommand)]
pub enum AdminCommand {
    /// Create a user and print its id; the password is the first line of stdin
    CreateUser {
        #[arg(long)]
        email: String,
        #[arg(long)]
        instance_admin: bool,
    },
    /// Set a user's password from the first line of stdin and sign them out everywhere
    ResetPassword {
        #[arg(long)]
        email: String,
    },
    /// Turn off a user's TOTP, delete their recovery codes and sign them out everywhere
    DisableMfa {
        #[arg(long)]
        email: String,
    },
}
