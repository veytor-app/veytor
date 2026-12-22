//! The vendor's license tool (enterprise license spec §5.3).
//!
//! - `keygen --out <dir>`: a new key pair; the private key as PKCS#8, readable by its owner only.
//! - `issue --private-key <file> --payload <file.json>`: prints the signed license key.
//! - `inspect`: reads a key from standard input and prints its payload and who signed it.

use std::fs::OpenOptions;
use std::io::{Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::process::ExitCode;

use ats_ee::license::PublicKey;
use ats_ee::license::issue::{self, public_key_from_text};
use ats_ee::license::keys;

const USAGE: &str = "usage: veytor-license keygen --out <dir> | \
issue --private-key <file> --payload <file.json> | inspect";
const TEST_KEY: &str = include_str!("../../tests/fixtures/test-license-key.pub");
const PRIVATE_KEY_FILE: &str = "license-private-key.pk8";
const PUBLIC_KEY_FILE: &str = "license-public-key.pub";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let result = match args.as_slice() {
        ["keygen", "--out", dir] => keygen(Path::new(dir)),
        ["issue", "--private-key", key, "--payload", payload] => {
            run_issue(Path::new(key), Path::new(payload))
        }
        ["inspect"] => inspect(),
        _ => Err(USAGE.to_owned()),
    };
    match result {
        Ok(output) => {
            println!("{output}");
            ExitCode::SUCCESS
        }
        Err(message) => {
            eprintln!("veytor-license: {message}");
            ExitCode::from(2)
        }
    }
}

/// Never overwrites a file: a lost private key cannot be recovered.
fn write_new(path: &Path, bytes: &[u8], mode: u32) -> Result<(), String> {
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(mode)
        .open(path)
        .and_then(|mut file| file.write_all(bytes))
        .map_err(|error| format!("cannot write {}: {error}", path.display()))
}

fn read(path: &Path) -> Result<Vec<u8>, String> {
    std::fs::read(path).map_err(|error| format!("cannot read {}: {error}", path.display()))
}

fn keygen(dir: &Path) -> Result<String, String> {
    let (private, public) = issue::keygen().map_err(|error| error.to_string())?;
    std::fs::create_dir_all(dir)
        .map_err(|error| format!("cannot create {}: {error}", dir.display()))?;
    write_new(&dir.join(PRIVATE_KEY_FILE), &private, 0o600)?;
    write_new(
        &dir.join(PUBLIC_KEY_FILE),
        format!("{public}\n").as_bytes(),
        0o644,
    )?;
    Ok(format!(
        "wrote {PRIVATE_KEY_FILE} and {PUBLIC_KEY_FILE} to {}",
        dir.display()
    ))
}

fn run_issue(private_key: &Path, payload: &Path) -> Result<String, String> {
    issue::issue(&read(payload)?, &read(private_key)?).map_err(|error| error.to_string())
}

fn inspect() -> Result<String, String> {
    let mut key = String::new();
    std::io::stdin()
        .read_to_string(&mut key)
        .map_err(|_| "cannot read a key from standard input".to_owned())?;
    let mut trusted = keys::production();
    trusted.extend(public_key_from_text(TEST_KEY).map(PublicKey::test));
    let (payload, signer) =
        issue::inspect(&key, &trusted).map_err(|error| format!("not a license key: {error}"))?;
    let payload: serde_json::Value = serde_json::from_slice(&payload)
        .map_err(|_| "not a license key: the payload is not JSON".to_owned())?;
    Ok(format!("{payload:#}\nsignature: {}", signer.as_str()))
}
