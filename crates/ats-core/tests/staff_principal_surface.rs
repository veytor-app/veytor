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

fn derives(attributes: &[Attribute]) -> BTreeSet<String> {
    attributes
        .iter()
        .filter(|attribute| attribute.path().is_ident("derive"))
        .flat_map(|attribute| {
            attribute
                .parse_args_with(Punctuated::<syn::Path, Token![,]>::parse_terminated)
                .unwrap()
        })
        .filter_map(|path| {
            path.segments
                .last()
                .map(|segment| segment.ident.to_string())
        })
        .collect()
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
                    if let Some((_, path, _)) = &item.trait_
                        && PRINCIPALS.contains(&owner.as_str())
                    {
                        self.traits
                            .entry(owner.clone())
                            .or_default()
                            .insert(path.segments.last().unwrap().ident.to_string());
                    }
                    for entry in &item.items {
                        if let syn::ImplItem::Fn(method) = entry
                            && (public(&method.vis) || item.trait_.is_some())
                        {
                            self.signatures.push((
                                format!("{prefix}::{owner}::{}", method.sig.ident),
                                Some(owner.clone()),
                                method.sig.clone(),
                            ));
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
                result || contains_principal(&callables.0)
            })
            .map(|(name, _, _)| name.clone());
        functions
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
        if matches!(
            segment.ident.to_string().as_str(),
            "Fn" | "FnMut" | "FnOnce"
        ) && let PathArguments::Parenthesized(arguments) = &segment.arguments
        {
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
            surface.traits[name],
            ["Clone", "Debug", "Eq", "PartialEq"]
                .into_iter()
                .map(str::to_owned)
                .collect()
        );
    }
    assert!(surface.fields["SignedIn"].contains("StaffPrincipal"));
    assert!(surface.fields["Accepted"].contains("StaffPrincipal"));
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
        ]
        .into_iter()
        .map(str::to_owned)
        .collect()
    );
    assert!(surface.traits["StaffPrincipal"].contains("Deserialize"));
}
