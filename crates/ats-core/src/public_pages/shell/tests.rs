use super::*;

/// The shape of the `index.html` that the frontend build writes.
const BUILT: &str = concat!(
    r#"<!DOCTYPE html><html lang="en-US"><head><meta charSet="utf-8"/>"#,
    r#"<link rel="stylesheet" href="/assets/app-C7.css" data-precedence="default"/>"#,
    r#"<title>Veytor</title><meta name="description" content="The hiring platform."/>"#,
    r#"<meta property="og:title" content="Veytor"/>"#,
    r#"<meta property="og:description" content="The hiring platform."/>"#,
    r#"<meta property="og:image" content="/og-image-1200x630.png"/>"#,
    r#"<meta property="og:image:width" content="1200"/>"#,
    r#"<meta property="og:image:height" content="630"/>"#,
    r#"<meta name="twitter:card" content="summary_large_image"/>"#,
    r#"<meta name="twitter:image" content="/og-image-1200x630.png"/>"#,
    r#"<script>(function(){if(1>0){document.title="<title>"}})();</script></head><body>"#,
    r#"<!--$--><script data-tsr-stream-part="">self.a=1</script>"#,
    r#"<script type="module" async="" src="/assets/index-Ce.js"></script></body></html>"#,
);

fn head() -> Head {
    Head {
        language: "pt-BR",
        title: r#"Nurse "A" <b> - Acme"#.to_owned(),
        description: Some("Care & <more>".to_owned()),
        image: Some(r#"https://cdn.example.com/a.png?x="<"#.to_owned()),
        canonical: Some("https://ats.example.com/careers/acme".to_owned()),
    }
}

#[test]
fn a_render_changes_the_head_values_in_place_and_escapes_them() {
    let page = Shell::parse(BUILT).unwrap().render(&head(), "<p>Hi</p>");

    assert!(page.starts_with(r#"<!DOCTYPE html><html lang="pt-BR"><head>"#));
    assert!(page.contains("<title>Nurse &quot;A&quot; &lt;b&gt; - Acme</title>"));
    assert!(page.contains(r#"<meta name="description" content="Care &amp; &lt;more&gt;"/>"#));
    assert!(
        page.contains(
            r#"<meta property="og:title" content="Nurse &quot;A&quot; &lt;b&gt; - Acme"/>"#
        )
    );
    assert!(
        page.contains(r#"<meta property="og:description" content="Care &amp; &lt;more&gt;"/>"#)
    );
    assert!(page.contains(
        r#"<meta property="og:image" content="https://cdn.example.com/a.png?x=&quot;&lt;"/>"#
    ));
    // The other image tags describe the same picture, whose size is not known.
    assert!(page.contains(
        r#"<meta name="twitter:image" content="https://cdn.example.com/a.png?x=&quot;&lt;"/>"#
    ));
    assert!(!page.contains("og:image:width"));
    assert!(!page.contains("og:image:height"));
    assert!(!page.contains("og-image-1200x630"));
    for once in [
        r#"<link rel="canonical" href="https://ats.example.com/careers/acme"/>"#,
        r#"<link rel="alternate" hreflang="pt-BR" href="https://ats.example.com/careers/acme"/>"#,
        r#"<meta property="og:url" content="https://ats.example.com/careers/acme"/>"#,
        r#"<body><div id="server-page" lang="pt-BR"><p>Hi</p></div><!--$-->"#,
    ] {
        assert_eq!(page.matches(once).count(), 1, "{once}");
    }
    // The scripts are the shell's own.
    assert!(
        page.contains(r#"<script>(function(){if(1>0){document.title="<title>"}})();</script>"#)
    );
}

#[test]
fn absent_values_keep_the_shells_own_and_add_no_link() {
    let head = Head {
        language: "en-US",
        title: "Acme".to_owned(),
        description: None,
        image: None,
        canonical: None,
    };
    let page = Shell::parse(BUILT).unwrap().render(&head, "");

    assert!(page.contains(r#"<meta name="description" content="The hiring platform."/>"#));
    for kept in [
        r#"<meta property="og:image" content="/og-image-1200x630.png"/>"#,
        r#"<meta property="og:image:width" content="1200"/>"#,
        r#"<meta property="og:image:height" content="630"/>"#,
        r#"<meta name="twitter:image" content="/og-image-1200x630.png"/>"#,
    ] {
        assert!(page.contains(kept), "{kept}");
    }
    assert!(!page.contains("canonical"));
    assert!(!page.contains("hreflang"));
    assert!(!page.contains("og:url"));
}

#[test]
fn every_inline_script_has_its_hash() {
    let shell = Shell::parse(BUILT).unwrap();
    let hashes = shell.script_hashes();

    assert_eq!(hashes.len(), 2);
    // printf 'self.a=1' | openssl dgst -sha256 -binary | base64
    let expected = base64::engine::general_purpose::STANDARD.encode(Sha256::digest("self.a=1"));
    assert_eq!(hashes[1], format!("'sha256-{expected}'"));
}

#[test]
fn a_file_without_a_marker_is_not_a_shell() {
    for marker in [
        r#" lang="en-US""#,
        "<title>Veytor</title>",
        r#"<meta name="description" content="The hiring platform."/>"#,
        r#"<meta property="og:title" content="Veytor"/>"#,
        r#"<meta property="og:description" content="The hiring platform."/>"#,
        r#"<meta property="og:image" content="/og-image-1200x630.png"/>"#,
        "</head>",
        "<body>",
    ] {
        let broken = BUILT.replacen(marker, "", 1);
        assert!(Shell::parse(&broken).is_err(), "{marker}");
    }
    assert!(Shell::parse("").is_err());
    assert!(Shell::parse("<html lang=\"en\"><head><title>x").is_err());
}

#[test]
fn the_plain_page_has_no_script() {
    let shell = Shell::plain();

    assert!(shell.script_hashes().is_empty());
    let page = shell.render(&head(), "<p>Hi</p>");
    assert!(!page.contains("<script"));
    assert!(page.contains(r#"<div id="server-page" lang="pt-BR"><p>Hi</p></div>"#));
}

#[tokio::test]
async fn a_new_build_is_loaded_and_a_broken_one_keeps_the_last_good_copy() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("index.html");
    std::fs::write(&path, BUILT).unwrap();
    let file = ShellFile::load(path.clone()).unwrap();
    assert_eq!(file.current().await.original(), BUILT);

    let newer = BUILT.replace("index-Ce.js", "index-Newer.js");
    std::fs::write(&path, &newer).unwrap();
    assert_eq!(file.current().await.original(), newer);

    std::fs::write(&path, "<html></html>").unwrap();
    assert_eq!(file.current().await.original(), newer);

    std::fs::remove_file(&path).unwrap();
    assert_eq!(file.current().await.original(), newer);
}

#[cfg(unix)]
#[tokio::test]
async fn a_build_that_becomes_readable_is_loaded() {
    use std::os::unix::fs::PermissionsExt;

    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("index.html");
    std::fs::write(&path, BUILT).unwrap();
    let file = ShellFile::load(path.clone()).unwrap();
    let mode = |mode| std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode));

    let newer = BUILT.replace("index-Ce.js", "index-Newer.js");
    std::fs::write(&path, &newer).unwrap();
    mode(0o000).unwrap();
    assert!(
        std::fs::read(&path).is_err(),
        "the test must not run as root"
    );
    assert_eq!(file.current().await.original(), BUILT);

    // The time and the size stay the same.
    mode(0o644).unwrap();
    assert_eq!(file.current().await.original(), newer);
}

#[test]
fn an_unreadable_file_does_not_load() {
    let directory = tempfile::tempdir().unwrap();

    assert!(ShellFile::load(directory.path().join("missing.html")).is_err());
}
