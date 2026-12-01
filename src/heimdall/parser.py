from __future__ import annotations

import json
import os
import re
import tomllib
from pathlib import Path

import tree_sitter_go
import tree_sitter_javascript
import tree_sitter_python
import tree_sitter_rust
import tree_sitter_typescript
from tree_sitter import Language, Node, Parser

from heimdall.models import (
    ImportEdge,
    ManifestDep,
    ParsedFile,
    Reference,
    RepoManifestInfo,
    Symbol,
)

EXT_TO_LANGUAGE: dict[str, str] = {
    ".py": "python",
    ".go": "go",
    ".rs": "rust",
    ".ts": "typescript",
    ".tsx": "tsx",
    ".js": "javascript",
    ".jsx": "javascript",
    ".mjs": "javascript",
    ".cjs": "javascript",
}

_PARSERS: dict[str, Parser] = {}


def _get_parser(language: str) -> Parser:
    if language in _PARSERS:
        return _PARSERS[language]
    if language == "python":
        lang = Language(tree_sitter_python.language())
    elif language == "go":
        lang = Language(tree_sitter_go.language())
    elif language == "rust":
        lang = Language(tree_sitter_rust.language())
    elif language == "typescript":
        lang = Language(tree_sitter_typescript.language_typescript())
    elif language == "tsx":
        lang = Language(tree_sitter_typescript.language_tsx())
    elif language == "javascript":
        lang = Language(tree_sitter_javascript.language())
    else:
        raise ValueError(f"Unsupported language: {language}")
    parser = Parser(lang)
    _PARSERS[language] = parser
    return parser


def detect_language(path: Path) -> str | None:
    return EXT_TO_LANGUAGE.get(path.suffix.lower())


def _node_text(node: Node | None, src: bytes) -> str:
    if node is None:
        return ""
    return src[node.start_byte : node.end_byte].decode("utf-8", errors="replace")


def _first_line(node: Node, src: bytes, max_len: int = 160) -> str:
    text = _node_text(node, src).splitlines()
    line = text[0].strip() if text else ""
    return line[:max_len]


def _line_context(lines: list[str], line_num: int, max_len: int = 140) -> str:
    if 1 <= line_num <= len(lines):
        return lines[line_num - 1].strip()[:max_len]
    return ""


def parse_source(language: str, content: str) -> ParsedFile:
    src = content.encode("utf-8")
    lines = content.splitlines()
    parser = _get_parser(language)
    tree = parser.parse(src)
    parsed = ParsedFile(language=language, line_count=len(lines))

    if language == "python":
        _extract_python(tree.root_node, src, lines, parsed, parent_name=None)
    elif language == "go":
        _extract_go(tree.root_node, src, lines, parsed)
    elif language == "rust":
        _extract_rust(tree.root_node, src, lines, parsed, impl_type=None)
    elif language in ("typescript", "tsx", "javascript"):
        _extract_ts_js(tree.root_node, src, lines, parsed, parent_name=None)

    return parsed


def _extract_python(
    node: Node,
    src: bytes,
    lines: list[str],
    parsed: ParsedFile,
    parent_name: str | None,
) -> None:
    for child in node.children:
        ctype = child.type
        if ctype == "class_definition":
            name = _node_text(child.child_by_field_name("name"), src)
            if name:
                qname = f"{parent_name}.{name}" if parent_name else name
                parsed.symbols.append(
                    Symbol(
                        name=name,
                        qualified_name=qname,
                        kind="class",
                        parent_name=parent_name,
                        start_line=child.start_point.row + 1,
                        end_line=child.end_point.row + 1,
                        signature=_first_line(child, src),
                    )
                )
                body = child.child_by_field_name("body")
                if body:
                    _extract_python(body, src, lines, parsed, parent_name=qname)
                continue
        elif ctype == "function_definition":
            name = _node_text(child.child_by_field_name("name"), src)
            if name:
                kind = "method" if parent_name else "function"
                qname = f"{parent_name}.{name}" if parent_name else name
                parsed.symbols.append(
                    Symbol(
                        name=name,
                        qualified_name=qname,
                        kind=kind,
                        parent_name=parent_name,
                        start_line=child.start_point.row + 1,
                        end_line=child.end_point.row + 1,
                        signature=_first_line(child, src),
                    )
                )
        elif ctype == "decorated_definition":
            _extract_python(child, src, lines, parsed, parent_name=parent_name)
            continue
        elif ctype == "import_statement":
            for sub in child.children:
                if sub.type == "dotted_name":
                    parsed.imports.append(
                        ImportEdge(target=_node_text(sub, src), line=child.start_point.row + 1)
                    )
                elif sub.type == "aliased_import":
                    target = _node_text(sub.child_by_field_name("name"), src)
                    alias = _node_text(sub.child_by_field_name("alias"), src) or None
                    if target:
                        parsed.imports.append(
                            ImportEdge(target=target, alias=alias, line=child.start_point.row + 1)
                        )
            continue
        elif ctype == "import_from_statement":
            mod = _node_text(child.child_by_field_name("module_name"), src)
            if mod:
                parsed.imports.append(ImportEdge(target=mod, line=child.start_point.row + 1))
            continue
        elif ctype == "call":
            func = child.child_by_field_name("function")
            if func is not None:
                if func.type == "identifier":
                    sym = _node_text(func, src)
                elif func.type == "attribute":
                    sym = _node_text(func.child_by_field_name("attribute"), src)
                else:
                    sym = ""
                if sym:
                    line = child.start_point.row + 1
                    parsed.references.append(
                        Reference(symbol_name=sym, line=line, context=_line_context(lines, line))
                    )
        _extract_python(child, src, lines, parsed, parent_name=parent_name)


def _extract_go(node: Node, src: bytes, lines: list[str], parsed: ParsedFile) -> None:
    for child in node.children:
        ctype = child.type
        if ctype == "function_declaration":
            name = _node_text(child.child_by_field_name("name"), src)
            if name:
                parsed.symbols.append(
                    Symbol(
                        name=name,
                        qualified_name=name,
                        kind="function",
                        start_line=child.start_point.row + 1,
                        end_line=child.end_point.row + 1,
                        signature=_first_line(child, src),
                    )
                )
        elif ctype == "method_declaration":
            name = _node_text(child.child_by_field_name("name"), src)
            recv_node = child.child_by_field_name("receiver")
            recv_type = _extract_go_receiver_type(recv_node, src) if recv_node else None
            if name:
                qname = f"{recv_type}.{name}" if recv_type else name
                parsed.symbols.append(
                    Symbol(
                        name=name,
                        qualified_name=qname,
                        kind="method",
                        parent_name=recv_type,
                        start_line=child.start_point.row + 1,
                        end_line=child.end_point.row + 1,
                        signature=_first_line(child, src),
                    )
                )
        elif ctype == "type_declaration":
            for spec in child.children:
                if spec.type == "type_spec":
                    name = _node_text(spec.child_by_field_name("name"), src)
                    tval = spec.child_by_field_name("type")
                    kind = "type"
                    if tval is not None:
                        if tval.type == "struct_type":
                            kind = "struct"
                        elif tval.type == "interface_type":
                            kind = "interface"
                    if name:
                        parsed.symbols.append(
                            Symbol(
                                name=name,
                                qualified_name=name,
                                kind=kind,
                                start_line=spec.start_point.row + 1,
                                end_line=spec.end_point.row + 1,
                                signature=_first_line(spec, src),
                            )
                        )
        elif ctype == "import_spec":
            path_node = child.child_by_field_name("path")
            name_node = child.child_by_field_name("name")
            target = _node_text(path_node, src).strip('"').strip("`")
            alias = _node_text(name_node, src) or None
            if target:
                parsed.imports.append(
                    ImportEdge(target=target, alias=alias, line=child.start_point.row + 1)
                )
            continue
        elif ctype == "call_expression":
            func = child.child_by_field_name("function")
            if func is not None:
                if func.type == "identifier":
                    sym = _node_text(func, src)
                elif func.type == "selector_expression":
                    sym = _node_text(func.child_by_field_name("field"), src)
                else:
                    sym = ""
                if sym:
                    line = child.start_point.row + 1
                    parsed.references.append(
                        Reference(symbol_name=sym, line=line, context=_line_context(lines, line))
                    )
        _extract_go(child, src, lines, parsed)


def _extract_go_receiver_type(recv_node: Node, src: bytes) -> str | None:
    text = _node_text(recv_node, src)
    matches = re.findall(r"\*?\b([A-Za-z_][A-Za-z0-9_]*)\b", text)
    return matches[-1] if matches else None


def _extract_rust(
    node: Node,
    src: bytes,
    lines: list[str],
    parsed: ParsedFile,
    impl_type: str | None,
) -> None:
    for child in node.children:
        ctype = child.type
        if ctype == "function_item":
            name = _node_text(child.child_by_field_name("name"), src)
            if name:
                kind = "method" if impl_type else "function"
                qname = f"{impl_type}::{name}" if impl_type else name
                parsed.symbols.append(
                    Symbol(
                        name=name,
                        qualified_name=qname,
                        kind=kind,
                        parent_name=impl_type,
                        start_line=child.start_point.row + 1,
                        end_line=child.end_point.row + 1,
                        signature=_first_line(child, src),
                    )
                )
        elif ctype in ("struct_item", "enum_item", "trait_item", "type_item"):
            name = _node_text(child.child_by_field_name("name"), src)
            kind = ctype.replace("_item", "")
            if name:
                parsed.symbols.append(
                    Symbol(
                        name=name,
                        qualified_name=name,
                        kind=kind,
                        start_line=child.start_point.row + 1,
                        end_line=child.end_point.row + 1,
                        signature=_first_line(child, src),
                    )
                )
        elif ctype == "impl_item":
            t_node = child.child_by_field_name("type")
            t_name = _node_text(t_node, src).split("<")[0].strip() if t_node else None
            body = child.child_by_field_name("body")
            if body:
                _extract_rust(body, src, lines, parsed, impl_type=t_name or impl_type)
            continue
        elif ctype == "use_declaration":
            arg = child.child_by_field_name("argument")
            target = _node_text(arg, src).strip()
            if target:
                parsed.imports.append(ImportEdge(target=target, line=child.start_point.row + 1))
            continue
        elif ctype == "call_expression":
            func = child.child_by_field_name("function")
            if func is not None:
                if func.type == "identifier":
                    sym = _node_text(func, src)
                elif func.type == "field_expression":
                    sym = _node_text(func.child_by_field_name("field"), src)
                elif func.type == "scoped_identifier":
                    sym = _node_text(func.child_by_field_name("name"), src)
                else:
                    sym = ""
                if sym:
                    line = child.start_point.row + 1
                    parsed.references.append(
                        Reference(symbol_name=sym, line=line, context=_line_context(lines, line))
                    )
        _extract_rust(child, src, lines, parsed, impl_type=impl_type)


def _extract_ts_js(
    node: Node,
    src: bytes,
    lines: list[str],
    parsed: ParsedFile,
    parent_name: str | None,
) -> None:
    for child in node.children:
        ctype = child.type
        if ctype in ("class_declaration", "abstract_class_declaration"):
            name = _node_text(child.child_by_field_name("name"), src)
            if name:
                parsed.symbols.append(
                    Symbol(
                        name=name,
                        qualified_name=name,
                        kind="class",
                        parent_name=parent_name,
                        start_line=child.start_point.row + 1,
                        end_line=child.end_point.row + 1,
                        signature=_first_line(child, src),
                    )
                )
                body = child.child_by_field_name("body")
                if body:
                    _extract_ts_js(body, src, lines, parsed, parent_name=name)
                continue
        elif ctype == "interface_declaration":
            name = _node_text(child.child_by_field_name("name"), src)
            if name:
                parsed.symbols.append(
                    Symbol(
                        name=name,
                        qualified_name=name,
                        kind="interface",
                        start_line=child.start_point.row + 1,
                        end_line=child.end_point.row + 1,
                        signature=_first_line(child, src),
                    )
                )
        elif ctype == "type_alias_declaration":
            name = _node_text(child.child_by_field_name("name"), src)
            if name:
                parsed.symbols.append(
                    Symbol(
                        name=name,
                        qualified_name=name,
                        kind="type",
                        start_line=child.start_point.row + 1,
                        end_line=child.end_point.row + 1,
                        signature=_first_line(child, src),
                    )
                )
        elif ctype == "function_declaration":
            name = _node_text(child.child_by_field_name("name"), src)
            if name:
                parsed.symbols.append(
                    Symbol(
                        name=name,
                        qualified_name=name,
                        kind="function",
                        start_line=child.start_point.row + 1,
                        end_line=child.end_point.row + 1,
                        signature=_first_line(child, src),
                    )
                )
        elif ctype == "method_definition":
            name = _node_text(child.child_by_field_name("name"), src)
            if name:
                qname = f"{parent_name}.{name}" if parent_name else name
                parsed.symbols.append(
                    Symbol(
                        name=name,
                        qualified_name=qname,
                        kind="method",
                        parent_name=parent_name,
                        start_line=child.start_point.row + 1,
                        end_line=child.end_point.row + 1,
                        signature=_first_line(child, src),
                    )
                )
        elif ctype == "variable_declarator":
            name_node = child.child_by_field_name("name")
            val_node = child.child_by_field_name("value")
            if (
                name_node is not None
                and name_node.type == "identifier"
                and val_node is not None
                and val_node.type in ("arrow_function", "function_expression")
            ):
                name = _node_text(name_node, src)
                parsed.symbols.append(
                    Symbol(
                        name=name,
                        qualified_name=name,
                        kind="function",
                        start_line=child.start_point.row + 1,
                        end_line=child.end_point.row + 1,
                        signature=_first_line(child, src),
                    )
                )
        elif ctype == "import_statement":
            source = child.child_by_field_name("source")
            target = _node_text(source, src).strip("\"'")
            if target:
                parsed.imports.append(ImportEdge(target=target, line=child.start_point.row + 1))
            continue
        elif ctype == "call_expression":
            func = child.child_by_field_name("function")
            if func is not None:
                if func.type == "identifier":
                    sym = _node_text(func, src)
                elif func.type == "member_expression":
                    sym = _node_text(func.child_by_field_name("property"), src)
                else:
                    sym = ""
                if sym:
                    line = child.start_point.row + 1
                    parsed.references.append(
                        Reference(symbol_name=sym, line=line, context=_line_context(lines, line))
                    )
        _extract_ts_js(child, src, lines, parsed, parent_name=parent_name)


def parse_manifests(repo_root: Path, skip_dirs: set[str]) -> RepoManifestInfo:
    """Extract package names and dependencies from pyproject.toml, go.mod, Cargo.toml, package.json."""
    info = RepoManifestInfo()
    manifest_names = {"pyproject.toml", "go.mod", "Cargo.toml", "package.json"}

    for dirpath, dirnames, filenames in os.walk(repo_root):
        dirnames[:] = [d for d in dirnames if d not in skip_dirs]
        for fname in filenames:
            if fname not in manifest_names:
                continue
            path = Path(dirpath) / fname
            rel = str(path.relative_to(repo_root))
            try:
                if fname == "pyproject.toml":
                    _parse_pyproject(path, rel, info)
                elif fname == "go.mod":
                    _parse_gomod(path, rel, info)
                elif fname == "Cargo.toml":
                    _parse_cargo(path, rel, info)
                elif fname == "package.json":
                    _parse_package_json(path, rel, info)
            except Exception:
                continue
    return info


def _parse_pyproject(path: Path, rel: str, info: RepoManifestInfo) -> None:
    data = tomllib.loads(path.read_text(encoding="utf-8", errors="replace"))
    proj = data.get("project", {})
    if name := proj.get("name"):
        info.package_names.append(str(name))
    for dep in proj.get("dependencies", []):
        pkg = re.split(r"[<>=!~;\[\s]", str(dep), maxsplit=1)[0].strip()
        if pkg:
            info.dependencies.append(ManifestDep(pkg, "pyproject", rel))


def _parse_gomod(path: Path, rel: str, info: RepoManifestInfo) -> None:
    in_require = False
    for raw in path.read_text(encoding="utf-8", errors="replace").splitlines():
        line = raw.split("//", 1)[0].strip()
        if not line:
            continue
        if line.startswith("module "):
            info.package_names.append(line.split()[1])
        elif line.startswith("require ("):
            in_require = True
        elif in_require and line == ")":
            in_require = False
        elif in_require:
            parts = line.split()
            if parts:
                info.dependencies.append(ManifestDep(parts[0], "go.mod", rel))
        elif line.startswith("require "):
            parts = line.split()
            if len(parts) >= 2:
                info.dependencies.append(ManifestDep(parts[1], "go.mod", rel))


def _parse_cargo(path: Path, rel: str, info: RepoManifestInfo) -> None:
    data = tomllib.loads(path.read_text(encoding="utf-8", errors="replace"))
    pkg = data.get("package", {})
    if name := pkg.get("name"):
        info.package_names.append(str(name))
    for section in ("dependencies", "dev-dependencies", "build-dependencies"):
        deps = data.get(section, {})
        if isinstance(deps, dict):
            for dep_name in deps:
                info.dependencies.append(ManifestDep(str(dep_name), "Cargo.toml", rel))


def _parse_package_json(path: Path, rel: str, info: RepoManifestInfo) -> None:
    data = json.loads(path.read_text(encoding="utf-8", errors="replace"))
    if name := data.get("name"):
        info.package_names.append(str(name))
    for section in ("dependencies", "devDependencies", "peerDependencies"):
        deps = data.get(section, {})
        if isinstance(deps, dict):
            for dep_name in deps:
                info.dependencies.append(ManifestDep(str(dep_name), "package.json", rel))
