mod config;
mod indexer;
mod manifest;
mod parser;
mod search;
mod server;
mod store;

use std::path::PathBuf;

use anyhow::Result;
use clap::{Parser, Subcommand};
use serde_json::Value;

use crate::config::Config;
use crate::search::SearchQuery;

/// Cross-repo code AST indexer, dependency graph, and search MCP server
#[derive(Parser)]
#[command(name = "kvasir")]
struct Cli {
    /// Path to SQLite index database
    #[arg(long)]
    db: Option<PathBuf>,
    /// Optional Zoekt webserver base URL (e.g. http://127.0.0.1:6070)
    #[arg(long)]
    zoekt_url: Option<String>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Index one or more local repository directories
    Index {
        /// Repository paths to index
        #[arg(required = true)]
        paths: Vec<String>,
        /// Parser threads (default: one per CPU)
        #[arg(long)]
        workers: Option<usize>,
    },
    /// Show indexed repository statistics
    Stats,
    /// Search code across indexed repositories
    Search {
        /// Search string or regex
        query: String,
        #[arg(long)]
        repo: Option<String>,
        #[arg(long)]
        lang: Option<String>,
        #[arg(long)]
        regex: bool,
        #[arg(long)]
        case_sensitive: bool,
        #[arg(long, default_value_t = 30)]
        limit: i64,
    },
    /// Find symbol definitions
    Symbol {
        /// Symbol name or substring
        name: String,
        #[arg(long)]
        kind: Option<String>,
        #[arg(long)]
        repo: Option<String>,
        #[arg(long)]
        lang: Option<String>,
        #[arg(long)]
        exact: bool,
        #[arg(long, default_value_t = 30)]
        limit: i64,
    },
    /// Show cross-repo dependency graph
    Graph {
        #[arg(long)]
        repo: Option<String>,
        #[arg(long)]
        include_external: bool,
    },
    /// Run the Kvasir MCP server over stdio
    Serve,
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    let config = Config::load()?;
    let zoekt_url = cli.zoekt_url.or(config.zoekt_url);
    let zoekt_url = zoekt_url.filter(|url| !url.is_empty());
    let db_path = match cli.db.or(config.db_path.map(Into::into)) {
        Some(path) => path,
        None => config::default_db_path()?,
    };
    let store = indexer::open_index(&db_path)?;

    let output: Value = match cli.command {
        Command::Serve => return server::serve(store, zoekt_url),
        Command::Index { paths, workers } => {
            let workers =
                workers.map_or_else(|| std::thread::available_parallelism().map(Into::into), Ok)?;
            indexer::index_many(&store, &paths, workers)?
        }
        Command::Stats => store.list_repos()?.into(),
        Command::Search {
            query,
            repo,
            lang,
            regex,
            case_sensitive,
            limit,
        } => {
            let query = SearchQuery {
                query: &query,
                repo: non_empty(&repo),
                language: non_empty(&lang),
                regex,
                case_sensitive,
                limit,
            };
            search::search(&store, zoekt_url.as_deref(), &query)?.into()
        }
        Command::Symbol {
            name,
            kind,
            repo,
            lang,
            exact,
            limit,
        } => store
            .find_symbol(
                &name,
                non_empty(&kind),
                non_empty(&repo),
                non_empty(&lang),
                exact,
                limit,
            )?
            .into(),
        Command::Graph {
            repo,
            include_external,
        } => store.dependency_graph(non_empty(&repo), include_external)?,
    };
    println!("{output:#}");
    Ok(())
}

/// An empty filter means no filter.
fn non_empty(value: &Option<String>) -> Option<&str> {
    value.as_deref().filter(|value| !value.is_empty())
}
