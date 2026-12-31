use std::path::Path;
use std::rc::Rc;

use tree_sitter::{Language, Node, Parser};

pub struct Symbol {
    pub name: String,
    pub qualified_name: String,
    pub kind: &'static str,
    pub parent_name: Option<String>,
    pub start_line: usize,
    pub end_line: usize,
    pub signature: String,
}

pub struct Import {
    pub target: String,
    pub alias: Option<String>,
    pub line: usize,
}

pub struct Reference {
    pub symbol_name: String,
    pub line: usize,
    pub context: String,
}

#[derive(Default)]
pub struct ParsedFile {
    pub line_count: usize,
    pub symbols: Vec<Symbol>,
    pub imports: Vec<Import>,
    pub references: Vec<Reference>,
}

pub fn detect_language(path: &Path) -> Option<&'static str> {
    let ext = path.extension()?.to_str()?.to_lowercase();
    Some(match ext.as_str() {
        "py" => "python",
        "go" => "go",
        "rs" => "rust",
        "ts" => "typescript",
        "tsx" => "tsx",
        "js" | "jsx" | "mjs" | "cjs" => "javascript",
        _ => return None,
    })
}

fn grammar(language: &str) -> Language {
    match language {
        "python" => tree_sitter_python::LANGUAGE.into(),
        "go" => tree_sitter_go::LANGUAGE.into(),
        "rust" => tree_sitter_rust::LANGUAGE.into(),
        "typescript" => tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(),
        "tsx" => tree_sitter_typescript::LANGUAGE_TSX.into(),
        "javascript" => tree_sitter_javascript::LANGUAGE.into(),
        _ => unreachable!("detect_language returned {language}"),
    }
}

pub fn parse_source(language: &str, content: &str) -> anyhow::Result<ParsedFile> {
    let mut parser = Parser::new();
    parser.set_language(&grammar(language))?;
    let tree = parser
        .parse(content, None)
        .ok_or_else(|| anyhow::anyhow!("tree-sitter returned no tree"))?;

    let lines: Vec<&str> = content.lines().collect();
    let mut extractor = Extractor {
        src: content,
        out: ParsedFile {
            line_count: lines.len(),
            ..Default::default()
        },
        lines,
    };
    let visit = match language {
        "python" => Extractor::python,
        "go" => Extractor::go,
        "rust" => Extractor::rust,
        _ => Extractor::ts_js,
    };

    // An explicit stack, because deeply nested source would overflow a recursive walk.
    let mut stack = vec![(tree.root_node(), None)];
    let mut cursor = tree.walk();
    while let Some((node, parent)) = stack.pop() {
        if let Some((node, parent)) = visit(&mut extractor, node, parent) {
            let first = stack.len();
            stack.extend(node.children(&mut cursor).map(|c| (c, parent.clone())));
            stack[first..].reverse();
        }
    }
    Ok(extractor.out)
}

/// Name of the enclosing class or impl type.
type Parent = Option<Rc<str>>;
/// The node whose children to visit next, and their parent.
type Next<'t> = Option<(Node<'t>, Parent)>;

struct Extractor<'s> {
    src: &'s str,
    lines: Vec<&'s str>,
    out: ParsedFile,
}

impl<'s> Extractor<'s> {
    fn python<'t>(&mut self, node: Node<'t>, parent: Parent) -> Next<'t> {
        match node.kind() {
            "class_definition" => {
                let name = self.field(node, "name");
                if !name.is_empty() {
                    let qualified = qualify(&parent, ".", name);
                    self.symbol(node, name, &qualified, "class", &parent);
                    let body = node.child_by_field_name("body")?;
                    return Some((body, Some(qualified.into())));
                }
            }
            "function_definition" => {
                let kind = if parent.is_some() {
                    "method"
                } else {
                    "function"
                };
                let name = self.field(node, "name");
                self.symbol(node, name, &qualify(&parent, ".", name), kind, &parent);
            }
            "import_statement" => {
                for sub in node.children(&mut node.walk()) {
                    match sub.kind() {
                        "dotted_name" => self.import(node, self.text(sub), ""),
                        "aliased_import" => {
                            self.import(node, self.field(sub, "name"), self.field(sub, "alias"));
                        }
                        _ => {}
                    }
                }
                return None;
            }
            "import_from_statement" => {
                self.import(node, self.field(node, "module_name"), "");
                return None;
            }
            "call" => self.reference(node, &[("attribute", "attribute")]),
            _ => {}
        }
        Some((node, parent))
    }

    fn go<'t>(&mut self, node: Node<'t>, parent: Parent) -> Next<'t> {
        let name = self.field(node, "name");
        match node.kind() {
            "function_declaration" => self.symbol(node, name, name, "function", &None),
            "method_declaration" => {
                let receiver = self
                    .field(node, "receiver")
                    .split('[')
                    .next()
                    .unwrap_or_default()
                    .split(|c: char| !c.is_alphanumeric() && c != '_')
                    .rfind(|word| word.starts_with(|c: char| c.is_alphabetic() || c == '_'))
                    .map(Rc::from);
                let qualified = qualify(&receiver, ".", name);
                self.symbol(node, name, &qualified, "method", &receiver);
            }
            "method_elem" => {
                self.symbol(node, name, &qualify(&parent, ".", name), "method", &parent);
            }
            "type_spec" | "type_alias" => {
                let kind = match node.child_by_field_name("type").map(|t| t.kind()) {
                    Some("struct_type") => "struct",
                    Some("interface_type") => "interface",
                    _ => "type",
                };
                self.symbol(node, name, name, kind, &None);
                return Some((node, Some(name.into())));
            }
            "import_spec" => {
                let path = self.field(node, "path").trim_matches('"');
                self.import(node, path.trim_matches('`'), name);
                return None;
            }
            // Go parses `f[T](x)` with one argument as a conversion to a generic type.
            "call_expression" | "type_conversion_expression" => self.reference(
                node,
                &[("selector_expression", "field"), ("qualified_type", "name")],
            ),
            _ => {}
        }
        Some((node, parent))
    }

    fn rust<'t>(&mut self, node: Node<'t>, parent: Parent) -> Next<'t> {
        let name = self.field(node, "name");
        match node.kind() {
            "function_item" | "function_signature_item" => {
                let kind = if parent.is_some() {
                    "method"
                } else {
                    "function"
                };
                self.symbol(node, name, &qualify(&parent, "::", name), kind, &parent);
            }
            "struct_item" => self.symbol(node, name, name, "struct", &None),
            "enum_item" => self.symbol(node, name, name, "enum", &None),
            "trait_item" => {
                self.symbol(node, name, name, "trait", &None);
                return Some((node.child_by_field_name("body")?, Some(name.into())));
            }
            "type_item" => self.symbol(node, name, name, "type", &None),
            "impl_item" => {
                let full = self.field(node, "type");
                let base = full.split('<').next().unwrap_or_default().trim();
                let body = node.child_by_field_name("body")?;
                return Some((
                    body,
                    if base.is_empty() {
                        parent
                    } else {
                        Some(base.into())
                    },
                ));
            }
            "use_declaration" => {
                self.import(node, self.field(node, "argument").trim(), "");
                return None;
            }
            "call_expression" => self.reference(
                node,
                &[("field_expression", "field"), ("scoped_identifier", "name")],
            ),
            _ => {}
        }
        Some((node, parent))
    }

    fn ts_js<'t>(&mut self, node: Node<'t>, parent: Parent) -> Next<'t> {
        let name = self.field(node, "name");
        match node.kind() {
            "class_declaration" | "abstract_class_declaration" if !name.is_empty() => {
                self.symbol(node, name, name, "class", &parent);
                let body = node.child_by_field_name("body")?;
                return Some((body, Some(name.into())));
            }
            "interface_declaration" => self.symbol(node, name, name, "interface", &None),
            "enum_declaration" => self.symbol(node, name, name, "enum", &None),
            "type_alias_declaration" => self.symbol(node, name, name, "type", &None),
            "function_declaration" => self.symbol(node, name, name, "function", &None),
            "method_definition" => {
                self.symbol(node, name, &qualify(&parent, ".", name), "method", &parent);
            }
            "variable_declarator" => {
                let kind = |field| node.child_by_field_name(field).map(|n| n.kind());
                if kind("name") == Some("identifier")
                    && matches!(
                        kind("value"),
                        Some("arrow_function" | "function_expression")
                    )
                {
                    self.symbol(node, name, name, "function", &None);
                }
            }
            "import_statement" | "export_statement"
                if node.child_by_field_name("source").is_some() =>
            {
                let target = self.field(node, "source").trim_matches(['"', '\'']);
                self.import(node, target, "");
                return None;
            }
            "call_expression" | "new_expression" => {
                let arguments = node.child_by_field_name("arguments");
                if self.field(node, "function") == "require"
                    && let Some(arguments) = arguments.filter(|a| a.named_child_count() == 1)
                    && let Some(target) = arguments.named_child(0).filter(|a| a.kind() == "string")
                {
                    self.import(node, self.text(target).trim_matches(['"', '\'']), "");
                }
                self.reference(node, &[("member_expression", "property")]);
            }
            _ => {}
        }
        Some((node, parent))
    }

    fn text(&self, node: Node) -> &'s str {
        self.src.get(node.byte_range()).unwrap_or_default()
    }

    fn field(&self, node: Node, field: &str) -> &'s str {
        node.child_by_field_name(field)
            .map_or("", |child| self.text(child))
    }

    fn symbol(
        &mut self,
        node: Node,
        name: &str,
        qualified_name: &str,
        kind: &'static str,
        parent: &Parent,
    ) {
        if name.is_empty() {
            return;
        }
        let first_line = self.text(node).lines().next().unwrap_or_default();
        self.out.symbols.push(Symbol {
            name: name.into(),
            qualified_name: qualified_name.into(),
            kind,
            parent_name: parent.as_deref().map(Into::into),
            start_line: node.start_position().row + 1,
            end_line: node.end_position().row + 1,
            signature: first_line.trim().chars().take(160).collect(),
        });
    }

    fn import(&mut self, node: Node, target: &str, alias: &str) {
        if !target.is_empty() {
            self.out.imports.push(Import {
                target: target.into(),
                alias: (!alias.is_empty()).then(|| alias.into()),
                line: node.start_position().row + 1,
            });
        }
    }

    /// Record a call; `members` maps each member-access node kind to the field holding the name.
    fn reference<'t>(&mut self, node: Node<'t>, members: &[(&str, &str)]) {
        let callee = |node: Node<'t>| {
            let fields = ["function", "constructor", "type"];
            fields.iter().find_map(|f| node.child_by_field_name(f))
        };
        let Some(mut func) = callee(node) else {
            return;
        };
        if matches!(func.kind(), "generic_function" | "generic_type") {
            func = callee(func).unwrap_or(func);
        }
        let name = if matches!(func.kind(), "identifier" | "type_identifier") {
            self.text(func)
        } else if let Some((_, field)) = members.iter().find(|(kind, _)| *kind == func.kind()) {
            self.field(func, field)
        } else {
            ""
        };
        if !name.is_empty() {
            let row = node.start_position().row;
            let context = self.lines.get(row).copied().unwrap_or_default();
            self.out.references.push(Reference {
                symbol_name: name.into(),
                line: row + 1,
                context: context.trim().chars().take(140).collect(),
            });
        }
    }
}

fn qualify(parent: &Parent, separator: &str, name: &str) -> String {
    match parent {
        Some(parent) => format!("{parent}{separator}{name}"),
        None => name.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_symbols_imports_and_references() {
        let cases = [
            (
                "python",
                "import a.b as c\nclass A:\n    @p\n    def f(self):\n        c.g()",
                "class A, method A.f | a.b | g",
            ),
            (
                "go",
                "import x \"e/x\"\ntype S struct{}\ntype I interface{ E() }\ntype L = int\nfunc (s *S) F() { x.G() }\nfunc (s *P[K, V]) M() {}\nfunc (Q[T]) N() { H[int](1); x.J[int](1) }",
                "struct S, interface I, method I.E, type L, method S.F, method P.M, method Q.N | e/x | G, H, J",
            ),
            (
                "rust",
                "use a::b;\ntrait T { fn h(); }\nenum E {}\nimpl<X> T for S<X> { fn f() { b::g::<u8>() } }",
                "trait T, method T::h, enum E, method S::f | a::b | g",
            ),
            (
                "typescript",
                "import x from 'y';\ntype U = 1;\nenum E {}\nabstract class C { m() { x.g(new D()) } }",
                "type U, enum E, class C, method C.m | y | g, D",
            ),
            (
                "tsx",
                "interface P {}\nconst V = () => <a>{g()}</a>;",
                "interface P, function V |  | g",
            ),
            (
                "javascript",
                "export * from 'a';\nfunction f() { require( \"b\",); require(\"c\" + d) }",
                "function f | a, b | require, require",
            ),
        ];
        for (language, source, expected) in cases {
            let parsed = parse_source(language, source).unwrap();
            let symbols = parsed.symbols.iter();
            let symbols: Vec<_> = symbols
                .map(|s| format!("{} {}", s.kind, s.qualified_name))
                .collect();
            let imports: Vec<_> = parsed.imports.iter().map(|i| &*i.target).collect();
            let references = parsed.references.iter();
            let references: Vec<_> = references.map(|r| &*r.symbol_name).collect();
            let found = [
                symbols.join(", "),
                imports.join(", "),
                references.join(", "),
            ];
            assert_eq!(found.join(" | "), expected, "{language}");
        }
    }

    #[test]
    fn survives_deep_nesting_and_counts_lines_like_tree_sitter() {
        let nested = format!("x = {}1{}\n", "(".repeat(100_000), ")".repeat(100_000));
        let parsed = parse_source("python", &format!("{nested}\x0c\nafter()\n")).unwrap();
        assert_eq!(parsed.line_count, 3);
        assert_eq!(parsed.references[0].line, 3);
        assert_eq!(parsed.references[0].context, "after()");
    }
}
