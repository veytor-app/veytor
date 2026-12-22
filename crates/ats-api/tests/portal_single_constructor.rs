//! ADR 0010 section 6, the single constructor: a portal handler gets its transaction only from
//! `PortalContext::tenant_tx(access)`, which opens it, locks the candidate and checks the
//! session's binding under that lock. No handler opens a `TenantTx` or a `SystemTx` itself, and no
//! handler reads a principal's tenant scope (the scope accessor is crate-private to `ats-core`).

use std::path::{Path, PathBuf};

fn sources(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).expect("read the routes directory") {
        let path = entry.expect("entry").path();
        if path.is_dir() {
            sources(&path, out);
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            out.push(path);
        }
    }
}

#[test]
fn no_route_opens_a_transaction_or_reads_a_scope_itself() {
    let mut files = Vec::new();
    sources(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("src/routes"),
        &mut files,
    );
    assert!(files.len() > 10, "found the route modules");
    for file in files {
        let text = std::fs::read_to_string(&file).expect("read a route module");
        // Comments may name the constructors; code may not.
        let code: String = text
            .lines()
            .filter(|line| !line.trim_start().starts_with("//"))
            .collect::<Vec<_>>()
            .join("\n");
        for forbidden in ["TenantTx::begin", "SystemTx", "TenantScope", ".scope()"] {
            assert!(
                !code.contains(forbidden),
                "{} uses {forbidden}: a handler gets its transaction from the context",
                file.display()
            );
        }
    }
}

#[test]
fn every_portal_handler_declares_the_access_it_needs() {
    // A handler that takes the portal session opens its transaction with an explicit access
    // (`Read` locks the candidate `FOR SHARE`, `Write` `FOR UPDATE`).
    let routes = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/routes");
    let mut files = Vec::new();
    sources(&routes, &mut files);
    for file in files {
        let text = std::fs::read_to_string(&file).expect("read a route module");
        let opens = text.matches(".tenant_tx(PortalAccess::").count();
        if text.contains("PortalSession") || text.contains("PortalContext") {
            assert!(
                opens > 0 || !text.contains(".admit("),
                "{} admits a portal session and never declares its access",
                file.display()
            );
        }
    }
}
