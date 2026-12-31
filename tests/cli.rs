use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Command, Output, Stdio};

use serde_json::{Value, json};
use tempfile::TempDir;

fn kvasir(dir: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_kvasir"));
    command
        .current_dir(dir)
        .env_remove("KVASIR_CONFIG_FILE")
        .env_remove("KVASIR_ZOEKT_URL")
        .env("KVASIR_DB_PATH", dir.join("index.db"));
    command
}

fn output(command: &mut Command) -> Value {
    let Output {
        status,
        stdout,
        stderr,
    } = command.output().unwrap();
    assert!(status.success(), "{}", String::from_utf8_lossy(&stderr));
    serde_json::from_slice(&stdout).unwrap()
}

fn run(dir: &Path, args: &[&str]) -> Value {
    output(kvasir(dir).args(args))
}

fn write(dir: &Path, path: &str, text: &str) {
    let path = dir.join(path);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

/// Two linked repos: `app` depends on `lib` through its manifest and an import.
fn two_repos() -> TempDir {
    let dir = TempDir::new().unwrap();
    write(
        dir.path(),
        "lib/pyproject.toml",
        "[project]\nname = 'my-lib'",
    );
    write(
        dir.path(),
        "lib/a.py",
        "class Box:\n    def open(self):\n        pass\n",
    );
    write(
        dir.path(),
        "app/pyproject.toml",
        "[project]\nname = 'app'\ndependencies = ['my-lib>=1', 'requests']",
    );
    write(
        dir.path(),
        "app/b.py",
        "import my_lib\n\nmy_lib.Box().open()\n",
    );
    dir
}

#[test]
fn indexes_only_what_changed() {
    let dir = two_repos();
    let counts = |result: &Value| {
        let field = |name: &str| result["repos"][0][name].as_i64().unwrap();
        [
            "indexed_files",
            "skipped_files",
            "deleted_files",
            "error_files",
        ]
        .map(field)
    };
    write(dir.path(), "app/c.py", "def gone(): pass\n");
    write(dir.path(), "app/node_modules/d.js", "skipped()\n");
    std::os::unix::fs::symlink("c.py", dir.path().join("app/link.py")).unwrap();
    assert_eq!(counts(&run(dir.path(), &["index", "app"])), [2, 0, 0, 0]);

    fs::remove_file(dir.path().join("app/c.py")).unwrap();
    let b = dir.path().join("app/b.py");
    let modified = fs::metadata(&b).unwrap().modified().unwrap();
    let source = "def renamed(): pass # equal length\n";
    write(dir.path(), "app/b.py", source);
    fs::File::open(&b).unwrap().set_modified(modified).unwrap();
    assert_eq!(counts(&run(dir.path(), &["index", "app"])), [1, 0, 1, 0]);
    assert_eq!(counts(&run(dir.path(), &["index", "app"])), [0, 1, 0, 0]);

    assert_eq!(run(dir.path(), &["symbol", "gone"]), json!([]));
    assert_eq!(run(dir.path(), &["symbol", "re_amed"]), json!([]));
    assert_eq!(run(dir.path(), &["search", "my_lib"]), json!([]));
    assert_eq!(
        run(dir.path(), &["symbol", "renamed"])[0]["rel_path"],
        "b.py"
    );

    write(dir.path(), "app/b.py", "\0binary");
    assert_eq!(counts(&run(dir.path(), &["index", "app"])), [0, 0, 1, 0]);
    assert_eq!(run(dir.path(), &["symbol", "renamed"]), json!([]));

    write(dir.path(), "app/sub/d.py", "def kept(): pass\n");
    run(dir.path(), &["index", "app"]);
    for mode in [0o000, 0o444, 0o755] {
        let mode = fs::Permissions::from_mode(mode);
        fs::set_permissions(dir.path().join("app/sub"), mode).unwrap();
        assert_eq!(counts(&run(dir.path(), &["index", "app"]))[2], 0);
    }
}

#[test]
fn links_repos_through_manifests_and_imports() {
    let dir = two_repos();
    let result = run(dir.path(), &["index", "lib", "app"]);
    assert_eq!(result["cross_repo_edges_linked"], 2);
    assert_eq!(run(dir.path(), &["search", "y_li"])[0]["line"], 1);
    // Re-indexing one repo must not count the other's import edges twice.
    let result = run(dir.path(), &["index", "lib"]);
    assert_eq!(result["cross_repo_edges_linked"], 2);

    let graph = run(dir.path(), &["graph", "--repo", "lib"]);
    assert_eq!(graph["reverse_dependents"], json!(["app"]));
    let graph = run(
        dir.path(),
        &["graph", "--repo", "app", "--include-external"],
    );
    assert_eq!(graph["dependencies"], json!(["lib", "requests"]));

    write(dir.path(), "other/app/a.py", "");
    for path in ["missing", "other/app"] {
        let failed = kvasir(dir.path()).args(["index", "app", path]).output();
        assert!(!failed.unwrap().status.success());
    }
    let graph = run(dir.path(), &["graph"]);
    assert_eq!(graph["edges"].as_array().unwrap().len(), 2);

    fs::rename(dir.path().join("lib"), dir.path().join("moved")).unwrap();
    run(dir.path(), &["index", "moved"]);
    for args in [["symbol", "Box"], ["search", "class Box"]] {
        let found = run(dir.path(), &args);
        assert_eq!(found.as_array().unwrap().len(), 1);
        assert_eq!(found[0]["repo"], "moved");
    }

    write(dir.path(), "github/go.mod", "module k8s.io/api\n");
    let source = "package a\nimport (\n\"k8s.io/api/v1\"\n\"github.com/x/y\"\n)\n";
    write(dir.path(), "go/a.go", source);
    run(dir.path(), &["index", "github", "go"]);
    let graph = run(dir.path(), &["graph", "--repo", "go"]);
    assert_eq!(graph["edges"].as_array().unwrap().len(), 1);
    assert_eq!(graph["edges"][0]["target_package"], "k8s.io/api/v1");
}

#[test]
fn rebuilds_an_index_with_another_schema_version() {
    let dir = two_repos();
    run(dir.path(), &["index", "lib", "app"]);
    let db = rusqlite::Connection::open(dir.path().join("index.db")).unwrap();
    db.execute_batch("PRAGMA user_version = 0; DROP TABLE symbols;")
        .unwrap();

    assert_eq!(run(dir.path(), &["symbol", "Box"])[0]["repo"], "lib");
    let graph = run(dir.path(), &["graph"]);
    assert_eq!(graph["edges"].as_array().unwrap().len(), 2);
}

#[test]
fn reads_settings_from_yaml() {
    let dir = two_repos();
    let stats = |yaml: &str| {
        write(dir.path(), "kvasir.yaml", yaml);
        let mut command = kvasir(dir.path());
        command
            .args(["stats"])
            .env_remove("KVASIR_DB_PATH")
            .env("KVASIR_CONFIG_FILE", "kvasir.yaml")
            .env("HOME", dir.path())
            .env_remove("UNSET");
        command.output().unwrap()
    };
    let error = |yaml: &str| {
        let output = stats(yaml);
        assert!(!output.status.success());
        String::from_utf8(output.stderr).unwrap()
    };
    let output = stats("version: 1\ndb_path: ${HOME}/from-yaml.db");
    assert!(output.status.success());
    assert!(dir.path().join("from-yaml.db").exists());
    assert!(stats("version: 1").status.success());

    assert!(error("version: 1\ndb_path: ${UNSET}/x.db").contains("${UNSET}"));
    assert!(error("version: 1\ndatabase: x.db").contains("unknown field `database`"));
    for (yaml, found) in [
        ("", "found no version, expected 1"),
        ("database: x.db", "found no version, expected 1"),
        ("version: 2\ndatabase: x.db", "found version 2, expected 1"),
        ("version: '1'", "found version '1', expected 1"),
    ] {
        let error = error(yaml);
        assert!(
            error.contains("kvasir.yaml") && error.contains(found),
            "{error}"
        );
    }
}

#[test]
fn prefers_zoekt_and_falls_back_to_sqlite() {
    let dir = two_repos();
    run(dir.path(), &["index", "app"]);
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let search = |query: &str| {
        let args = ["search", query, "--repo", "app"];
        output(kvasir(dir.path()).env("KVASIR_ZOEKT_URL", &url).args(args))
    };

    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        let mut length = 0;
        for line in reader.by_ref().lines().map(Result::unwrap) {
            if let Some(value) = line.to_lowercase().strip_prefix("content-length:") {
                length = value.trim().parse().unwrap();
            }
            if line.is_empty() {
                break;
            }
        }
        let mut request = vec![0; length];
        reader.read_exact(&mut request).unwrap();
        let body = json!({"Result": {"Files": [{
            "Repository": "app", "FileName": "b.py", "Language": "Python",
            "LineMatches": [{"Line": "ICBteV9saWI=", "LineNumber": 3}],
        }]}})
        .to_string();
        write!(
            stream,
            "HTTP/1.1 200 OK\r\ncontent-length: {}\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
        serde_json::from_slice::<Value>(&request).unwrap()
    });
    let hit = json!([{
        "repo": "app", "rel_path": "b.py", "language": "python",
        "line": 3, "snippet": "my_lib", "backend": "zoekt",
    }]);
    assert_eq!(search("my lib()"), hit);
    assert_eq!(
        server.join().unwrap()["Q"],
        r#"content:"my lib\\(\\)" case:no repo:^app$"#
    );

    // The server has stopped listening.
    assert_eq!(search("import my_lib")[0]["backend"], "sqlite");
}

#[test]
fn serves_mcp_over_stdio() {
    let dir = two_repos();
    run(dir.path(), &["index", "lib"]);
    let mut server = kvasir(dir.path())
        .arg("serve")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = server.stdin.take().unwrap();
    let mut lines = BufReader::new(server.stdout.take().unwrap()).lines();
    let mut call = |method: &str, params: Value| -> Value {
        let request = json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params});
        writeln!(stdin, "{request}").unwrap();
        let reply: Value = serde_json::from_str(&lines.next().unwrap().unwrap()).unwrap();
        reply["result"].clone()
    };
    let client = json!({"name": "test", "version": "0"});
    call(
        "initialize",
        json!({"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": client}),
    );

    let tools = call("tools/list", json!({}));
    let names: Vec<_> = tools["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| &t["name"])
        .collect();
    assert_eq!(
        json!(names),
        json!([
            "find_references",
            "find_symbol",
            "get_dependency_graph",
            "get_file_outline",
            "index_repos",
            "list_repos",
            "search_code",
        ])
    );

    let arguments = json!({"repo": "lib", "rel_path": "a.py"});
    let outline = call(
        "tools/call",
        json!({"name": "get_file_outline", "arguments": arguments}),
    );
    let items = outline["structuredContent"]["result"].as_array().unwrap();
    assert_eq!(items[1]["qualified_name"], "Box.open");
    assert_eq!(outline["content"].as_array().unwrap().len(), items.len());

    let arguments = json!({"paths": ["missing"]});
    let failure = call(
        "tools/call",
        json!({"name": "index_repos", "arguments": arguments}),
    );
    assert_eq!(failure["isError"], true);

    let db = rusqlite::Connection::open(dir.path().join("index.db")).unwrap();
    db.pragma_update(None, "user_version", 0).unwrap();
    let stale = call("tools/call", json!({"name": "list_repos"}));
    assert_eq!(stale["isError"], true);

    drop(stdin);
    assert!(server.wait().unwrap().success());
}
