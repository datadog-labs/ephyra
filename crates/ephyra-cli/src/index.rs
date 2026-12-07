// Unless explicitly stated otherwise all files in this repository are licensed under the MIT License.
// This product includes software developed at Datadog (https://www.datadoghq.com/) Copyright 2026-Present Datadog, Inc.

//! A static index of a workspace's `#[ephyra::test]` and
//! `#[ephyra::generator]` functions, read from source with `syn` (no
//! build): what each one is, where it lives, and which generator serves which
//! predicate.
//!
//! The walk starts at every library and integration-test target, follows
//! `mod name;` declarations (honoring `#[path]`) and inline modules, and
//! recognizes the attributes by path, also inside `cfg_attr`, resolving the
//! path as Rust does: through the module's `use` items (renames, groups,
//! `self`), `extern crate` aliases, `crate`, `self` and `super` paths,
//! re-exports, and globs of `ephyra` or of the crate's own modules. A bare
//! `#[generator]` that a glob of another crate may supply is reported as
//! undecided, not guessed. It does not evaluate `cfg` or expand macros,
//! and it resolves a generator's predicate by the last segment of its path
//! within the package: an ambiguous or unknown name is reported, never
//! guessed.

use std::{
    collections::{
        BTreeMap,
        BTreeSet,
    },
    fmt,
    fs,
    path::{
        Path,
        PathBuf,
    },
};

use {
    quote::ToTokens,
    syn::{
        Attribute,
        Expr,
        FnArg,
        GenericArgument,
        Item,
        ItemFn,
        Meta,
        Pat,
        PathArguments,
        ReturnType,
        Token,
        Type,
        TypeParamBound,
        UseTree,
        punctuated::Punctuated,
        visit::Visit,
    },
};

use crate::serve::{
    Member,
    Target,
};

/// Every annotated function found, and what could not be read.
#[derive(Debug, Default)]
pub struct Index {
    pub items: Vec<Entry>,
    pub warnings: Vec<String>,
}

/// One annotated function.
#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    pub name: String,
    pub kind: Kind,
    pub package: String,
    /// Where the package's tests run.
    pub manifest_dir: PathBuf,
    /// The target the function was reached from (`lib` or `test`).
    pub target: Target,
    pub file: PathBuf,
    pub line: usize,
    /// The module path within the target, without the crate.
    pub module: Vec<String>,
}

/// What an annotated function is.
#[derive(Clone, Debug, PartialEq)]
pub enum Kind {
    /// `#[ephyra::test]`: its parameters as `(name, type)`, its strategy
    /// (`gen`, or the tuple of per-parameter `#[ephyra(gen = ...)]`s and
    /// defaults) and `metrics` expressions if given, whether its body uses
    /// `assume!`, and whether it can discard at all (it returns
    /// `TestResult`, a `Result` of one, or a type the index cannot tell).
    Property {
        parameters: Vec<(String, String)>,
        strategy: Option<String>,
        metrics: Option<String>,
        assumes: bool,
        discards: bool,
    },
    /// `#[ephyra::generator]` on `fn(&T) -> bool`.
    Predicate { input: String },
    /// `#[ephyra::generator]` on a generator function: the value type
    /// when the return type shows it, the predicate it names, and `metrics`.
    Generator { output: Option<String>, predicate: Option<String>, metrics: Option<String> },
}

impl Entry {
    /// Whether `ephyra check` has a check test to run for it: every
    /// generator, and a property with a strategy that can discard (as
    /// `#[ephyra::test]` decides).
    pub fn checked(&self) -> bool {
        matches!(
            self.kind,
            Kind::Generator { .. } | Kind::Property { strategy: Some(_), discards: true, .. }
        )
    }

    /// The name of its check test, without the module path.
    pub fn check_test(&self) -> String {
        format!("__ephyra_check_{}", self.name)
    }
}

impl fmt::Display for Entry {
    /// `name (file:line)`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} ({}:{})", self.name, self.file.display(), self.line)
    }
}

/// How generators and predicates pair up.
#[derive(Debug, Default)]
pub struct Pairing<'a> {
    /// The predicate each generator names, when it resolves to exactly one.
    pub predicates: BTreeMap<usize, usize>,
    /// Predicates no generator names.
    pub unserved: Vec<&'a Entry>,
    /// Generators whose predicate names none, or several, predicates.
    pub unresolved: Vec<(&'a Entry, String)>,
}

impl Index {
    /// Index every library and integration-test target of `members`.
    pub(crate) fn of(members: &[Member]) -> Index {
        let mut index = Index::default();
        let mut seen = BTreeSet::new();
        for member in members {
            for target in &member.targets {
                if !matches!(target.kind.as_str(), "lib" | "rlib" | "test") {
                    continue;
                }
                let mut walk = Walk {
                    member,
                    target,
                    seen: &mut seen,
                    index: &mut index,
                    scopes: Scopes::default(),
                    functions: Vec::new(),
                };
                let children = target.src_path.parent().unwrap_or(Path::new(""));
                walk.file(&target.src_path, &[], children);
                walk.finish();
            }
        }
        index
    }

    /// Pair every generator with the predicate it names.
    pub fn pairing(&self) -> Pairing<'_> {
        let mut pairing = Pairing::default();
        let mut served = BTreeSet::new();
        for (at, entry) in self.items.iter().enumerate() {
            let Kind::Generator { predicate: Some(path), .. } = &entry.kind else { continue };
            let wanted = path.rsplit("::").next().unwrap_or(path).trim();
            let matches: Vec<usize> = self
                .items
                .iter()
                .enumerate()
                .filter(|(_, other)| {
                    matches!(other.kind, Kind::Predicate { .. })
                        && other.package == entry.package
                        && other.name == wanted
                })
                .map(|(at, _)| at)
                .collect();
            match matches[..] {
                [predicate] => {
                    pairing.predicates.insert(at, predicate);
                    served.insert(predicate);
                },
                [] => {
                    pairing.unresolved.push((
                        entry,
                        format!(
                            "names `{path}`, which is no #[ephyra::generator] predicate in {}",
                            entry.package
                        ),
                    ));
                },
                _ => {
                    pairing.unresolved.push((
                        entry,
                        format!(
                            "names `{path}`, which matches {} predicates in {}",
                            matches.len(),
                            entry.package
                        ),
                    ));
                },
            }
        }
        pairing.unserved = self
            .items
            .iter()
            .enumerate()
            .filter(|(at, entry)| {
                matches!(entry.kind, Kind::Predicate { .. }) && !served.contains(at)
            })
            .map(|(_, entry)| entry)
            .collect();
        pairing
    }
}

/// The walk of one target's module tree.
struct Walk<'a> {
    member: &'a Member,
    target: &'a Target,
    /// Files already walked, by any target: the first one keeps them.
    seen: &'a mut BTreeSet<PathBuf>,
    index: &'a mut Index,
    /// What each module of the target names, for resolving attribute paths.
    scopes: Scopes,
    /// The functions, in walk order, whose attributes are resolved once every
    /// module's names are known: a path through `super`, `crate` or a glob can
    /// name a module the walk has not reached yet.
    functions: Vec<(ItemFn, PathBuf, Vec<String>)>,
}

impl Walk<'_> {
    /// Walk `file`, the module at `module`, whose `mod name;` children live
    /// in `children`.
    fn file(&mut self, file: &Path, module: &[String], children: &Path) {
        if !self.seen.insert(file.to_path_buf()) {
            return;
        }
        let parsed = fs::read_to_string(file)
            .map_err(|e| e.to_string())
            .and_then(|source| syn::parse_file(&source).map_err(|e| e.to_string()));
        match parsed {
            Ok(parsed) => self.items(&parsed.items, file, module, children),
            Err(e) => self.index.warnings.push(format!("could not read {}: {e}", file.display())),
        }
    }

    fn items(&mut self, items: &[Item], file: &Path, module: &[String], children: &Path) {
        let scope = self.scopes.modules.entry(module.to_vec()).or_default();
        for item in items {
            match item {
                Item::Use(declaration) => {
                    let mut prefix = Vec::new();
                    if declaration.leading_colon.is_some() {
                        prefix.push(EXTERN.to_string());
                    }
                    collect_imports(&declaration.tree, &mut prefix, scope);
                },
                // `extern crate a as b;` names the crate `b` in this module and,
                // at the crate root, everywhere.
                Item::ExternCrate(declaration) if declaration.ident != "self" => {
                    let name = declaration.ident.to_string();
                    let alias =
                        declaration.rename.as_ref().map_or(name.clone(), |(_, a)| a.to_string());
                    scope.imports.insert(alias.clone(), vec![EXTERN.to_string(), name.clone()]);
                    if module.is_empty() {
                        self.scopes.externs.insert(alias, name);
                    }
                },
                _ => {},
            }
        }
        for item in items {
            match item {
                Item::Fn(function) => {
                    self.functions.push((function.clone(), file.to_path_buf(), module.to_vec()));
                },
                Item::Mod(declaration) => {
                    let name = declaration.ident.to_string();
                    let mut inner = module.to_vec();
                    inner.push(name.clone());
                    let path = path_attribute(&declaration.attrs);
                    if let Some((_, items)) = &declaration.content {
                        let children = match &path {
                            Some(path) => children.join(path),
                            None => children.join(&name),
                        };
                        self.items(items, file, &inner, &children);
                    } else {
                        let base = file.parent().unwrap_or(Path::new(""));
                        let found = match &path {
                            Some(path) => Some(base.join(path)),
                            None => {
                                [
                                    children.join(format!("{name}.rs")),
                                    children.join(&name).join("mod.rs"),
                                ]
                                .into_iter()
                                .find(|candidate| candidate.exists())
                            },
                        };
                        match found {
                            Some(found) => {
                                // `a.rs` keeps its children in `a/`; `a/mod.rs`
                                // and `#[path]` files in their own directory.
                                let next = if path.is_none()
                                    && found.file_name() != Some("mod.rs".as_ref())
                                {
                                    children.join(&name)
                                } else {
                                    found.parent().unwrap_or(Path::new("")).to_path_buf()
                                };
                                self.file(&found, &inner, &next);
                            },
                            None => {
                                self.index
                                    .warnings
                                    .push(format!("{}: no file for `mod {name};`", file.display()));
                            },
                        }
                    }
                },
                _ => {},
            }
        }
    }

    /// Index the functions the walk found, now that every module's names are
    /// known.
    fn finish(&mut self) {
        for (function, file, module) in std::mem::take(&mut self.functions) {
            self.function(&function, &file, &module);
        }
    }

    fn function(&mut self, function: &ItemFn, file: &Path, module: &[String]) {
        let line = function.sig.ident.span().start().line;
        let found = ephyra_attribute(&function.attrs, &self.scopes, module);
        let Some((which, args)) = found else {
            if let Some(name) = self.scopes.maybe_ephyra(&function.attrs, module) {
                self.index.warnings.push(format!(
                    "{}:{line}: cannot tell whether #[{name}] on `{}` is ephyra's (it comes from a \
                     glob import of another crate); write #[ephyra::{name}] to have it checked",
                    file.display(),
                    function.sig.ident
                ));
            }
            return;
        };
        let kind = match which {
            Which::Test => property(function, &args),
            Which::Generator => generator(function, &args),
        };
        if matches!(kind, Kind::Predicate { .. }) && always_true(function) {
            self.index.warnings.push(format!(
                "{}:{line}: predicate `{}` always returns true; a generator whose every value is \
                 valid needs no predicate: put a bare #[ephyra::generator] on the generator",
                file.display(),
                function.sig.ident
            ));
        }
        self.index.items.push(Entry {
            name: function.sig.ident.to_string(),
            kind,
            package: self.member.name.clone(),
            manifest_dir: self.member.manifest_dir.clone(),
            target: self.target.clone(),
            file: file.to_path_buf(),
            line,
            module: module.to_vec(),
        });
    }
}

#[derive(Clone, Copy)]
enum Which {
    Test,
    Generator,
}

/// The first segment of a path that starts at the crate root of a
/// dependency (`::ephyra`, or what `extern crate` names).
const EXTERN: &str = "::";

/// What a module names: its `use` and `extern crate` items, each with the
/// path it stands for (`use ephyra::generator as g;` maps `g` to
/// `ephyra::generator`), and the paths of its glob imports.
#[derive(Default)]
struct Scope {
    imports: BTreeMap<String, Vec<String>>,
    globs: Vec<Vec<String>>,
}

/// The scopes of one target's modules, by module path, and the crates
/// `extern crate` names at its root.
#[derive(Default)]
struct Scopes {
    modules: BTreeMap<Vec<String>, Scope>,
    externs: BTreeMap<String, String>,
}

/// The attributes `ephyra::*` brings in.
const EXPORTED: [&str; 2] = ["test", "generator"];

/// The paths, within the walk's resolution, that name ephyra's attributes.
fn which(path: &[String]) -> Option<Which> {
    match path.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        [EXTERN, "ephyra" | "ephyra_macros", "test"] => Some(Which::Test),
        [EXTERN, "ephyra" | "ephyra_macros", "generator"] => Some(Which::Generator),
        _ => None,
    }
}

impl Scopes {
    /// The path `path`, written in `module`, stands for: a dependency's path
    /// starting with [`EXTERN`], a local one starting with `crate`, or `None`
    /// when a glob of another crate may supply its first name.
    fn resolve(&self, path: &[String], module: &[String], depth: usize) -> Option<Vec<String>> {
        if depth > 32 || path.is_empty() {
            return Some(path.to_vec());
        }
        let (mut at, mut rest) = match path[0].as_str() {
            EXTERN => {
                let name = path.get(1)?;
                let name = self.externs.get(name).unwrap_or(name);
                let mut out = vec![EXTERN.to_string(), name.clone()];
                out.extend(path.iter().skip(2).cloned());
                return Some(out);
            },
            "crate" => (Vec::new(), &path[1..]),
            "self" => (module.to_vec(), &path[1..]),
            "super" => {
                let ups = path.iter().take_while(|s| *s == "super").count();
                (module[..module.len().saturating_sub(ups)].to_vec(), &path[ups..])
            },
            _ => return self.lookup(path, module, true, depth),
        };
        // a relative path walks down local modules, then into what one names
        while let Some(first) = rest.first() {
            let mut child = at.clone();
            child.push(first.clone());
            if self.modules.contains_key(&child) && !self.names(&at, first) {
                at = child;
                rest = &rest[1..];
            } else {
                return self.lookup(rest, &at, false, depth);
            }
        }
        Some([vec!["crate".to_string()], at].concat())
    }

    /// Whether `module` imports `name` explicitly.
    fn names(&self, module: &[String], name: &str) -> bool {
        self.modules.get(module).is_some_and(|scope| scope.imports.contains_key(name))
    }

    /// Resolve `path` from inside `module`: its first name is an import of
    /// the module, a child module, a name a glob brings in, or (`external`,
    /// for a path written without `crate`, `self` or `super`) a dependency.
    fn lookup(
        &self,
        path: &[String],
        module: &[String],
        external: bool,
        depth: usize,
    ) -> Option<Vec<String>> {
        if depth > 32 {
            return Some([vec!["crate".to_string()], module.to_vec(), path.to_vec()].concat());
        }
        let first = &path[0];
        let scope = self.modules.get(module);
        if let Some(target) = scope.and_then(|scope| scope.imports.get(first)) {
            // an import's path is written in the importing module
            let from = [target.clone(), path[1..].to_vec()].concat();
            return self.resolve(&from, module, depth + 1);
        }
        let mut child = module.to_vec();
        child.push(first.clone());
        if self.modules.contains_key(&child) {
            return self.resolve(
                &[vec!["self".to_string()], path.to_vec()].concat(),
                module,
                depth + 1,
            );
        }
        let mut unknown = false;
        for glob in scope.map(|scope| &scope.globs[..]).unwrap_or_default() {
            match self.resolve(glob, module, depth + 1) {
                Some(from) if from.first().map(String::as_str) == Some(EXTERN) => {
                    if from.len() == 2
                        && matches!(from[1].as_str(), "ephyra" | "ephyra_macros")
                        && EXPORTED.contains(&first.as_str())
                    {
                        return Some([from, path.to_vec()].concat());
                    }
                    // another crate's glob may or may not bring in a bare name like
                    // `generator`; that it supplies a path's first segment (a
                    // module, a crate alias) is not assumed
                    unknown |= path.len() == 1
                        && from
                            .get(1)
                            .is_none_or(|c| !matches!(c.as_str(), "ephyra" | "ephyra_macros"));
                },
                Some(from) if from.first().map(String::as_str) == Some("crate") => {
                    let local = &from[1..];
                    if self.modules.contains_key(local) && self.provides(local, first, depth + 1) {
                        return self.lookup(path, local, false, depth + 1);
                    }
                },
                Some(_) => {},
                None => unknown |= path.len() == 1,
            }
        }
        if unknown {
            return None;
        }
        if external {
            let name = self.externs.get(first).unwrap_or(first);
            return Some([vec![EXTERN.to_string(), name.clone()], path[1..].to_vec()].concat());
        }
        Some([vec!["crate".to_string()], module.to_vec(), path.to_vec()].concat())
    }

    /// Whether a glob of local module `module` brings in `name`: one of its
    /// imports or child modules, or something one of its own globs brings in.
    fn provides(&self, module: &[String], name: &str, depth: usize) -> bool {
        let mut child = module.to_vec();
        child.push(name.to_string());
        self.names(module, name)
            || self.modules.contains_key(&child)
            || self
                .lookup(&[name.to_string()], module, false, depth + 1)
                .is_some_and(|path| path.first().map(String::as_str) == Some(EXTERN))
    }

    /// The name of an attribute that may be ephyra's but cannot be told
    /// apart: a bare `generator`, or a `test` with arguments, that a glob of
    /// another crate may bring in.
    fn maybe_ephyra(&self, attrs: &[Attribute], module: &[String]) -> Option<String> {
        attrs.iter().find_map(|attribute| {
            let path = segments(attribute.path());
            let suspicious = match path.iter().map(String::as_str).collect::<Vec<_>>()[..] {
                ["generator"] => true,
                ["test"] => !matches!(attribute.meta, Meta::Path(_)),
                _ => false,
            };
            (suspicious && self.resolve(&path, module, 0).is_none()).then(|| path[0].clone())
        })
    }
}

/// The segments of `path`, with [`EXTERN`] first for a leading `::`.
fn segments(path: &syn::Path) -> Vec<String> {
    let mut out = Vec::new();
    if path.leading_colon.is_some() {
        out.push(EXTERN.to_string());
    }
    out.extend(path.segments.iter().map(|segment| segment.ident.to_string()));
    out
}

/// Add the names `tree` imports under `prefix` to `scope`.
fn collect_imports(tree: &UseTree, prefix: &mut Vec<String>, scope: &mut Scope) {
    let mut add = |name: &syn::Ident, alias: &syn::Ident, prefix: &[String]| {
        let mut path = prefix.to_vec();
        if name != "self" {
            path.push(name.to_string());
        }
        if path.iter().any(|s| s != EXTERN) && alias != "_" {
            let alias =
                if alias == "self" { path.last().unwrap().clone() } else { alias.to_string() };
            scope.imports.insert(alias, path);
        }
    };
    match tree {
        UseTree::Path(step) => {
            prefix.push(step.ident.to_string());
            collect_imports(&step.tree, prefix, scope);
            prefix.pop();
        },
        UseTree::Name(name) => add(&name.ident, &name.ident, prefix),
        UseTree::Rename(rename) => add(&rename.ident, &rename.rename, prefix),
        UseTree::Group(group) => {
            for tree in &group.items {
                collect_imports(tree, prefix, scope);
            }
        },
        UseTree::Glob(_) => scope.globs.push(prefix.clone()),
    }
}

/// The first `ephyra::test` or `ephyra::generator` attribute, also
/// inside `cfg_attr(condition, ...)`, under whatever name the module's
/// imports give it, with its arguments.
fn ephyra_attribute(
    attrs: &[Attribute],
    scopes: &Scopes,
    module: &[String],
) -> Option<(Which, Vec<Meta>)> {
    attrs.iter().find_map(|attribute| {
        if attribute.path().is_ident("cfg_attr") {
            let nested =
                attribute.parse_args_with(Punctuated::<Meta, Token![,]>::parse_terminated).ok()?;
            nested.iter().skip(1).find_map(|meta| recognize(meta, scopes, module))
        } else {
            recognize(&attribute.meta, scopes, module)
        }
    })
}

fn recognize(meta: &Meta, scopes: &Scopes, module: &[String]) -> Option<(Which, Vec<Meta>)> {
    let path = scopes.resolve(&segments(meta.path()), module, 0)?;
    let which = which(&path)?;
    let args = match meta {
        Meta::List(list) => {
            list.parse_args_with(Punctuated::<Meta, Token![,]>::parse_terminated)
                .map(|args| args.into_iter().collect())
                .unwrap_or_default()
        },
        _ => Vec::new(),
    };
    Some((which, args))
}

/// The value of `key = value` among `args`, as source text.
fn value_of(args: &[Meta], key: &str) -> Option<String> {
    args.iter().find_map(|meta| {
        match meta {
            Meta::NameValue(pair) if pair.path.is_ident(key) => Some(tidy(&pair.value)),
            _ => None,
        }
    })
}

fn property(function: &ItemFn, args: &[Meta]) -> Kind {
    let mut parameters = Vec::new();
    // Each parameter's `#[ephyra(gen = ...)]`, or its default.
    let mut generators: Vec<Result<String, String>> = Vec::new();
    for input in &function.sig.inputs {
        let FnArg::Typed(typed) = input else { continue };
        let Pat::Ident(binding) = &*typed.pat else { continue };
        let ty = tidy(&typed.ty);
        let own = typed.attrs.iter().filter(|a| a.path().is_ident("ephyra")).find_map(|a| {
            let pair: syn::MetaNameValue = a.parse_args().ok()?;
            pair.path.is_ident("gen").then(|| tidy(&pair.value))
        });
        generators.push(own.ok_or_else(|| format!("any::<{ty}>()")));
        parameters.push((binding.ident.to_string(), ty));
    }
    let per_parameter = generators.iter().any(Result::is_ok).then(|| {
        let generators: Vec<String> =
            generators.into_iter().map(|g| g.unwrap_or_else(|d| d)).collect();
        match &generators[..] {
            [only] => only.clone(),
            _ => format!("({})", generators.join(", ")),
        }
    });
    let mut assumes = Assumes(false);
    assumes.visit_block(&function.block);
    Kind::Property {
        parameters,
        strategy: value_of(args, "gen").or(per_parameter),
        metrics: value_of(args, "metrics"),
        assumes: assumes.0,
        discards: can_discard(&function.sig.output),
    }
}

/// Whether a property returning `output` can discard an input, as
/// `#[ephyra::test]` decides: not when it returns `()`, `bool`, a `Result`
/// of these, or a `Result` without type arguments.
fn can_discard(output: &ReturnType) -> bool {
    let ReturnType::Type(_, ty) = output else { return false };
    type_can_discard(ty)
}

fn type_can_discard(ty: &Type) -> bool {
    match ty {
        Type::Tuple(tuple) => !tuple.elems.is_empty(),
        Type::Path(path) if path.qself.is_none() => {
            let Some(last) = path.path.segments.last() else { return true };
            if last.ident != "Result" {
                return last.ident != "bool";
            }
            let PathArguments::AngleBracketed(arguments) = &last.arguments else { return false };
            let ok = arguments.args.iter().find_map(|argument| {
                match argument {
                    GenericArgument::Type(ty) => Some(ty),
                    _ => None,
                }
            });
            ok.is_some_and(type_can_discard)
        },
        _ => true,
    }
}

/// Whether a function's body is just `true`.
fn always_true(function: &ItemFn) -> bool {
    matches!(
        &function.block.stmts[..],
        [syn::Stmt::Expr(Expr::Lit(syn::ExprLit { lit: syn::Lit::Bool(b), .. }), None)] if b.value
    )
}

fn generator(function: &ItemFn, args: &[Meta]) -> Kind {
    let returns_bool = matches!(&function.sig.output, ReturnType::Type(_, ty)
        if matches!(&**ty, Type::Path(p) if p.path.is_ident("bool")));
    if returns_bool {
        let input = function.sig.inputs.first().and_then(|input| {
            match input {
                FnArg::Typed(typed) => {
                    Some(match &*typed.ty {
                        Type::Reference(reference) => tidy(&reference.elem),
                        other => tidy(other),
                    })
                },
                FnArg::Receiver(_) => None,
            }
        });
        return Kind::Predicate { input: input.unwrap_or_default() };
    }
    let predicate = args.iter().find_map(|meta| {
        match meta {
            Meta::Path(path) => Some(tidy(path)),
            _ => None,
        }
    });
    let output = match &function.sig.output {
        ReturnType::Type(_, ty) => generated_type(ty),
        ReturnType::Default => None,
    };
    Kind::Generator { output, predicate, metrics: value_of(args, "metrics") }
}

/// `T` in `impl Gen<Value = T>` or `BoxGen<T>`.
fn generated_type(ty: &Type) -> Option<String> {
    match ty {
        Type::ImplTrait(bounds) => {
            bounds.bounds.iter().find_map(|bound| {
                let TypeParamBound::Trait(bound) = bound else { return None };
                let last = bound.path.segments.last()?;
                if last.ident != "Gen" {
                    return None;
                }
                let PathArguments::AngleBracketed(args) = &last.arguments else { return None };
                args.args.iter().find_map(|arg| {
                    match arg {
                        GenericArgument::AssocType(assoc) if assoc.ident == "Value" => {
                            Some(tidy(&assoc.ty))
                        },
                        _ => None,
                    }
                })
            })
        },
        Type::Path(path) => {
            let last = path.path.segments.last()?;
            if last.ident != "BoxGen" {
                return None;
            }
            let PathArguments::AngleBracketed(args) = &last.arguments else { return None };
            match args.args.first()? {
                GenericArgument::Type(ty) => Some(tidy(ty)),
                _ => None,
            }
        },
        _ => None,
    }
}

/// Whether a body invokes `assume!`.
struct Assumes(bool);

impl<'ast> Visit<'ast> for Assumes {
    fn visit_macro(&mut self, mac: &'ast syn::Macro) {
        if mac.path.segments.last().is_some_and(|segment| segment.ident == "assume") {
            self.0 = true;
        }
    }
}

/// The `#[path = "..."]` of a module declaration.
fn path_attribute(attrs: &[Attribute]) -> Option<String> {
    attrs.iter().find_map(|attribute| {
        let Meta::NameValue(pair) = &attribute.meta else { return None };
        if !pair.path.is_ident("path") {
            return None;
        }
        match &pair.value {
            Expr::Lit(syn::ExprLit { lit: syn::Lit::Str(path), .. }) => Some(path.value()),
            _ => None,
        }
    })
}

/// Tokens as compact source text: `Vec<u8>`, not `Vec < u8 >`.
fn tidy(tokens: &impl ToTokens) -> String {
    let text = tokens.to_token_stream().to_string();
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == ' ' {
            let previous = out.chars().last();
            let next = chars.peek().copied();
            let tight_after = matches!(previous, Some('<' | '&' | '(' | '[' | ':' | '!'));
            let tight_before = matches!(next, Some('<' | '>' | ',' | ')' | ']' | ':' | '(' | '!'));
            if tight_after || tight_before {
                continue;
            }
        }
        out.push(c);
    }
    out
}

impl Kind {
    /// A one-line description for listings.
    pub fn describe(&self) -> String {
        match self {
            Kind::Property { parameters, strategy, discards, .. } => {
                let types: Vec<&str> = parameters.iter().map(|(_, ty)| ty.as_str()).collect();
                let types = types.join(", ");
                match strategy {
                    Some(strategy) if *discards => {
                        format!("property over ({types}) with strategy `{strategy}`")
                    },
                    Some(strategy) => {
                        format!(
                            "property over ({types}) with strategy `{strategy}` (never discards, so not checked)"
                        )
                    },
                    None => format!("property over ({types})"),
                }
            },
            Kind::Predicate { input } => format!("predicate over {input}"),
            Kind::Generator { output, predicate, .. } => {
                let output = output.as_deref().unwrap_or("?");
                match predicate {
                    Some(predicate) => format!("generator of {output} for `{predicate}`"),
                    None => format!("generator of {output}"),
                }
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(root: &Path, file: &str, source: &str) {
        let path = root.join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, source).unwrap();
    }

    fn target(root: &Path, kind: &str, name: &str, file: &str) -> Target {
        Target { kind: kind.into(), name: name.into(), src_path: root.join(file) }
    }

    fn fixture() -> (tempfile::TempDir, Index) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write(
            root,
            "src/lib.rs",
            "mod a;\n#[path = \"other/b_file.rs\"]\nmod b;\nmod inline { mod c; }\nmod broken;\n\n\
             #[ephyra::generator]\nfn sorted(v: &[u8]) -> bool { v.is_sorted() }\n",
        );
        write(
            root,
            "src/a.rs",
            "mod nested;\n#[ephyra::generator(crate::sorted, metrics = m)]\n\
             fn sorted_bytes() -> impl ephyra::Gen<Value = Vec<u8>> { todo!() }\n",
        );
        write(
            root,
            "src/a/nested.rs",
            "#[cfg_attr(feature = \"derive\", ephyra::generator)]\nfn positive(v: &u8) -> bool { *v > 0 }\n",
        );
        write(
            root,
            "src/other/b_file.rs",
            "#[ephyra::generator(missing)]\nfn orphan() -> gens::BoxGen<u8> { todo!() }\n",
        );
        write(
            root,
            "src/inline/c.rs",
            "#[ephyra::test(tests = 5, gen = pairs(), metrics = gap)]\n\
             fn prop(lo: u8, hi: u8) -> TestResult { ephyra::assume!(lo < hi); TestResult::Pass }\n",
        );
        write(root, "src/broken.rs", "fn (\n");
        write(
            root,
            "tests/t.rs",
            "mod common;\n#[ephyra::test]\nfn plain(v: Vec<u8>) -> bool { v.len() < 1000 }\n\
             #[ephyra::test(gen = words())]\nfn never_discards(w: String) -> bool { w.len() < 99 }\n\
             #[ephyra::test]\nfn per_parameter(n: u16, #[ephyra(gen = words())] s: String) -> TestResult { todo!() }\n\
             #[ephyra::generator]\nfn anything(_value: &u8) -> bool {\n    true\n}\n",
        );
        write(root, "tests/t2.rs", "mod common;\n");
        write(
            root,
            "tests/common/mod.rs",
            "#[ephyra::generator]\nfn shared(v: &u8) -> bool { true }\n",
        );
        let member = Member {
            name: "demo".into(),
            manifest_dir: root.to_path_buf(),
            targets: vec![
                target(root, "lib", "demo", "src/lib.rs"),
                target(root, "test", "t", "tests/t.rs"),
                target(root, "test", "t2", "tests/t2.rs"),
                target(root, "bin", "demo", "src/main.rs"),
            ],
            ..Member::default()
        };
        let index = Index::of(&[member]);
        (dir, index)
    }

    fn entry<'a>(index: &'a Index, name: &str) -> &'a Entry {
        let found: Vec<&Entry> = index.items.iter().filter(|entry| entry.name == name).collect();
        assert_eq!(found.len(), 1, "{name}: {:?}", index.items);
        found[0]
    }

    #[test]
    fn the_walk_follows_modules_path_attributes_and_inline_modules() {
        let (_dir, index) = fixture();
        assert_eq!(entry(&index, "sorted").module, Vec::<String>::new());
        assert_eq!(entry(&index, "sorted").line, 8);
        assert_eq!(entry(&index, "sorted_bytes").module, ["a"]);
        assert_eq!(entry(&index, "positive").module, ["a", "nested"]);
        assert_eq!(entry(&index, "orphan").module, ["b"]);
        assert_eq!(entry(&index, "prop").module, ["inline", "c"]);
        assert!(entry(&index, "prop").file.ends_with("src/inline/c.rs"));
        assert_eq!(entry(&index, "plain").target.name, "t");
        // A module two test targets share is indexed once, for the first.
        assert_eq!(entry(&index, "shared").target.name, "t");
        assert_eq!(entry(&index, "shared").module, ["common"]);
        assert_eq!(index.warnings.len(), 3, "{:?}", index.warnings);
        assert!(index.warnings.iter().any(|w| w.contains("broken.rs")));
        assert!(
            index.warnings.iter().any(|w| w.contains("predicate `anything` always returns true")),
            "{:?}",
            index.warnings
        );
    }

    #[test]
    fn a_result_discards_when_its_ok_value_can() {
        let discards = |output: &str| {
            can_discard(&syn::parse_str::<ReturnType>(&format!("-> {output}")).unwrap())
        };
        for output in ["Result<TestResult, String>", "io::Result<Result<TestResult, String>>"] {
            assert!(discards(output), "{output}");
        }
        for output in
            ["Result<(), TestResult>", "Result<Result<bool, String>, String>", "fmt::Result"]
        {
            assert!(!discards(output), "{output}");
        }
    }

    #[test]
    fn functions_are_classified_from_their_signatures_and_arguments() {
        let (_dir, index) = fixture();
        assert_eq!(entry(&index, "sorted").kind, Kind::Predicate { input: "[u8]".into() });
        assert_eq!(entry(&index, "positive").kind, Kind::Predicate { input: "u8".into() });
        assert_eq!(
            entry(&index, "sorted_bytes").kind,
            Kind::Generator {
                output: Some("Vec<u8>".into()),
                predicate: Some("crate::sorted".into()),
                metrics: Some("m".into()),
            }
        );
        assert_eq!(
            entry(&index, "orphan").kind,
            Kind::Generator {
                output: Some("u8".into()),
                predicate: Some("missing".into()),
                metrics: None
            }
        );
        assert_eq!(
            entry(&index, "prop").kind,
            Kind::Property {
                parameters: vec![("lo".into(), "u8".into()), ("hi".into(), "u8".into())],
                strategy: Some("pairs()".into()),
                metrics: Some("gap".into()),
                assumes: true,
                discards: true,
            }
        );
        let checked: Vec<&str> =
            index.items.iter().filter(|e| e.checked()).map(|e| e.name.as_str()).collect();
        // `never_discards` has a strategy but returns `bool`: nothing to check.
        let Kind::Property { strategy, discards, .. } = &entry(&index, "never_discards").kind
        else {
            panic!()
        };
        assert_eq!((strategy.as_deref(), *discards), (Some("words()"), false));
        let Kind::Property { strategy, .. } = &entry(&index, "per_parameter").kind else {
            panic!()
        };
        assert_eq!(strategy.as_deref(), Some("(any::<u16>(), words())"));
        assert_eq!(checked.len(), 4, "{checked:?}");
        for name in ["sorted_bytes", "orphan", "prop", "per_parameter"] {
            assert!(checked.contains(&name), "{checked:?}");
        }
    }

    #[test]
    fn generators_pair_with_the_predicates_they_name() {
        let (_dir, index) = fixture();
        let pairing = index.pairing();
        let name = |at: &usize| index.items[*at].name.as_str();
        let paired: Vec<(&str, &str)> = pairing
            .predicates
            .iter()
            .map(|(generator, predicate)| (name(generator), name(predicate)))
            .collect();
        assert_eq!(paired, [("sorted_bytes", "sorted")]);
        let mut unserved: Vec<&str> = pairing.unserved.iter().map(|e| e.name.as_str()).collect();
        unserved.sort();
        assert_eq!(unserved, ["anything", "positive", "shared"]);
        assert_eq!(pairing.unresolved.len(), 1);
        assert_eq!(pairing.unresolved[0].0.name, "orphan");
        assert!(pairing.unresolved[0].1.contains("`missing`"));
    }

    #[test]
    fn attributes_are_recognized_under_the_names_a_use_gives_them() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write(
            root,
            "tests/t.rs",
            "use ephyra::{gens, Gen, generator};\n\
             use ephyra::test as property;\n\
             use ::ephyra as e;\n\
             #[generator]\nfn positive(v: &u8) -> bool { *v > 0 }\n\
             #[generator(positive)]\nfn positive_bytes() -> impl Gen<Value = u8> { gens::int(1u8..=255) }\n\
             #[property]\nfn renamed(v: u8) -> bool { v < 255 }\n\
             #[cfg_attr(all(), e::generator)]\nfn through_the_crate(v: &u16) -> bool { *v > 0 }\n\
             mod inner {\n\
                 #[generator]\n    fn not_imported_here(v: &u8) -> bool { *v > 0 }\n\
                 #[test]\n    fn plain() {}\n\
             }\n\
             mod other {\n\
                 use crate::helpers::generator;\n\
                 #[generator]\n    fn someone_elses(v: &u8) -> bool { *v > 0 }\n\
             }\n",
        );
        let member = Member {
            name: "demo".into(),
            manifest_dir: root.to_path_buf(),
            targets: vec![target(root, "test", "t", "tests/t.rs")],
            ..Member::default()
        };
        let index = Index::of(&[member]);
        let mut names: Vec<&str> = index.items.iter().map(|e| e.name.as_str()).collect();
        names.sort();
        assert_eq!(names, ["positive", "positive_bytes", "renamed", "through_the_crate"]);
        assert!(matches!(entry(&index, "renamed").kind, Kind::Property { .. }));
        let pairing = index.pairing();
        let paired: Vec<(&str, &str)> = pairing
            .predicates
            .iter()
            .map(|(g, p)| (index.items[*g].name.as_str(), index.items[*p].name.as_str()))
            .collect();
        assert_eq!(paired, [("positive_bytes", "positive")]);
    }


    /// Index `source` as an integration test of a package named `demo`.
    fn index_of(source: &str) -> (tempfile::TempDir, Index) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write(root, "tests/t.rs", source);
        let member = Member {
            name: "demo".into(),
            manifest_dir: root.to_path_buf(),
            targets: vec![target(root, "test", "t", "tests/t.rs")],
            ..Member::default()
        };
        let index = Index::of(&[member]);
        (dir, index)
    }

    fn names(index: &Index) -> Vec<&str> {
        let mut names: Vec<&str> = index.items.iter().map(|e| e.name.as_str()).collect();
        names.sort();
        names
    }

    #[test]
    fn extern_crate_names_ephyra_everywhere_from_the_root() {
        let (_dir, index) = index_of(
            "extern crate ephyra as ex;\n\
             #[ex::generator]\nfn at_root(v: &u8) -> bool { *v > 0 }\n\
             mod inner {\n\
                 #[::ex::test]\n    fn below(v: u8) -> bool { v < 255 }\n\
             }\n",
        );
        assert_eq!(names(&index), ["at_root", "below"]);
    }

    #[test]
    fn paths_through_crate_self_and_super_resolve() {
        let (_dir, index) = index_of(
            "use ephyra as e;\n\
             pub mod reexports { pub use ::ephyra::generator as g; }\n\
             mod a {\n\
                 use super::e::generator;\n\
                 #[generator]\n    fn via_super(v: &u8) -> bool { *v > 0 }\n\
                 #[crate::reexports::g]\n    fn via_crate(v: &u8) -> bool { *v > 0 }\n\
                 use ephyra::test as t;\n\
                 #[self::t]\n    fn via_self(v: u8) -> bool { v < 255 }\n\
             }\n",
        );
        assert_eq!(names(&index), ["via_crate", "via_self", "via_super"]);
    }

    #[test]
    fn globs_bring_in_the_attributes_or_a_warning() {
        let (_dir, index) = index_of(
            "use ephyra::*;\n\
             #[generator]\nfn from_ephyra(v: &u8) -> bool { *v > 0 }\n\
             mod a {\n\
                 use super::*;\n\
                 #[generator]\n    fn from_the_parent(v: &u8) -> bool { *v > 0 }\n\
             }\n\
             mod b {\n\
                 use other::*;\n\
                 #[generator]\n    fn unknown(v: &u8) -> bool { *v > 0 }\n\
             }\n",
        );
        assert_eq!(names(&index), ["from_ephyra", "from_the_parent"]);
        assert!(index.warnings.iter().any(|w| w.contains("`unknown`")), "{:?}", index.warnings);
    }

    /// One module of a drawn crate: its parent, the lines it holds, and how
    /// `ephyra` and the globs stand in it.
    #[derive(Default)]
    struct Drawn {
        parent: Option<usize>,
        lines: Vec<String>,
        /// `use other as ephyra;`: here `ephyra` is another crate.
        shadowed: bool,
        /// A glob brings in another crate as `ephyra`: a bare `ephyra` here does
        /// not compile.
        ambiguous: bool,
        /// The module's one glob import, if any: `ephyra`, `other` or `super`.
        glob: Option<&'static str>,
        /// Whether the module imports the name `generator` explicitly.
        names_generator: bool,
    }

    /// A drawn function: its name, the attribute ephyra should see on it
    /// (`test`, `generator`, or none), and whether `check` must warn that it
    /// cannot tell.
    struct Expected {
        name: String,
        which: Option<&'static str>,
        warned: bool,
    }

    /// Draw a crate of inline modules whose functions spell their attributes
    /// every way Rust allows, and decoys that are not ephyra's: the source,
    /// and what each function is.
    fn draw_crate(g: &mut ephyra::Source) -> (String, Vec<Expected>) {
        let n = g.int(1usize..=5);
        let mut modules: Vec<Drawn> = (0..n)
            .map(|i| Drawn { parent: (i > 0).then(|| g.int(0..i)), ..Drawn::default() })
            .collect();
        // what each module names is fixed before its functions are drawn, so
        // that no later `use` changes what an earlier function's attribute is
        for m in &mut modules {
            if g.int(0u8..5) == 0 {
                m.shadowed = true;
                m.lines.push("use other as ephyra;".into());
            }
            let globs: &[&'static str] = if m.parent.is_some() {
                &["ephyra", "other", "super"]
            } else {
                &["ephyra", "other"]
            };
            if g.bool() {
                let glob = globs[g.int(0..globs.len())];
                m.glob = Some(glob);
                let line = match glob {
                    "ephyra" if m.shadowed => "use ::ephyra::*;",
                    "ephyra" => "use ephyra::*;",
                    "other" => "use other::*;",
                    _ => "use super::*;",
                };
                m.lines.push(line.into());
            }
            if m.glob != Some("other") && g.int(0u8..4) == 0 {
                m.names_generator = true;
                m.lines.push("use other::generator;".into());
            }
        }
        // `use super::*` brings in the parent's `use other as ephyra;` too, which
        // makes a bare `ephyra` there ambiguous (rustc rejects it): such modules
        // spell the crate `::ephyra`
        for i in 1..n {
            let p = modules[i].parent.unwrap();
            if modules[i].glob == Some("super") && (modules[p].shadowed || modules[p].ambiguous) {
                modules[i].ambiguous = true;
            }
        }
        let depth = |modules: &[Drawn], mut m: usize| {
            let mut d = 0;
            while let Some(p) = modules[m].parent {
                m = p;
                d += 1;
            }
            d
        };
        // how a module names ephyra in a `use` it holds
        let krate = |m: &Drawn| if m.shadowed || m.ambiguous { "::ephyra" } else { "ephyra" };
        let (mut reexports, mut root_externs, mut expected) = (Vec::new(), Vec::new(), Vec::new());
        let mut fresh = 0usize;
        let mut fns: Vec<Vec<String>> = (0..n).map(|_| Vec::new()).collect();
        for m in 0..n {
            for _ in 0..g.int(1usize..=4) {
                fresh += 1;
                let name = format!("f{fresh}");
                let alias = format!("a{fresh}");
                let attr = ["test", "generator"][g.int(0usize..2)];
                let (mut which, mut warned) = (Some(attr), false);
                let route = g.int(0u8..14);
                let spelled = match route {
                    0 if modules[m].ambiguous => format!("::ephyra::{attr}"),
                    0 => {
                        if modules[m].shadowed {
                            which = None;
                        }
                        format!("ephyra::{attr}")
                    },
                    1 => format!("::ephyra::{attr}"),
                    2 => {
                        let line = format!("use {}::{attr} as {alias};", krate(&modules[m]));
                        modules[m].lines.push(line);
                        alias
                    },
                    3 => {
                        let k = krate(&modules[m]);
                        let line = match g.int(0u8..3) {
                            0 => format!("use {k} as {alias};"),
                            1 => format!("use ::ephyra as {alias};"),
                            _ => format!("use {k}::{{self as {alias}}};"),
                        };
                        modules[m].lines.push(line);
                        format!("{alias}::{attr}")
                    },
                    4 => {
                        root_externs.push(format!("extern crate ephyra as {alias};"));
                        if g.bool() {
                            format!("{alias}::{attr}")
                        } else {
                            format!("::{alias}::{attr}")
                        }
                    },
                    5 | 6 if depth(&modules, m) > 0 => {
                        let ups = g.int(1..=depth(&modules, m));
                        let mut p = m;
                        for _ in 0..ups {
                            p = modules[p].parent.unwrap();
                        }
                        let line = format!("use {}::{attr} as {alias};", krate(&modules[p]));
                        modules[p].lines.push(line);
                        let path = format!("{}{alias}", "super::".repeat(ups));
                        if route == 5 {
                            modules[m].lines.push(format!("use {path};"));
                            alias
                        } else {
                            path
                        }
                    },
                    7 => {
                        reexports.push(format!("pub use ::ephyra::{attr} as {alias};"));
                        if g.bool() {
                            modules[m].lines.push(format!("use crate::reexports::{alias};"));
                            alias
                        } else {
                            format!("crate::reexports::{alias}")
                        }
                    },
                    8 if attr == "generator"
                        && modules[m].glob == Some("ephyra")
                        && !modules[m].names_generator =>
                    {
                        "generator".into()
                    },
                    9 if modules[m].glob == Some("super") => {
                        let p = modules[m].parent.unwrap();
                        let line = format!("use {}::{attr} as {alias};", krate(&modules[p]));
                        modules[p].lines.push(line);
                        alias
                    },
                    // decoys
                    10 if modules[m].names_generator => {
                        which = None;
                        "generator".into()
                    },
                    11 => {
                        which = None;
                        format!("other::{attr}")
                    },
                    12 if modules[m].glob == Some("other") => {
                        (which, warned) = (None, true);
                        "generator".into()
                    },
                    _ => {
                        which = None;
                        // under any glob that may bring in a `test` (`ephyra::*`, or
                        // through `super::*`), a bare `#[test]` is ambiguous and does not
                        // compile, so the decoy there is another crate's
                        let bare = modules[m].glob.is_none();
                        let decoy = if bare { "test" } else { "other::test" };
                        fns[m].push(format!("#[{decoy}]\nfn {name}() {{}}"));
                        expected.push(Expected { name, which, warned });
                        continue;
                    },
                };
                let signature = match attr {
                    "test" => format!("fn {name}(v: u8) -> bool {{ v < 255 }}"),
                    _ => format!("fn {name}(v: &u8) -> bool {{ *v > 0 }}"),
                };
                fns[m].push(format!("#[{spelled}]\n{signature}"));
                expected.push(Expected { name, which, warned });
            }
        }
        fn render(m: usize, modules: &[Drawn], fns: &[Vec<String>], out: &mut String) {
            for line in modules[m].lines.iter().chain(&fns[m]) {
                out.push_str(line);
                out.push('\n');
            }
            for (child, drawn) in modules.iter().enumerate() {
                if drawn.parent == Some(m) {
                    out.push_str(&format!("mod m{child} {{\n"));
                    render(child, modules, fns, out);
                    out.push_str("}\n");
                }
            }
        }
        let mut source = root_externs.join("\n") + "\n";
        source.push_str(&format!("pub mod reexports {{\n{}\n}}\n", reexports.join("\n")));
        render(0, &modules, &fns, &mut source);
        (source, expected)
    }

    /// The property: `check` finds every ephyra attribute, however the
    /// source spells it (a path from the crate, a `use` with or without a
    /// rename, `self`, `super` and `crate` paths, `extern crate`, a
    /// re-export, a glob), and no attribute that is another crate's. When a
    /// glob of another crate could supply a bare `generator`, it says it
    /// cannot tell.
    #[test]
    fn check_finds_every_spelling_of_the_attributes() {
        let mut g = ephyra::Source::new(125, 0);
        for case in 0..300 {
            let (source, expected) = draw_crate(&mut g);
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path();
            write(root, "tests/t.rs", &source);
            let member = Member {
                name: "demo".into(),
                manifest_dir: root.to_path_buf(),
                targets: vec![target(root, "test", "t", "tests/t.rs")],
                ..Member::default()
            };
            let index = Index::of(&[member]);
            for want in &expected {
                let found = index.items.iter().find(|e| e.name == want.name).map(|e| {
                    match e.kind {
                        Kind::Property { .. } => "test",
                        _ => "generator",
                    }
                });
                let warned = index.warnings.iter().any(|w| w.contains(&format!("`{}`", want.name)));
                assert!(
                    found == want.which && warned == want.warned,
                    "case {case}: `{}` should be {:?} (warned: {}), the index has {found:?} (warned: \
                     {warned})\n{source}\n{:?}",
                    want.name,
                    want.which,
                    want.warned,
                    index.warnings
                );
            }
            assert_eq!(index.items.len(), expected.iter().filter(|e| e.which.is_some()).count());
        }
    }

    #[test]
    fn tidy_prints_types_compactly() {
        let ty: Type = syn::parse_quote!(&'static [Vec<(u8, String)>]);
        assert_eq!(tidy(&ty), "&'static [Vec<(u8, String)>]");
        let path: syn::Path = syn::parse_quote!(crate::a::sorted);
        assert_eq!(tidy(&path), "crate::a::sorted");
    }
}
