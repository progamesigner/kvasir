use std::sync::{Mutex, PoisonError};

use anyhow::{Result, ensure};
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::{CallToolResult, ContentBlock, JsonObject};
use rmcp::{ServiceExt, tool, tool_handler, tool_router};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::indexer::index_many;
use crate::non_empty;
use crate::search::{SearchQuery, search};
use crate::store::Store;

struct KvasirServer {
    store: Mutex<Store>,
    zoekt_url: Option<String>,
}

#[derive(Deserialize, JsonSchema)]
struct IndexRepos {
    paths: Vec<String>,
}

#[derive(Deserialize, JsonSchema)]
struct SearchCode {
    query: String,
    repo: Option<String>,
    language: Option<String>,
    #[serde(default)]
    regex: bool,
    #[serde(default)]
    case_sensitive: bool,
    #[serde(default = "fifty")]
    limit: i64,
}

#[derive(Deserialize, JsonSchema)]
struct FindSymbol {
    name: String,
    kind: Option<String>,
    repo: Option<String>,
    language: Option<String>,
    #[serde(default)]
    exact: bool,
    #[serde(default = "fifty")]
    limit: i64,
}

#[derive(Deserialize, JsonSchema)]
struct FindReferences {
    symbol_name: String,
    repo: Option<String>,
    #[serde(default = "hundred")]
    limit: i64,
}

#[derive(Deserialize, JsonSchema)]
struct GetFileOutline {
    repo: String,
    rel_path: String,
}

#[derive(Deserialize, JsonSchema)]
struct GetDependencyGraph {
    repo: Option<String>,
    rel_path: Option<String>,
    #[serde(default)]
    include_external: bool,
}

fn fifty() -> i64 {
    50
}

fn hundred() -> i64 {
    100
}

#[tool_router]
impl KvasirServer {
    /// List all indexed repositories with file counts, line counts, symbol counts, and packages.
    #[tool(output_schema = list_schema())]
    fn list_repos(&self) -> CallToolResult {
        self.list(|store| store.list_repos())
    }

    /// Incrementally index one or more local repository directories and update cross-repo links.
    #[tool(output_schema = object_schema())]
    fn index_repos(&self, Parameters(args): Parameters<IndexRepos>) -> CallToolResult {
        self.object(|store| index_many(store, &args.paths))
    }

    /// Search code across indexed repositories using Zoekt (if configured) or SQLite FTS5 + regex.
    #[tool(output_schema = list_schema())]
    fn search_code(&self, Parameters(args): Parameters<SearchCode>) -> CallToolResult {
        let query = SearchQuery {
            query: &args.query,
            repo: non_empty(&args.repo),
            language: non_empty(&args.language),
            regex: args.regex,
            case_sensitive: args.case_sensitive,
            limit: args.limit,
        };
        self.list(|store| search(store, self.zoekt_url.as_deref(), &query))
    }

    /// Find AST-extracted symbol definitions (function, method, class, struct, enum, interface, trait, type).
    #[tool(output_schema = list_schema())]
    fn find_symbol(&self, Parameters(args): Parameters<FindSymbol>) -> CallToolResult {
        self.list(|store| {
            store.find_symbol(
                &args.name,
                non_empty(&args.kind),
                non_empty(&args.repo),
                non_empty(&args.language),
                args.exact,
                args.limit,
            )
        })
    }

    /// Find cross-file and cross-repo call sites referencing a symbol name.
    #[tool(output_schema = list_schema())]
    fn find_references(&self, Parameters(args): Parameters<FindReferences>) -> CallToolResult {
        self.list(|store| {
            store.find_references(&args.symbol_name, non_empty(&args.repo), args.limit)
        })
    }

    /// Return the AST symbol outline (functions, classes, methods, types) for a file.
    #[tool(output_schema = list_schema())]
    fn get_file_outline(&self, Parameters(args): Parameters<GetFileOutline>) -> CallToolResult {
        self.list(|store| store.file_outline(&args.repo, &args.rel_path))
    }

    /// Return cross-repo dependency graph (with reverse dependents) or file-level imports.
    #[tool(output_schema = object_schema())]
    fn get_dependency_graph(
        &self,
        Parameters(args): Parameters<GetDependencyGraph>,
    ) -> CallToolResult {
        let repo = non_empty(&args.repo);
        self.object(|store| {
            if let (Some(repo), Some(rel_path)) = (repo, non_empty(&args.rel_path)) {
                let imports = store.file_imports(repo, rel_path)?;
                return Ok(json!({"repo": repo, "rel_path": rel_path, "imports": imports}));
            }
            let mut graph = store.dependency_graph(repo, args.include_external)?;
            if let Some(repo) = repo {
                graph["file_import_count"] = store.count_imports(repo)?.into();
            }
            Ok(graph)
        })
    }
}

#[tool_handler(name = "kvasir")]
impl rmcp::ServerHandler for KvasirServer {}

impl KvasirServer {
    /// Return one text block per item, and all items as `{"result": [...]}`.
    fn list(&self, run: impl FnOnce(&Store) -> Result<Vec<Value>>) -> CallToolResult {
        self.respond(run, |items| {
            (items.iter().map(pretty).collect(), json!({"result": items}))
        })
    }

    fn object(&self, run: impl FnOnce(&Store) -> Result<Value>) -> CallToolResult {
        self.respond(run, |object| (vec![pretty(&object)], object))
    }

    fn respond<T>(
        &self,
        run: impl FnOnce(&Store) -> Result<T>,
        render: impl FnOnce(T) -> (Vec<ContentBlock>, Value),
    ) -> CallToolResult {
        let store = self.store.lock().unwrap_or_else(PoisonError::into_inner);
        let result = run(&store);
        let result = store.is_current().and_then(|current| {
            ensure!(current, "another version rebuilt the index; restart kvasir");
            result
        });
        match result {
            Ok(output) => {
                let (content, structured) = render(output);
                let mut result = CallToolResult::success(content);
                result.structured_content = Some(structured);
                result
            }
            Err(error) => CallToolResult::error(vec![ContentBlock::text(format!("{error:#}"))]),
        }
    }
}

fn pretty(value: &Value) -> ContentBlock {
    ContentBlock::text(format!("{value:#}"))
}

fn list_schema() -> std::sync::Arc<JsonObject> {
    schema(json!({
        "type": "object",
        "properties": {"result": {"type": "array", "items": {"type": "object"}}},
        "required": ["result"],
    }))
}

fn object_schema() -> std::sync::Arc<JsonObject> {
    schema(json!({"type": "object"}))
}

fn schema(value: Value) -> std::sync::Arc<JsonObject> {
    std::sync::Arc::new(value.as_object().cloned().unwrap_or_default())
}

#[tokio::main]
pub async fn serve(store: Store, zoekt_url: Option<String>) -> Result<()> {
    let server = KvasirServer {
        store: Mutex::new(store),
        zoekt_url,
    };
    let running = server.serve(rmcp::transport::stdio()).await?;
    running.waiting().await?;
    Ok(())
}
