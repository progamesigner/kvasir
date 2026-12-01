from dataclasses import dataclass, field


@dataclass(slots=True)
class Symbol:
    name: str
    qualified_name: str
    kind: str
    start_line: int
    end_line: int
    signature: str
    parent_name: str | None = None


@dataclass(slots=True)
class ImportEdge:
    target: str
    line: int
    alias: str | None = None


@dataclass(slots=True)
class Reference:
    symbol_name: str
    line: int
    context: str


@dataclass(slots=True)
class ParsedFile:
    language: str
    line_count: int
    symbols: list[Symbol] = field(default_factory=list)
    imports: list[ImportEdge] = field(default_factory=list)
    references: list[Reference] = field(default_factory=list)


@dataclass(slots=True)
class ManifestDep:
    target_package: str
    dep_type: str
    manifest_path: str


@dataclass(slots=True)
class RepoManifestInfo:
    package_names: list[str] = field(default_factory=list)
    dependencies: list[ManifestDep] = field(default_factory=list)


@dataclass(slots=True)
class SearchHit:
    repo: str
    rel_path: str
    language: str
    line: int
    snippet: str
    backend: str = "sqlite"
