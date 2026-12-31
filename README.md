# Kvasir

Kvasir indexes the source code of several local repositories and answers questions about them from the command line or as an MCP server.

- It parses Python, Go, Rust, TypeScript, TSX and JavaScript with Tree-sitter, and records symbols, imports and call sites.
- The index is one SQLite file with full-text search (FTS5). Indexing again skips unchanged files and removes deleted ones.
- It links repositories to each other through `pyproject.toml`, `go.mod`, `Cargo.toml`, `package.json` and source imports.
- With a [Zoekt](https://github.com/sourcegraph/zoekt) server configured, `search_code` asks Zoekt first and falls back to SQLite when Zoekt fails.

## Usage

```bash
cargo install --path . # or download a binary from the latest release

kvasir index ~/src/project-a ~/src/project-b
kvasir stats
kvasir symbol RaftNode
kvasir search "AppendEntries" --lang go
kvasir graph

# MCP server over stdio
kvasir serve
```

- A repository is named after its directory, so two directories with the same name cannot both be indexed.
- After editing files, run `kvasir index` again to update the index.
- Files over 1 MiB and dependency, cache and output directories such as `node_modules`, `vendor`, `target` and `dist` are skipped.
- Calls inside Rust macro arguments, such as `println!("{}", f())`, are not recorded.

## MCP tools

| Tool | Purpose |
| :--- | :--- |
| `list_repos` | List indexed repositories with languages, files, lines, symbols and package names |
| `index_repos` | Index local repository directories and update the links between them |
| `search_code` | Search code by text or regular expression |
| `find_symbol` | Find definitions by name, kind, repository or language |
| `find_references` | Find the call sites of a symbol |
| `get_file_outline` | List the symbols in one file with their line ranges |
| `get_dependency_graph` | Show dependencies between repositories, or the imports of one file |

## Settings

Kvasir works without any settings. To change them, name a YAML file in `KVASIR_CONFIG_FILE`:

```yaml
version: 1
db_path: ${HOME}/.cache/kvasir/index.db  # the default
zoekt_url: http://127.0.0.1:6070         # off by default
```

`version` is required and must be `1`. `${VAR}` is replaced with the environment variable. An unset variable or an unknown key is an error.

`KVASIR_DB_PATH` and `KVASIR_ZOEKT_URL` override the file, and `--db` and `--zoekt-url` override both.

When a new version of Kvasir changes the index format, it rebuilds the index from the same repositories the next time it runs.

## License

Kvasir's code and documentation are licensed under the [Apache License 2.0](LICENSE). Third-party licenses are in the `kvasir_<tag>_licenses.tar.gz` release asset.

Copyright (c) 2026 Yang Sheng Han
