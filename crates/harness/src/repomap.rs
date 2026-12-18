//! Repository map: a compact, ranked outline of the code's important symbols
//! (in the spirit of aider's repo map), for agents.
//!
//! * Definitions (functions, methods, structs and classes, enums, traits and
//!   interfaces, type aliases, consts, modules, macros) come from tree-sitter
//!   for Rust, Python, JavaScript, TypeScript/TSX, Go, Java, C and C++, and
//!   from a fast line regex for other source files.
//! * Files are ranked with PageRank over a reference graph: an edge `a -> b`
//!   means `a` mentions an identifier that `b` defines. Each file's rank then
//!   flows to the definitions it references, so a symbol used from many
//!   places ranks high. Paths and identifiers named in the focus text (the
//!   task) are boosted.
//! * The map renders to a token budget (about 4 characters per token): a path
//!   header per file, then one indented `line: signature` per symbol, most
//!   important file first, whole lines only.
//! * Per-file results are cached by content hash, so repeated maps (every
//!   agent, every call) only re-parse files that changed.

use parking_lot::Mutex;
use rayon::prelude::*;
use regex::Regex;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, OnceLock};
use throng_engine::tree::{hash_bytes, Hash, WorkspaceState};
use tree_sitter::{Node, Parser};

/// Rough size of a token for budgeting.
pub const CHARS_PER_TOKEN: usize = 4;
/// Budget of the `repo_map` tool when the agent gives none.
pub const DEFAULT_TOOL_TOKENS: usize = 2000;
/// Budget of the map in a worker's system prompt.
pub const DEFAULT_PROMPT_TOKENS: usize = 1000;

const MAX_FILE_BYTES: usize = 1 << 20;
const MAX_FILES: usize = 20_000;
const MAX_SIG_CHARS: usize = 160;
const CACHE_CAP: usize = 100_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Kind {
    Function,
    Method,
    Struct,
    Class,
    Enum,
    Trait,
    Interface,
    Type,
    Const,
    Module,
    Macro,
}

impl Kind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Kind::Function => "function",
            Kind::Method => "method",
            Kind::Struct => "struct",
            Kind::Class => "class",
            Kind::Enum => "enum",
            Kind::Trait => "trait",
            Kind::Interface => "interface",
            Kind::Type => "type",
            Kind::Const => "const",
            Kind::Module => "module",
            Kind::Macro => "macro",
        }
    }
}

/// How a file's definitions are extracted.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Lang {
    Rust,
    Python,
    JavaScript,
    TypeScript,
    Tsx,
    Go,
    Java,
    C,
    Cpp,
    /// Any other source-like text file: regex fallback.
    Other,
}

/// Extensions that are data, docs or config rather than code: no map entry.
const NOT_CODE: &[&str] = &[
    "md",
    "markdown",
    "txt",
    "rst",
    "adoc",
    "org",
    "json",
    "jsonc",
    "json5",
    "jsonl",
    "ndjson",
    "lock",
    "toml",
    "yaml",
    "yml",
    "ini",
    "cfg",
    "conf",
    "csv",
    "tsv",
    "svg",
    "xml",
    "html",
    "htm",
    "xhtml",
    "css",
    "scss",
    "sass",
    "less",
    "log",
    "sum",
    "mod",
    "properties",
    "env",
    "map",
    "snap",
    "patch",
    "diff",
    "pem",
    "crt",
    "lst",
    "out",
    "err",
    "tmp",
    "bak",
    "gitignore",
    "gitattributes",
    "editorconfig",
    "dockerignore",
    "npmignore",
    "license",
    "sln",
    "csproj",
    "vcxproj",
    "filters",
    "plist",
    "xib",
    "storyboard",
    "ipynb",
    "rtf",
    "tex",
    "bib",
    "po",
    "pot",
    "resx",
    "manifest",
    "ico",
    "png",
    "jpg",
    "jpeg",
    "gif",
    "bmp",
    "webp",
    "pdf",
    "zip",
    "gz",
    "tar",
    "wasm",
    "exe",
    "dll",
    "so",
    "dylib",
    "a",
    "lib",
    "o",
    "obj",
    "pdb",
    "bin",
    "dat",
    "db",
    "sqlite",
    "woff",
    "woff2",
    "ttf",
    "otf",
    "eot",
    "mp3",
    "mp4",
    "wav",
    "ogg",
    "glb",
    "gltf",
    "fbx",
    "blend",
    "rbxm",
    "rbxl",
    "rbxlx",
    "rlib",
    "rmeta",
    "d",
    "pyc",
    "class",
    "jar",
];

impl Lang {
    /// The extractor for a repo-relative path; None for non-code files.
    pub fn of_path(path: &str) -> Option<Lang> {
        let name = path.rsplit('/').next().unwrap_or(path);
        let lower = name.to_ascii_lowercase();
        if lower.ends_with(".min.js") || lower.ends_with(".min.css") || lower.ends_with(".d.ts.map") {
            return None;
        }
        let (stem, ext) = lower.rsplit_once('.')?;
        if stem.is_empty() {
            return None;
        }
        Some(match ext {
            "rs" => Lang::Rust,
            "py" | "pyi" | "pyw" => Lang::Python,
            "js" | "mjs" | "cjs" | "jsx" => Lang::JavaScript,
            "ts" | "mts" | "cts" => Lang::TypeScript,
            "tsx" => Lang::Tsx,
            "go" => Lang::Go,
            "java" => Lang::Java,
            "c" | "h" => Lang::C,
            "cc" | "cpp" | "cxx" | "c++" | "hpp" | "hh" | "hxx" | "h++" | "ipp" | "tpp" | "inl" | "cu" | "cuh" => Lang::Cpp,
            e if NOT_CODE.contains(&e) => return None,
            _ => Lang::Other,
        })
    }

    pub(crate) fn grammar(self) -> Option<tree_sitter::Language> {
        Some(match self {
            Lang::Rust => tree_sitter_rust::LANGUAGE.into(),
            Lang::Python => tree_sitter_python::LANGUAGE.into(),
            Lang::JavaScript => tree_sitter_javascript::LANGUAGE.into(),
            Lang::TypeScript => tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(),
            Lang::Tsx => tree_sitter_typescript::LANGUAGE_TSX.into(),
            Lang::Go => tree_sitter_go::LANGUAGE.into(),
            Lang::Java => tree_sitter_java::LANGUAGE.into(),
            Lang::C => tree_sitter_c::LANGUAGE.into(),
            Lang::Cpp => tree_sitter_cpp::LANGUAGE.into(),
            Lang::Other => return None,
        })
    }
}

/// The enclosing impl/class/trait/interface of a member, shown as context.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Parent {
    pub line: usize,
    pub signature: String,
}

/// One definition.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Symbol {
    pub name: String,
    pub kind: Kind,
    /// 1-based line of the definition's name.
    pub line: usize,
    /// The declaration on one line, without its body.
    pub signature: String,
    pub parent: Option<Parent>,
}

/// What one file defines and which identifiers it mentions.
#[derive(Debug, Default)]
pub struct FileTags {
    pub defs: Vec<Symbol>,
    /// Identifier -> occurrences, sorted by identifier.
    pub refs: Vec<(Box<str>, u32)>,
}

impl FileTags {
    pub fn build(lang: Lang, src: &str) -> FileTags {
        FileTags { defs: extract_lang(lang, src), refs: count_idents(src) }
    }
}

/// Definitions in `src`, choosing the extractor by `path`'s extension.
pub fn extract(path: &str, src: &str) -> Vec<Symbol> {
    match Lang::of_path(path) {
        Some(l) => extract_lang(l, src),
        None => Vec::new(),
    }
}

/// Definitions in `src` for a known language (regex fallback if the parser fails).
pub fn extract_lang(lang: Lang, src: &str) -> Vec<Symbol> {
    thread_local! {
        static PARSER: RefCell<Parser> = RefCell::new(Parser::new());
    }
    if let Some(g) = lang.grammar() {
        let tree = PARSER.with(|p| {
            let mut p = p.borrow_mut();
            p.reset();
            p.set_language(&g).ok()?;
            p.parse(src, None)
        });
        if let Some(tree) = tree {
            return ts_defs(lang, tree.root_node(), src);
        }
    }
    regex_defs(src)
}

// ---------------------------------------------------------------------------
// tree-sitter extraction

struct Def<'t> {
    kind: Kind,
    name: Node<'t>,
    sig: String,
}

enum Act<'t> {
    /// Not a definition: look inside.
    Descend,
    /// Not a definition and nothing worth finding inside (bodies, expressions).
    Skip,
    /// Not a definition itself, but its members belong to it (a Rust impl).
    Container(Parent),
    Defs {
        defs: Vec<Def<'t>>,
        container: bool,
        descend: bool,
    },
}

fn one(kind: Kind, name: Option<Node<'_>>, sig: String) -> Act<'_> {
    match name {
        Some(name) => Act::Defs { defs: vec![Def { kind, name, sig }], container: false, descend: false },
        None => Act::Skip,
    }
}

fn container(kind: Kind, name: Option<Node<'_>>, sig: String) -> Act<'_> {
    match name {
        Some(name) => Act::Defs { defs: vec![Def { kind, name, sig }], container: true, descend: true },
        None => Act::Descend,
    }
}

fn line_of(n: Node) -> usize {
    n.start_position().row + 1
}

fn text<'a>(n: Node, src: &'a str) -> &'a str {
    src.get(n.byte_range()).unwrap_or("")
}

fn field<'t>(n: Node<'t>, f: &str) -> Option<Node<'t>> {
    n.child_by_field_name(f)
}

/// The declaration from `start` up to the node's body (or its first logical
/// line when it has none), on one line.
fn head(src: &str, start: usize, n: Node, body: Option<Node>) -> String {
    let raw = match body {
        Some(b) if b.start_byte() >= start => src.get(start..b.start_byte()).unwrap_or(""),
        _ => first_logical_line(src.get(start..n.end_byte()).unwrap_or("")),
    };
    clean_sig(raw)
}

/// The first line of `s`, extended while parentheses are open (multi-line
/// parameter lists), at most 12 lines.
fn first_logical_line(s: &str) -> &str {
    let mut depth: i32 = 0;
    let mut lines = 0;
    for (i, c) in s.char_indices() {
        match c {
            '(' | '[' => depth += 1,
            ')' | ']' => depth -= 1,
            '\n' => {
                lines += 1;
                if depth <= 0 || lines >= 12 {
                    return &s[..i];
                }
            }
            _ => {}
        }
    }
    s
}

/// Drop `//` comments, collapse whitespace, tidy brackets, drop trailing
/// openers and terminators, and cap the length.
fn clean_sig(raw: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for l in raw.lines() {
        let mut l = l;
        if let Some(i) = l.find("//") {
            let before = &l[..i];
            if before.matches('"').count() % 2 == 0 && before.matches('\'').count() % 2 == 0 && (i == 0 || before.ends_with(char::is_whitespace) || before.ends_with(',')) {
                l = before;
            }
        }
        parts.push(l);
    }
    let mut s = parts.join(" ").split_whitespace().collect::<Vec<_>>().join(" ");
    if parts.len() > 1 {
        // A parameter list that was spread over lines.
        for (a, b) in [("( ", "("), (" )", ")"), (",)", ")"), ("[ ", "["), (" ]", "]")] {
            if s.contains(a) {
                s = s.replace(a, b);
            }
        }
    }
    let s = s.trim_end_matches(|c: char| c.is_whitespace() || matches!(c, '{' | ':' | ';' | '=' | ',' | '('));
    let s = s.trim_end();
    if s.chars().count() > MAX_SIG_CHARS {
        let cut: String = s.chars().take(MAX_SIG_CHARS - 3).collect();
        format!("{}...", cut.trim_end())
    } else {
        s.to_string()
    }
}

/// `Foo::bar<T>` -> `bar`; `"name"` -> `name`.
fn clean_name(s: &str) -> String {
    let s = s.trim().trim_matches(|c| c == '"' || c == '\'' || c == '`');
    let s = s.rsplit("::").next().unwrap_or(s);
    let s = s.split('<').next().unwrap_or(s);
    s.rsplit('.').next().unwrap_or(s).trim().to_string()
}

fn ts_defs(lang: Lang, root: Node, src: &str) -> Vec<Symbol> {
    let mut out: Vec<Symbol> = Vec::new();
    let mut stack: Vec<(Node, Option<Parent>)> = vec![(root, None)];
    let mut cursor = root.walk();
    while let Some((node, parent)) = stack.pop() {
        let (descend, child_parent) = match classify(lang, node, src) {
            Act::Descend => (true, parent.clone()),
            Act::Skip => (false, None),
            Act::Container(p) => (true, Some(p)),
            Act::Defs { defs, container, descend } => {
                let mut header = None;
                for d in defs {
                    let name = clean_name(text(d.name, src));
                    if name.is_empty() || d.sig.is_empty() {
                        continue;
                    }
                    let kind = if d.kind == Kind::Function && parent.is_some() { Kind::Method } else { d.kind };
                    let line = line_of(d.name);
                    if header.is_none() {
                        header = Some(Parent { line, signature: d.sig.clone() });
                    }
                    out.push(Symbol { name, kind, line, signature: d.sig, parent: parent.clone() });
                }
                if container {
                    match header {
                        Some(h) => (true, Some(h)),
                        None => (true, parent.clone()),
                    }
                } else {
                    (descend, parent.clone())
                }
            }
        };
        if descend {
            let children: Vec<Node> = node.named_children(&mut cursor).collect();
            for c in children.into_iter().rev() {
                stack.push((c, child_parent.clone()));
            }
        }
    }
    out.sort_by_key(|s| s.line);
    out
}

fn classify<'t>(lang: Lang, n: Node<'t>, src: &str) -> Act<'t> {
    match lang {
        Lang::Rust => classify_rust(n, src),
        Lang::Python => classify_python(n, src),
        Lang::JavaScript | Lang::TypeScript | Lang::Tsx => classify_js(n, src),
        Lang::Go => classify_go(n, src),
        Lang::Java => classify_java(n, src),
        Lang::C | Lang::Cpp => classify_c(lang, n, src),
        Lang::Other => Act::Skip,
    }
}

fn classify_rust<'t>(n: Node<'t>, src: &str) -> Act<'t> {
    let s = n.start_byte();
    let name = field(n, "name");
    let body = field(n, "body");
    match n.kind() {
        "function_item" | "function_signature_item" => one(Kind::Function, name, head(src, s, n, body)),
        "struct_item" | "union_item" => one(Kind::Struct, name, head(src, s, n, body.filter(|b| b.kind() == "field_declaration_list"))),
        "enum_item" => one(Kind::Enum, name, head(src, s, n, body)),
        "trait_item" => container(Kind::Trait, name, head(src, s, n, body)),
        "type_item" => one(Kind::Type, name, head(src, s, n, None)),
        "const_item" | "static_item" => one(Kind::Const, name, head(src, s, n, None)),
        "macro_definition" => one(Kind::Macro, name, format!("macro_rules! {}", name.map(|x| text(x, src)).unwrap_or(""))),
        "mod_item" if body.is_some() => match name {
            Some(name) => Act::Defs { defs: vec![Def { kind: Kind::Module, name, sig: head(src, s, n, body) }], container: false, descend: true },
            None => Act::Descend,
        },
        "mod_item" => Act::Skip,
        "impl_item" => {
            let line = field(n, "type").map(line_of).unwrap_or_else(|| line_of(n));
            Act::Container(Parent { line, signature: head(src, s, n, body) })
        }
        "use_declaration" | "extern_crate_declaration" | "attribute_item" | "inner_attribute_item" | "line_comment" | "block_comment" | "let_declaration" | "expression_statement" => Act::Skip,
        _ => Act::Descend,
    }
}

fn is_upper_const(name: &str) -> bool {
    name.chars().any(|c| c.is_ascii_uppercase()) && name.chars().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
}

fn classify_python<'t>(n: Node<'t>, src: &str) -> Act<'t> {
    let s = n.start_byte();
    let name = field(n, "name");
    let body = field(n, "body");
    match n.kind() {
        "function_definition" => one(Kind::Function, name, head(src, s, n, body)),
        "class_definition" => container(Kind::Class, name, head(src, s, n, body)),
        "type_alias_statement" => one(Kind::Type, field(n, "left"), head(src, s, n, None)),
        "expression_statement" => {
            if n.parent().map(|p| p.kind()) != Some("module") {
                return Act::Skip;
            }
            let Some(a) = n.named_child(0).filter(|a| a.kind() == "assignment") else { return Act::Skip };
            match field(a, "left").filter(|l| l.kind() == "identifier") {
                Some(l) if is_upper_const(text(l, src)) => one(Kind::Const, Some(l), head(src, s, n, None)),
                _ => Act::Skip,
            }
        }
        "import_statement" | "import_from_statement" | "comment" | "string" => Act::Skip,
        _ => Act::Descend,
    }
}

fn classify_js<'t>(n: Node<'t>, src: &str) -> Act<'t> {
    // Exported declarations show their `export` keyword.
    let s = match n.parent() {
        Some(p) if p.kind() == "export_statement" => p.start_byte(),
        _ => n.start_byte(),
    };
    let name = field(n, "name");
    let body = field(n, "body");
    match n.kind() {
        "function_declaration" | "generator_function_declaration" => one(Kind::Function, name, head(src, s, n, body)),
        "function_signature" => one(Kind::Function, name, head(src, s, n, None)),
        "class_declaration" | "abstract_class_declaration" => container(Kind::Class, name, head(src, s, n, body)),
        "interface_declaration" => container(Kind::Interface, name, head(src, s, n, body)),
        "enum_declaration" => one(Kind::Enum, name, head(src, s, n, body)),
        "type_alias_declaration" => one(Kind::Type, name, head(src, s, n, None)),
        "method_definition" => one(Kind::Method, name, head(src, n.start_byte(), n, body)),
        "method_signature" | "abstract_method_signature" => one(Kind::Method, name, head(src, n.start_byte(), n, None)),
        "internal_module" | "module" => match name {
            Some(name) => Act::Defs { defs: vec![Def { kind: Kind::Module, name, sig: head(src, s, n, body) }], container: false, descend: true },
            None => Act::Descend,
        },
        "lexical_declaration" | "variable_declaration" => {
            let top = match n.parent() {
                None => true,
                Some(p) => match p.kind() {
                    "program" | "export_statement" => true,
                    "statement_block" => p.parent().map(|g| matches!(g.kind(), "internal_module" | "module")).unwrap_or(false),
                    _ => false,
                },
            };
            if !top {
                return Act::Skip;
            }
            let is_const = n.child(0).map(|k| k.kind() == "const").unwrap_or(false);
            let mut defs = Vec::new();
            let mut c = n.walk();
            for d in n.named_children(&mut c).filter(|d| d.kind() == "variable_declarator") {
                let Some(nm) = field(d, "name").filter(|x| x.kind() == "identifier") else { continue };
                let value = field(d, "value");
                match value {
                    Some(v) if matches!(v.kind(), "arrow_function" | "function_expression" | "function" | "generator_function") => {
                        defs.push(Def { kind: Kind::Function, name: nm, sig: head(src, s, d, field(v, "body")) });
                    }
                    _ if is_const => defs.push(Def { kind: Kind::Const, name: nm, sig: clean_sig(first_logical_line(src.get(s..d.end_byte()).unwrap_or(""))) }),
                    _ => {}
                }
            }
            if defs.is_empty() {
                Act::Skip
            } else {
                Act::Defs { defs, container: false, descend: false }
            }
        }
        "import_statement" | "comment" | "string" | "template_string" => Act::Skip,
        _ => Act::Descend,
    }
}

fn classify_go<'t>(n: Node<'t>, src: &str) -> Act<'t> {
    let s = n.start_byte();
    let name = field(n, "name");
    let body = field(n, "body");
    match n.kind() {
        "function_declaration" => one(Kind::Function, name, head(src, s, n, body)),
        "method_declaration" => one(Kind::Method, name, head(src, s, n, body)),
        "type_spec" | "type_alias" => {
            let sig = format!("type {}", head(src, s, n, None));
            match field(n, "type").map(|t| t.kind()) {
                Some("struct_type") => one(Kind::Struct, name, sig),
                Some("interface_type") => container(Kind::Interface, name, sig),
                _ => one(Kind::Type, name, sig),
            }
        }
        "method_elem" | "method_spec" => one(Kind::Method, name, head(src, s, n, None)),
        "const_spec" => {
            let sig = format!("const {}", head(src, s, n, None));
            let mut c = n.walk();
            let defs: Vec<Def> = n.children_by_field_name("name", &mut c).filter(|x| x.kind() == "identifier").map(|x| Def { kind: Kind::Const, name: x, sig: sig.clone() }).collect();
            if defs.is_empty() {
                Act::Skip
            } else {
                Act::Defs { defs, container: false, descend: false }
            }
        }
        "source_file" | "type_declaration" | "const_declaration" | "interface_type" => Act::Descend,
        _ => Act::Skip,
    }
}

fn strip_annotations(sig: String) -> String {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"^(?:@[\w.]+(?:\([^)]*\))?\s*)+").unwrap());
    match re.find(&sig) {
        Some(m) if m.end() < sig.len() => sig[m.end()..].to_string(),
        _ => sig,
    }
}

fn classify_java<'t>(n: Node<'t>, src: &str) -> Act<'t> {
    let s = n.start_byte();
    let name = field(n, "name");
    let body = field(n, "body");
    let sig = |b: Option<Node>| strip_annotations(head(src, s, n, b));
    match n.kind() {
        "class_declaration" | "record_declaration" => container(Kind::Class, name, sig(body)),
        "interface_declaration" | "annotation_type_declaration" => container(Kind::Interface, name, sig(body)),
        "enum_declaration" => container(Kind::Enum, name, sig(body)),
        "method_declaration" | "constructor_declaration" | "compact_constructor_declaration" => one(Kind::Method, name, sig(body)),
        "field_declaration" | "constant_declaration" => {
            let mut c = n.walk();
            let constant = n.kind() == "constant_declaration"
                || n.children(&mut c).any(|m| {
                    m.kind() == "modifiers" && {
                        let words: Vec<&str> = text(m, src).split_whitespace().collect();
                        words.contains(&"static") && words.contains(&"final")
                    }
                });
            if !constant {
                return Act::Skip;
            }
            let sig = sig(None);
            let mut c = n.walk();
            let defs: Vec<Def> = n.children_by_field_name("declarator", &mut c).filter_map(|d| field(d, "name")).map(|x| Def { kind: Kind::Const, name: x, sig: sig.clone() }).collect();
            if defs.is_empty() {
                Act::Skip
            } else {
                Act::Defs { defs, container: false, descend: false }
            }
        }
        "program" | "class_body" | "interface_body" | "enum_body" | "enum_body_declarations" | "annotation_type_body" | "package_declaration" => Act::Descend,
        _ => Act::Skip,
    }
}

/// Follow a C/C++ declarator to its name. Returns (name, qualified, is a
/// function declarator that is not a function pointer).
fn c_declarator_name(mut n: Node) -> Option<(Node, bool, bool)> {
    let mut qualified = false;
    let mut func = false;
    let mut paren_after_func = false;
    for _ in 0..24 {
        match n.kind() {
            "identifier" | "field_identifier" | "type_identifier" | "destructor_name" | "operator_name" | "namespace_identifier" => return Some((n, qualified, func && !paren_after_func)),
            "qualified_identifier" => {
                qualified = true;
                n = field(n, "name")?;
            }
            "template_function" | "template_type" | "template_method" => n = field(n, "name")?,
            "function_declarator" => {
                func = true;
                n = field(n, "declarator")?;
            }
            "parenthesized_declarator" => {
                if func {
                    paren_after_func = true;
                }
                n = n.named_child(0)?;
            }
            _ => {
                n = match field(n, "declarator") {
                    Some(d) => d,
                    None => n.named_child(n.named_child_count().checked_sub(1)?)?,
                };
            }
        }
    }
    None
}

fn classify_c<'t>(lang: Lang, n: Node<'t>, src: &str) -> Act<'t> {
    let s = n.start_byte();
    let name = field(n, "name");
    let body = field(n, "body");
    let cpp = lang == Lang::Cpp;
    match n.kind() {
        "function_definition" => match field(n, "declarator").and_then(c_declarator_name) {
            Some((nm, qualified, _)) => one(if qualified { Kind::Method } else { Kind::Function }, Some(nm), head(src, s, n, body)),
            None => Act::Skip,
        },
        "declaration" | "field_declaration" => {
            // Prototypes and method declarations; top-level consts.
            if n.kind() == "field_declaration" && !cpp {
                return Act::Skip;
            }
            let mut c = n.walk();
            let decls: Vec<Node> = n.children_by_field_name("declarator", &mut c).collect();
            let mut defs = Vec::new();
            let sig = head(src, s, n, None);
            for d in decls {
                if let Some((nm, qualified, func)) = c_declarator_name(d) {
                    if func {
                        defs.push(Def { kind: if qualified { Kind::Method } else { Kind::Function }, name: nm, sig: sig.clone() });
                    }
                }
            }
            if defs.is_empty() && n.kind() == "declaration" && n.parent().map(|p| p.kind() == "translation_unit").unwrap_or(false) {
                let mut c = n.walk();
                let is_const = n.children(&mut c).any(|q| q.kind() == "type_qualifier" && matches!(text(q, src), "const" | "constexpr" | "constinit"));
                if is_const {
                    let mut c = n.walk();
                    for d in n.children_by_field_name("declarator", &mut c) {
                        if let Some((nm, _, false)) = c_declarator_name(d) {
                            defs.push(Def { kind: Kind::Const, name: nm, sig: sig.clone() });
                        }
                    }
                }
            }
            if defs.is_empty() {
                // `struct Name {...};` and friends live in the type.
                Act::Descend
            } else {
                Act::Defs { defs, container: false, descend: false }
            }
        }
        "struct_specifier" | "union_specifier" | "class_specifier" if body.is_some() => {
            let kind = if n.kind() == "class_specifier" { Kind::Class } else { Kind::Struct };
            match name {
                Some(nm) => Act::Defs { defs: vec![Def { kind, name: nm, sig: head(src, s, n, body) }], container: cpp, descend: cpp },
                None => Act::Skip,
            }
        }
        "enum_specifier" if body.is_some() => one(Kind::Enum, name, head(src, s, n, body)),
        "struct_specifier" | "union_specifier" | "class_specifier" | "enum_specifier" => Act::Skip,
        "type_definition" => {
            let mut sig = head(src, s, n, None);
            let mut c = n.walk();
            let names: Vec<Node> = n.children_by_field_name("declarator", &mut c).filter_map(|d| c_declarator_name(d).map(|x| x.0)).collect();
            if let Some(first) = names.first() {
                let nm = text(*first, src);
                if !sig.contains(nm) {
                    sig = format!("{sig} ... {nm}");
                }
            }
            let defs: Vec<Def> = names.into_iter().map(|x| Def { kind: Kind::Type, name: x, sig: sig.clone() }).collect();
            // Look inside for `typedef struct Name {...}`.
            Act::Defs { defs, container: false, descend: true }
        }
        "alias_declaration" => one(Kind::Type, name, head(src, s, n, None)),
        "namespace_definition" => match name {
            Some(nm) => Act::Defs { defs: vec![Def { kind: Kind::Module, name: nm, sig: head(src, s, n, body) }], container: false, descend: true },
            None => Act::Descend,
        },
        "preproc_def" => one(Kind::Const, name, head(src, s, n, None)),
        "preproc_function_def" => one(Kind::Macro, name, head(src, s, n, None)),
        "comment" | "preproc_include" | "string_literal" | "expression_statement" | "compound_statement" | "initializer_list" => Act::Skip,
        _ => Act::Descend,
    }
}

// ---------------------------------------------------------------------------
// Regex fallback for other languages

fn regex_defs(src: &str) -> Vec<Symbol> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| {
        Regex::new(
            r"^(\s*)(?:(?:export|default|public|private|protected|internal|static|async|abstract|final|open|override|sealed|inline|unsafe|extern|virtual|local|data|case|partial|readonly|pub(?:\([^)]*\))?)\s+)*(fn|func|function|def|defp|defmodule|defmacro|class|struct|interface|trait|enum|typealias|typedef|type|const|module|namespace|protocol|object|record|sub|proc|macro|fun)\s+(?:self\.)?([A-Za-z_$][A-Za-z0-9_$]*[?!]?)",
        )
        .unwrap()
    });
    let mut out = Vec::new();
    for (i, line) in src.lines().enumerate() {
        if line.len() > 400 {
            continue;
        }
        let Some(c) = re.captures(line) else { continue };
        let indented = !c[1].is_empty();
        let kind = match &c[2] {
            "fn" | "func" | "function" | "def" | "defp" | "sub" | "proc" | "fun" => {
                if indented {
                    Kind::Method
                } else {
                    Kind::Function
                }
            }
            "class" | "object" | "record" => Kind::Class,
            "struct" => Kind::Struct,
            "interface" | "protocol" => Kind::Interface,
            "trait" => Kind::Trait,
            "enum" => Kind::Enum,
            "type" | "typedef" | "typealias" if !indented => Kind::Type,
            "const" if !indented => Kind::Const,
            "module" | "namespace" | "defmodule" => Kind::Module,
            "macro" | "defmacro" => Kind::Macro,
            _ => continue,
        };
        let sig = clean_sig(line);
        if sig.is_empty() {
            continue;
        }
        out.push(Symbol { name: c[3].to_string(), kind, line: i + 1, signature: sig, parent: None });
    }
    out
}

// ---------------------------------------------------------------------------
// References

/// Count identifier-like words (ASCII, at least 2 characters).
fn count_idents(src: &str) -> Vec<(Box<str>, u32)> {
    let b = src.as_bytes();
    let mut counts: HashMap<&str, u32> = HashMap::new();
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        if c.is_ascii_alphabetic() || c == b'_' {
            let start = i;
            while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_') {
                i += 1;
            }
            let len = i - start;
            if (2..=80).contains(&len) {
                *counts.entry(&src[start..i]).or_insert(0) += 1;
            }
        } else if c.is_ascii_digit() {
            while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_') {
                i += 1;
            }
        } else {
            i += 1;
        }
    }
    let mut v: Vec<(Box<str>, u32)> = counts.into_iter().map(|(k, n)| (Box::from(k), n)).collect();
    v.sort_unstable_by(|a, b| a.0.cmp(&b.0));
    v
}

// ---------------------------------------------------------------------------
// Cache

fn cache() -> &'static Mutex<HashMap<(Hash, Lang), Arc<FileTags>>> {
    static C: OnceLock<Mutex<HashMap<(Hash, Lang), Arc<FileTags>>>> = OnceLock::new();
    C.get_or_init(Default::default)
}

/// Tags for a file with content hash `hash`, parsing only on a cache miss.
/// `load` returns Err for an unreadable file (not cached) and Ok(None) for
/// one that is binary or too large (cached as empty).
fn tags_cached(lang: Lang, hash: Hash, load: impl FnOnce() -> Result<Option<String>, ()>) -> Option<Arc<FileTags>> {
    if let Some(t) = cache().lock().get(&(hash, lang)) {
        return Some(t.clone());
    }
    let tags = match load() {
        Err(()) => return None,
        Ok(None) => Arc::new(FileTags::default()),
        Ok(Some(src)) => Arc::new(FileTags::build(lang, &src)),
    };
    let mut c = cache().lock();
    if c.len() >= CACHE_CAP {
        c.clear();
    }
    Some(c.entry((hash, lang)).or_insert(tags).clone())
}

fn decode(b: Vec<u8>) -> Option<String> {
    if b.len() > MAX_FILE_BYTES || b[..b.len().min(8192)].contains(&0) {
        return None;
    }
    Some(match String::from_utf8(b) {
        Ok(s) => s,
        Err(e) => String::from_utf8_lossy(e.as_bytes()).into_owned(),
    })
}

/// Paths that are vendored or generated rather than the project's own code.
fn skip_path(p: &str) -> bool {
    let p = p.to_ascii_lowercase();
    ["vendor/", "third_party/", "third-party/", "dist/", "build/", "out/", "__pycache__/", ".venv/", "venv/", "site-packages/", "bower_components/", ".next/", "coverage/"]
        .iter()
        .any(|d| p.starts_with(d) || p.contains(&format!("/{d}")))
}

// ---------------------------------------------------------------------------
// The map

pub struct MapFile {
    pub path: String,
    pub tags: Arc<FileTags>,
}

/// A symbol with its rank.
pub struct Ranked<'a> {
    pub path: &'a str,
    pub symbol: &'a Symbol,
    pub score: f64,
}

#[derive(Clone, Copy)]
struct Rk {
    file: usize,
    sym: usize,
    score: f64,
}

#[derive(Default)]
struct Focus {
    /// Files named by path: strongly boosted.
    files: HashSet<usize>,
    /// Files under a named directory or with a named stem: personalised only.
    near: HashSet<usize>,
    /// Every identifier-like word in the focus text.
    idents: HashSet<String>,
    /// Code-looking identifiers (snake_case, camelCase) that something defines.
    strong: HashSet<String>,
}

/// snake_case, kebab-case or camelCase/PascalCase with at least two parts.
fn is_compound(w: &str) -> bool {
    let b = w.as_bytes();
    w.trim_matches(|c| c == '_' || c == '-').contains(['_', '-']) || b.windows(2).any(|p| p[0].is_ascii_lowercase() && p[1].is_ascii_uppercase())
}

pub struct RepoMap {
    files: Vec<MapFile>,
}

impl RepoMap {
    /// The map of a workspace state (base plus the agent's overlay).
    pub fn from_state(state: &WorkspaceState) -> RepoMap {
        let list: Vec<(String, Hash, Lang)> =
            state.files().into_iter().filter(|(p, _)| !crate::guard::is_secret_path(p) && !skip_path(p)).filter_map(|(p, h)| Lang::of_path(&p).map(|l| (p, h, l))).take(MAX_FILES).collect();
        let files: Vec<MapFile> = list.par_iter().filter_map(|(p, h, l)| tags_cached(*l, *h, || state.read(p).map(decode).map_err(|_| ())).map(|tags| MapFile { path: p.clone(), tags })).collect();
        RepoMap { files }
    }

    /// The map of in-memory sources `(path, content)`.
    pub fn from_sources<'a>(sources: impl IntoIterator<Item = (&'a str, &'a str)>) -> RepoMap {
        let mut list: Vec<(&str, &str)> = sources.into_iter().filter(|(p, _)| !crate::guard::is_secret_path(p)).collect();
        list.sort_by(|a, b| a.0.cmp(b.0));
        list.dedup_by(|a, b| a.0 == b.0);
        let files = list
            .par_iter()
            .filter_map(|(p, src)| {
                let lang = Lang::of_path(p)?;
                let tags = tags_cached(lang, hash_bytes(src.as_bytes()), || Ok(decode(src.as_bytes().to_vec())))?;
                Some(MapFile { path: p.to_string(), tags })
            })
            .collect();
        RepoMap { files }
    }

    pub fn files(&self) -> &[MapFile] {
        &self.files
    }

    pub fn symbol_count(&self) -> usize {
        self.files.iter().map(|f| f.tags.defs.len()).sum()
    }

    fn parse_focus(&self, text: &str, defines: &HashMap<&str, usize>) -> Focus {
        let mut f = Focus::default();
        if text.trim().is_empty() {
            return f;
        }
        let mut stems: HashMap<String, Vec<usize>> = HashMap::new();
        for (i, file) in self.files.iter().enumerate() {
            let name = file.path.rsplit('/').next().unwrap_or(&file.path);
            let stem = name.split('.').next().unwrap_or(name).to_ascii_lowercase();
            if stem.len() >= 4 {
                stems.entry(stem).or_default().push(i);
            }
        }
        let mut seen: HashSet<&str> = HashSet::new();
        for raw in text.split(|c: char| c.is_whitespace() || matches!(c, ',' | ';' | '"' | '\'' | '`' | '(' | ')' | '[' | ']' | '{' | '}' | '<' | '>' | '|' | '=' | '*')) {
            let raw = raw.trim_matches(|c: char| matches!(c, '.' | ':' | '!' | '?' | '#' | '@'));
            if raw.is_empty() || !seen.insert(raw) {
                continue;
            }
            let t = raw.replace('\\', "/");
            let t = t.trim_start_matches("./").trim_end_matches('/');
            if !t.is_empty() && (t.contains('/') || (t.contains('.') && !t.starts_with('.'))) && !t.contains("://") {
                let suffix = format!("/{t}");
                let dir = format!("{t}/");
                let inner = format!("/{t}/");
                for (i, file) in self.files.iter().enumerate() {
                    if file.path == t || file.path.ends_with(&suffix) {
                        f.files.insert(i);
                    } else if file.path.starts_with(&dir) || file.path.contains(&inner) {
                        f.near.insert(i);
                    }
                }
            }
            for w in t.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_')) {
                if w.len() < 2 || w.as_bytes()[0].is_ascii_digit() {
                    continue;
                }
                if let Some(v) = stems.get(&w.to_ascii_lowercase()) {
                    f.near.extend(v.iter().copied());
                }
                if is_compound(w) && w.len() >= 4 && defines.contains_key(w) {
                    f.strong.insert(w.to_string());
                }
                f.idents.insert(w.to_string());
            }
        }
        f
    }

    /// Symbols, best first, with the rank of each file.
    fn rank_inner(&self, focus: &str) -> (Vec<Rk>, Vec<f64>) {
        let n = self.files.len();
        if n == 0 {
            return (Vec::new(), Vec::new());
        }
        // Defined identifiers, numbered in file order, and who defines each.
        let mut ident_ix: HashMap<&str, usize> = HashMap::new();
        let mut definers: Vec<Vec<usize>> = Vec::new();
        for (i, f) in self.files.iter().enumerate() {
            for s in &f.tags.defs {
                let k = *ident_ix.entry(s.name.as_str()).or_insert_with(|| {
                    definers.push(Vec::new());
                    definers.len() - 1
                });
                if definers[k].last() != Some(&i) {
                    definers[k].push(i);
                }
            }
        }
        let focus = self.parse_focus(focus, &ident_ix);
        let mut ident_mul = vec![1.0f64; definers.len()];
        for (ident, &k) in ident_ix.iter() {
            let mut m = 1.0;
            if focus.idents.contains(*ident) {
                m *= 10.0;
            }
            if ident.len() >= 8 && is_compound(ident) {
                m *= 10.0;
            }
            if ident.starts_with('_') {
                m *= 0.1;
            }
            if ident.len() <= 2 {
                m *= 0.1;
            }
            if definers[k].len() > 5 {
                m *= 0.1;
            }
            ident_mul[k] = m;
        }
        // Every edge: file `src` mentions identifier `k`, which `dst` defines.
        let visit = |cb: &mut dyn FnMut(usize, usize, usize, f64)| {
            for (src, f) in self.files.iter().enumerate() {
                for (ident, cnt) in f.tags.refs.iter() {
                    let Some(&k) = ident_ix.get(&**ident) else { continue };
                    let w = ident_mul[k] * (*cnt as f64).sqrt();
                    for &dst in &definers[k] {
                        if dst != src {
                            cb(src, dst, k, w);
                        }
                    }
                }
            }
        };
        let mut out_w = vec![0.0f64; n];
        let mut agg: HashMap<(usize, usize), f64> = HashMap::new();
        visit(&mut |s, d, _, w| {
            out_w[s] += w;
            *agg.entry((s, d)).or_insert(0.0) += w;
        });
        let mut edges: Vec<(usize, usize, f64)> = agg.into_iter().map(|((s, d), w)| (s, d, w)).collect();
        edges.sort_by(|a, b| (a.0, a.1).cmp(&(b.0, b.1)));
        let mut p: Vec<f64> = (0..n)
            .map(|i| {
                1.0 + if focus.files.contains(&i) {
                    100.0
                } else if focus.near.contains(&i) {
                    10.0
                } else {
                    0.0
                }
            })
            .collect();
        let total: f64 = p.iter().sum();
        p.iter_mut().for_each(|x| *x /= total);
        let file_rank = pagerank(n, &edges, &out_w, &p);

        // Each file's rank flows to the definitions it mentions.
        let mut def_rank: HashMap<(usize, usize), f64> = HashMap::new();
        visit(&mut |s, d, k, w| {
            *def_rank.entry((d, k)).or_insert(0.0) += file_rank[s] * w / out_w[s];
        });

        // Plus a small share of the defining file's own rank, so definitions
        // nobody mentions still order by how central their file is.
        let mut rks: Vec<Rk> = Vec::with_capacity(self.symbol_count());
        for (i, f) in self.files.iter().enumerate() {
            for (j, s) in f.tags.defs.iter().enumerate() {
                let k = ident_ix[s.name.as_str()];
                let score = def_rank.get(&(i, k)).copied().unwrap_or(0.0) + 0.01 * file_rank[i] * ident_mul[k];
                rks.push(Rk { file: i, sym: j, score });
            }
        }
        // Named files and identifiers go ahead of everything else.
        let top = rks.iter().map(|r| r.score).fold(0.0f64, f64::max);
        for r in rks.iter_mut() {
            if focus.files.contains(&r.file) || focus.strong.contains(&self.files[r.file].tags.defs[r.sym].name) {
                r.score = r.score * 10.0 + top;
            }
        }
        rks.sort_by(|a, b| {
            b.score
                .partial_cmp(&a.score)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then(file_rank[b.file].partial_cmp(&file_rank[a.file]).unwrap_or(std::cmp::Ordering::Equal))
                .then_with(|| self.files[a.file].path.cmp(&self.files[b.file].path))
                .then(a.sym.cmp(&b.sym))
        });
        (rks, file_rank)
    }

    /// Every symbol, most important first.
    pub fn ranked(&self, focus: &str) -> Vec<Ranked<'_>> {
        self.rank_inner(focus).0.into_iter().map(|r| Ranked { path: &self.files[r.file].path, symbol: &self.files[r.file].tags.defs[r.sym], score: r.score }).collect()
    }

    /// Render the most important symbols in at most `max_tokens` tokens
    /// (`max_tokens * 4` bytes). Files appear in order of their best symbol;
    /// inside a file, symbols are in line order under their impl/class.
    pub fn render(&self, focus: &str, max_tokens: usize) -> String {
        let (rks, _) = self.rank_inner(focus);
        let cap = max_tokens.saturating_mul(CHARS_PER_TOKEN);
        if rks.is_empty() || cap == 0 {
            return String::new();
        }
        // Each symbol line takes at least 7 bytes; duplicates take none.
        let mut lo = 0usize;
        let mut hi = rks.len().min(cap / 7 * 2 + 16);
        while lo < hi {
            let mid = (lo + hi).div_ceil(2);
            if self.render_top(&rks[..mid]).len() <= cap {
                lo = mid;
            } else {
                hi = mid - 1;
            }
        }
        self.render_top(&rks[..lo])
    }

    fn render_top(&self, rks: &[Rk]) -> String {
        let mut order: Vec<usize> = Vec::new();
        let mut groups: HashMap<usize, Vec<usize>> = HashMap::new();
        for r in rks {
            groups
                .entry(r.file)
                .or_insert_with(|| {
                    order.push(r.file);
                    Vec::new()
                })
                .push(r.sym);
        }
        let mut out = String::new();
        for f in order {
            let file = &self.files[f];
            let defs = &file.tags.defs;
            let mut syms = groups.remove(&f).unwrap_or_default();
            syms.sort_by_key(|&j| (defs[j].line, j));
            out.push_str(&file.path);
            out.push_str(":\n");
            let mut shown: HashSet<usize> = HashSet::new();
            let mut last: Option<(usize, &str)> = None;
            for j in syms {
                let s = &defs[j];
                if last == Some((s.line, s.signature.as_str())) {
                    continue;
                }
                if let Some(p) = &s.parent {
                    if shown.insert(p.line) {
                        out.push_str(&format!("  {}: {}\n", p.line, p.signature));
                    }
                }
                let indent = if s.parent.is_some() { "    " } else { "  " };
                out.push_str(&format!("{indent}{}: {}\n", s.line, s.signature));
                shown.insert(s.line);
                last = Some((s.line, s.signature.as_str()));
            }
        }
        out
    }
}

fn pagerank(n: usize, edges: &[(usize, usize, f64)], out_w: &[f64], p: &[f64]) -> Vec<f64> {
    const D: f64 = 0.85;
    let mut r = p.to_vec();
    for _ in 0..100 {
        let dangling: f64 = (0..n).filter(|&i| out_w[i] <= 0.0).map(|i| r[i]).sum();
        let mut next = vec![0.0f64; n];
        for &(s, t, w) in edges {
            next[t] += D * r[s] * w / out_w[s];
        }
        for i in 0..n {
            next[i] += (D * dangling + (1.0 - D)) * p[i];
        }
        let diff: f64 = next.iter().zip(&r).map(|(a, b)| (a - b).abs()).sum();
        r = next;
        if diff < 1e-12 {
            break;
        }
    }
    r
}

/// The rendered map of a workspace state.
pub fn render_state(state: &WorkspaceState, focus: &str, max_tokens: usize) -> String {
    RepoMap::from_state(state).render(focus, max_tokens)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signatures_are_one_tidy_line() {
        assert_eq!(
            clean_sig(
                "pub fn f(
    a: u32, // the a
    b: u32,
) -> u32 "
            ),
            "pub fn f(a: u32, b: u32) -> u32"
        );
        assert_eq!(clean_sig("const URL: &str = \"http://x\";"), "const URL: &str = \"http://x\"");
        assert_eq!(clean_sig("X = (1,)"), "X = (1,)");
        assert!(clean_sig(&format!("fn {}()", "a".repeat(300))).ends_with("..."));
        assert_eq!(
            first_logical_line(
                "fn f(a,
 b);
next"
            ),
            "fn f(a,
 b);"
        );
        assert_eq!(clean_name("geo::Box<T>"), "Box");
        assert!(is_compound("parse_config") && is_compound("RepoMap") && !is_compound("Engine") && !is_compound("_x"));
        assert_eq!(Lang::of_path("web/app.min.js"), None);
        assert_eq!(Lang::of_path("Cargo.lock"), None);
        assert_eq!(Lang::of_path("ui/App.tsx"), Some(Lang::Tsx));
        assert_eq!(Lang::of_path("lib/cart.rb"), Some(Lang::Other));
        assert!(skip_path("vendor/x.go") && skip_path("web/dist/a.js") && !skip_path("src/distance.rs"));
    }
}
