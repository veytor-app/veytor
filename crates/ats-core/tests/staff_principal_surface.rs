//! Public capability surface guard for blind review (ADR 0008 §4).
//!
//! Follow return types, aliases, public struct fields and enum payloads recursively. Also
//! inspect callable arguments: a callback may leak a principal without returning it.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use syn::punctuated::Punctuated;
use syn::visit::{self, Visit};
use syn::{Attribute, Fields, Item, PathArguments, ReturnType, Signature, Token, Type, Visibility};

const PRINCIPALS: [&str; 2] = ["StaffPrincipal", "SessionPrincipal"];

fn public(visibility: &Visibility) -> bool {
    matches!(visibility, Visibility::Public(_))
}

#[derive(Default)]
struct Names(BTreeSet<String>);

impl<'ast> Visit<'ast> for Names {
    fn visit_path_segment(&mut self, segment: &'ast syn::PathSegment) {
        self.0.insert(segment.ident.to_string());
        visit::visit_path_segment(self, segment);
    }
}

fn names(ty: &Type) -> BTreeSet<String> {
    let mut visitor = Names::default();
    visitor.visit_type(ty);
    visitor.0
}

fn depends_on_principal(names: &BTreeSet<String>, exposed: &BTreeSet<String>) -> bool {
    !names.is_disjoint(exposed)
}

#[derive(Default)]
struct Surface {
    fields: BTreeMap<String, BTreeSet<String>>,
    signatures: Vec<(String, Option<String>, Signature)>,
    constants: Vec<(String, Type)>,
    traits: BTreeMap<String, BTreeSet<String>>,
    aliases: BTreeMap<String, BTreeSet<String>>,
    callbacks: BTreeMap<String, BTreeSet<String>>,
    macros: Vec<(String, Option<String>, String)>,
}

fn trait_name(ty: &Type) -> Option<String> {
    if let Type::Path(path) = ty {
        path.path
            .segments
            .last()
            .map(|segment| segment.ident.to_string())
    } else {
        None
    }
}

fn collect_derives(meta: &syn::Meta, traits: &mut BTreeSet<String>) {
    let syn::Meta::List(list) = meta else {
        return;
    };
    if list.path.is_ident("derive") {
        let paths = list
            .parse_args_with(Punctuated::<syn::Path, Token![,]>::parse_terminated)
            .unwrap();
        traits.extend(
            paths
                .iter()
                .map(|path| path.segments.last().unwrap().ident.to_string()),
        );
    } else if list.path.is_ident("cfg_attr") {
        let attributes = list
            .parse_args_with(Punctuated::<syn::Meta, Token![,]>::parse_terminated)
            .unwrap();
        for attribute in attributes.iter().skip(1) {
            collect_derives(attribute, traits);
        }
    }
}

fn derives(attributes: &[Attribute]) -> BTreeSet<String> {
    let mut traits = BTreeSet::new();
    for attribute in attributes {
        collect_derives(&attribute.meta, &mut traits);
    }
    traits
}

impl Surface {
    fn fields(&mut self, name: String, fields: &Fields, enum_variant: bool) {
        for field in fields {
            if enum_variant || public(&field.vis) {
                self.fields
                    .entry(name.clone())
                    .or_default()
                    .extend(names(&field.ty));
            }
        }
    }

    fn import(&mut self, tree: &syn::UseTree) {
        match tree {
            syn::UseTree::Path(path) => self.import(&path.tree),
            syn::UseTree::Group(group) => {
                for tree in &group.items {
                    self.import(tree);
                }
            }
            syn::UseTree::Rename(rename) => {
                self.fields
                    .entry(rename.rename.to_string())
                    .or_default()
                    .insert(rename.ident.to_string());
                self.aliases
                    .entry(rename.rename.to_string())
                    .or_default()
                    .insert(rename.ident.to_string());
            }
            _ => {}
        }
    }

    fn scan(&mut self, prefix: &str, items: &[Item]) {
        for item in items {
            match item {
                Item::Mod(module) => {
                    if let Some((_, items)) = &module.content {
                        self.scan(&format!("{prefix}::{}", module.ident), items);
                    }
                }
                Item::Struct(item) => {
                    let name = item.ident.to_string();
                    if PRINCIPALS.contains(&name.as_str()) {
                        self.traits
                            .entry(name.clone())
                            .or_default()
                            .extend(derives(&item.attrs));
                    }
                    self.fields(name, &item.fields, false);
                }
                Item::Enum(item) => {
                    for variant in &item.variants {
                        self.fields(item.ident.to_string(), &variant.fields, true);
                    }
                }
                Item::Use(item) => self.import(&item.tree),
                Item::Type(item) => {
                    self.fields
                        .entry(item.ident.to_string())
                        .or_default()
                        .extend(names(&item.ty));
                    if let Some(alias) = trait_name(&item.ty) {
                        self.aliases
                            .entry(item.ident.to_string())
                            .or_default()
                            .insert(alias);
                    }
                    let mut callables = CallableTypes::default();
                    callables.visit_type(&item.ty);
                    self.callbacks
                        .entry(item.ident.to_string())
                        .or_default()
                        .extend(callables.0);
                }
                Item::Macro(item) => {
                    self.macros.push((
                        format!("{prefix}::{}", item.mac.path.segments.last().unwrap().ident),
                        None,
                        item.mac.tokens.to_string(),
                    ));
                }
                Item::Fn(item) if public(&item.vis) => {
                    self.signatures.push((
                        format!("{prefix}::{}", item.sig.ident),
                        None,
                        item.sig.clone(),
                    ));
                }
                Item::Impl(item) => {
                    let Some(owner) = trait_name(&item.self_ty) else {
                        continue;
                    };
                    if let Some((_, path, _)) = &item.trait_ {
                        self.traits
                            .entry(owner.clone())
                            .or_default()
                            .insert(path.segments.last().unwrap().ident.to_string());
                    }
                    for entry in &item.items {
                        match entry {
                            syn::ImplItem::Fn(method)
                                if public(&method.vis) || item.trait_.is_some() =>
                            {
                                self.signatures.push((
                                    format!("{prefix}::{owner}::{}", method.sig.ident),
                                    Some(owner.clone()),
                                    method.sig.clone(),
                                ));
                            }
                            syn::ImplItem::Macro(item) => {
                                self.macros.push((
                                    format!(
                                        "{prefix}::{owner}::{}",
                                        item.mac.path.segments.last().unwrap().ident
                                    ),
                                    Some(owner.clone()),
                                    item.mac.tokens.to_string(),
                                ));
                            }
                            _ => {}
                        }
                    }
                }
                Item::Trait(item) if public(&item.vis) => {
                    for entry in &item.items {
                        if let syn::TraitItem::Fn(method) = entry {
                            self.signatures.push((
                                format!("{prefix}::{}::{}", item.ident, method.sig.ident),
                                None,
                                method.sig.clone(),
                            ));
                        }
                    }
                }
                Item::Const(item) if public(&item.vis) => {
                    self.constants
                        .push((format!("{prefix}::{}", item.ident), (*item.ty).clone()));
                }
                Item::Static(item) if public(&item.vis) => {
                    self.constants
                        .push((format!("{prefix}::{}", item.ident), (*item.ty).clone()));
                }
                _ => {}
            }
        }
    }

    fn aliases_of(&self, mut names: BTreeSet<String>) -> BTreeSet<String> {
        loop {
            let next: Vec<_> = self
                .aliases
                .iter()
                .filter(|(alias, targets)| !names.contains(*alias) && !targets.is_disjoint(&names))
                .map(|(alias, _)| alias.clone())
                .collect();
            if next.is_empty() {
                return names;
            }
            names.extend(next);
        }
    }

    fn principal_traits(&self, principal: &str) -> BTreeSet<String> {
        self.aliases_of(BTreeSet::from([principal.to_owned()]))
            .iter()
            .flat_map(|name| self.traits.get(name).into_iter().flatten().cloned())
            .collect()
    }

    fn inspect(&self) -> BTreeSet<String> {
        let mut exposed: BTreeSet<String> = PRINCIPALS.into_iter().map(str::to_owned).collect();
        loop {
            let next: Vec<_> = self
                .fields
                .iter()
                .filter(|(name, fields)| {
                    !exposed.contains(*name) && depends_on_principal(fields, &exposed)
                })
                .map(|(name, _)| name.clone())
                .collect();
            if next.is_empty() {
                break;
            }
            exposed.extend(next);
        }
        let callback_aliases = self.aliases_of(
            self.callbacks
                .iter()
                .filter(|(_, types)| depends_on_principal(types, &exposed))
                .map(|(alias, _)| alias.clone())
                .collect(),
        );
        let functions = self
            .signatures
            .iter()
            .filter(|(_, owner, signature)| {
                let contains_principal = |types: &BTreeSet<String>| {
                    depends_on_principal(types, &exposed)
                        || (types.contains("Self")
                            && owner.as_ref().is_some_and(|owner| exposed.contains(owner)))
                };
                let result = match &signature.output {
                    ReturnType::Default => false,
                    ReturnType::Type(_, ty) => contains_principal(&names(ty)),
                };
                let mut callables = CallableTypes::default();
                callables.visit_signature(signature);
                let mut arguments = Names::default();
                for argument in &signature.inputs {
                    arguments.visit_fn_arg(argument);
                }
                result
                    || contains_principal(&callables.0)
                    || !arguments.0.is_disjoint(&callback_aliases)
            })
            .map(|(name, _, _)| name.clone());
        let macros = self
            .macros
            .iter()
            .filter(|(_, owner, tokens)| {
                owner.as_ref().is_some_and(|owner| exposed.contains(owner))
                    || tokens
                        .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                        .any(|token| exposed.contains(token))
            })
            .map(|(name, _, _)| name.clone());
        functions
            .chain(macros)
            .chain(
                self.constants
                    .iter()
                    .filter(|(_, ty)| depends_on_principal(&names(ty), &exposed))
                    .map(|(name, _)| name.clone()),
            )
            .collect()
    }
}

#[derive(Default)]
struct CallableTypes(BTreeSet<String>);

impl<'ast> Visit<'ast> for CallableTypes {
    fn visit_path_segment(&mut self, segment: &'ast syn::PathSegment) {
        let callable = matches!(
            segment.ident.to_string().as_str(),
            "Fn" | "FnMut" | "FnOnce"
        );
        if let (true, PathArguments::Parenthesized(arguments)) = (callable, &segment.arguments) {
            let mut names = Names::default();
            names.visit_parenthesized_generic_arguments(arguments);
            self.0.extend(names.0);
        }
        visit::visit_path_segment(self, segment);
    }

    fn visit_type_bare_fn(&mut self, ty: &'ast syn::TypeBareFn) {
        let mut names = Names::default();
        names.visit_type_bare_fn(ty);
        self.0.extend(names.0);
        visit::visit_type_bare_fn(self, ty);
    }
}

fn scan_files(surface: &mut Surface, root: &Path, directory: &Path) {
    for entry in fs::read_dir(directory).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            scan_files(surface, root, &path);
        } else if path.extension().is_some_and(|extension| extension == "rs") {
            let relative = path.strip_prefix(root).unwrap();
            let mut module: Vec<_> = relative
                .components()
                .map(|component| component.as_os_str().to_str().unwrap())
                .collect();
            let file = module.pop().unwrap().strip_suffix(".rs").unwrap();
            if !matches!(file, "mod" | "lib") {
                module.push(file);
            }
            let source = syn::parse_file(&fs::read_to_string(&path).unwrap()).unwrap();
            surface.scan(&module.join("::"), &source.items);
        }
    }
}

#[test]
fn only_credential_checks_expose_staff_or_session_principals() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut surface = Surface::default();
    scan_files(&mut surface, &root, &root);
    assert_eq!(
        surface.inspect(),
        [
            "auth::sessions::resolve",
            "auth::sign_in::SignInService::sign_in",
            "auth::invitations::accept",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect(),
    );
    for name in PRINCIPALS {
        assert_eq!(
            surface.principal_traits(name),
            ["Clone", "Debug", "Eq", "PartialEq"]
                .into_iter()
                .map(str::to_owned)
                .collect()
        );
    }
    for name in ["SignedIn", "AcceptedInvitation"] {
        for principal in PRINCIPALS {
            assert!(surface.fields[name].contains(principal));
        }
    }
    for (name, expected) in [
        (
            "auth::sessions::resolve",
            &[
                "Result",
                "Option",
                "SessionPrincipal",
                "StaffPrincipal",
                "DbError",
            ][..],
        ),
        (
            "auth::sign_in::SignInService::sign_in",
            &["Result", "SignedIn", "SignInError"][..],
        ),
        (
            "auth::invitations::accept",
            &["Result", "AcceptedInvitation", "AcceptError"][..],
        ),
    ] {
        let (_, _, signature) = surface
            .signatures
            .iter()
            .find(|(function, _, _)| function == name)
            .unwrap();
        let ReturnType::Type(_, ty) = &signature.output else {
            panic!("missing outcome of {name}");
        };
        assert_eq!(
            names(ty),
            expected.iter().map(|name| (*name).to_owned()).collect()
        );
    }
}

#[test]
fn the_scan_follows_wrapped_types_and_callable_arguments_and_checks_derives() {
    let source = syn::parse_file(
        r#"
        #[derive(Debug, Deserialize)]
        pub struct StaffPrincipal { private: u32 }
        pub struct Envelope { pub item: Option<Payload> }
        pub enum Payload { Principal(Result<StaffPrincipal, ()>) }
        pub type Alias = Envelope;
        impl StaffPrincipal { pub fn via_self() -> Self { todo!() } }
        use some::StaffPrincipal as AliasPrincipal;
        pub fn via_rename() -> AliasPrincipal { todo!() }
        pub fn via_field() -> Option<Alias> { todo!() }
        pub fn via_reference() -> &'static StaffPrincipal { todo!() }
        pub fn via_callback<F: FnMut(Envelope)>(callback: F) {}
        pub fn via_pointer(callback: fn(StaffPrincipal)) {}
        pub type Callback = Box<dyn Fn(StaffPrincipal)>;
        pub type CallbackAlias = Callback;
        pub fn via_callback_alias(callback: CallbackAlias) {}
        impl Default for AliasPrincipal { fn default() -> Self { todo!() } }
        mint!(AliasPrincipal);
        impl StaffPrincipal { expose!(); }
        pub fn safe(_: &StaffPrincipal) {}
    "#,
    )
    .unwrap();
    let mut surface = Surface::default();
    surface.scan("fixture", &source.items);
    assert_eq!(
        surface.inspect(),
        [
            "fixture::StaffPrincipal::via_self",
            "fixture::via_rename",
            "fixture::via_field",
            "fixture::via_reference",
            "fixture::via_callback",
            "fixture::via_pointer",
            "fixture::via_callback_alias",
            "fixture::AliasPrincipal::default",
            "fixture::mint",
            "fixture::StaffPrincipal::expose",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect()
    );
    assert!(
        surface
            .principal_traits("StaffPrincipal")
            .contains("Deserialize")
    );
    assert!(
        surface
            .principal_traits("StaffPrincipal")
            .contains("Default")
    );
}

#[test]
fn conditional_derives_are_part_of_the_reviewed_principal_traits() {
    let source = syn::parse_file(
        r#"
        #[cfg_attr(feature = "test-support", derive(serde::Deserialize))]
        #[cfg_attr(feature = "enterprise", cfg_attr(unix, derive(Default)))]
        pub struct StaffPrincipal { private: u32 }
        "#,
    )
    .unwrap();
    let mut surface = Surface::default();
    surface.scan("fixture", &source.items);
    assert_eq!(
        surface.principal_traits("StaffPrincipal"),
        BTreeSet::from(["Deserialize".to_owned(), "Default".to_owned()])
    );
}
