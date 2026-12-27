//! AWS Signature Version 4 for S3: signed request headers and presigned URLs.
//!
//! Implemented here on `hmac` and `sha2` (already in the dependency tree through SQLx) rather
//! than with the AWS SDK, which brings `aws-lc-rs` and a second HTTP stack (Board decision D6).
//! The unit tests check it against the examples in the AWS S3 documentation.

use hmac::{Hmac, KeyInit, Mac};
use jiff::Timestamp;
use sha2::{Digest, Sha256};

const ALGORITHM: &str = "AWS4-HMAC-SHA256";
const SERVICE: &str = "s3";
/// The payload hash of a presigned URL.
pub(crate) const UNSIGNED_PAYLOAD: &str = "UNSIGNED-PAYLOAD";

/// Who signs, where, and when.
pub(crate) struct Signer<'a> {
    pub access_key_id: &'a str,
    pub secret_access_key: &'a str,
    pub region: &'a str,
    pub time: Timestamp,
}

impl Signer<'_> {
    fn amz_date(&self) -> String {
        self.time.strftime("%Y%m%dT%H%M%SZ").to_string()
    }

    fn scope(&self) -> String {
        format!(
            "{}/{}/{SERVICE}/aws4_request",
            self.time.strftime("%Y%m%d"),
            self.region
        )
    }

    fn signature(&self, canonical_request: &str) -> String {
        let string_to_sign = format!(
            "{ALGORITHM}\n{}\n{}\n{}",
            self.amz_date(),
            self.scope(),
            hex::encode(Sha256::digest(canonical_request.as_bytes()))
        );
        let date = self.time.strftime("%Y%m%d").to_string();
        let key = hmac(
            format!("AWS4{}", self.secret_access_key).as_bytes(),
            date.as_bytes(),
        );
        let key = hmac(&key, self.region.as_bytes());
        let key = hmac(&key, SERVICE.as_bytes());
        let key = hmac(&key, b"aws4_request");
        hex::encode(hmac(&key, string_to_sign.as_bytes()))
    }

    /// The `x-amz-date` header value for [`Signer::authorization`].
    pub fn date_header(&self) -> String {
        self.amz_date()
    }

    /// The `Authorization` header for a request. `headers` must hold every header that is
    /// sent and signed, with lowercase names, including `host`, `x-amz-date` (from
    /// [`Signer::date_header`]) and `x-amz-content-sha256` (equal to `payload_hash`).
    /// `query` is the canonical query string from [`canonical_query`].
    pub fn authorization(
        &self,
        method: &str,
        path: &str,
        query: &str,
        headers: &[(&str, &str)],
        payload_hash: &str,
    ) -> String {
        let mut headers: Vec<(&str, &str)> = headers.to_vec();
        headers.sort_by(|a, b| a.0.cmp(b.0));
        let canonical_headers: String = headers
            .iter()
            .map(|(name, value)| format!("{name}:{}\n", value.trim()))
            .collect();
        let signed_headers = headers
            .iter()
            .map(|(name, _)| *name)
            .collect::<Vec<_>>()
            .join(";");
        let canonical_request = format!(
            "{method}\n{path}\n{query}\n{canonical_headers}\n{signed_headers}\n{payload_hash}"
        );
        format!(
            "{ALGORITHM} Credential={}/{},SignedHeaders={signed_headers},Signature={}",
            self.access_key_id,
            self.scope(),
            self.signature(&canonical_request)
        )
    }

    /// The query string of a presigned `GET` valid for `expires_secs` from the signer's time,
    /// signed over the `host` header only. `extra` holds additional query parameters (such as
    /// `response-content-type`), unencoded.
    pub fn presigned_query(
        &self,
        path: &str,
        host: &str,
        expires_secs: u64,
        extra: &[(&str, &str)],
    ) -> String {
        let credential = format!("{}/{}", self.access_key_id, self.scope());
        let date = self.amz_date();
        let expires = expires_secs.to_string();
        let mut params: Vec<(&str, &str)> = vec![
            ("X-Amz-Algorithm", ALGORITHM),
            ("X-Amz-Credential", &credential),
            ("X-Amz-Date", &date),
            ("X-Amz-Expires", &expires),
            ("X-Amz-SignedHeaders", "host"),
        ];
        params.extend_from_slice(extra);
        let query = canonical_query(&params);
        let canonical_request =
            format!("GET\n{path}\n{query}\nhost:{host}\n\nhost\n{UNSIGNED_PAYLOAD}");
        format!(
            "{query}&X-Amz-Signature={}",
            self.signature(&canonical_request)
        )
    }
}

fn hmac(key: &[u8], data: &[u8]) -> Vec<u8> {
    let mut mac = Hmac::<Sha256>::new_from_slice(key).expect("HMAC accepts a key of any length");
    mac.update(data);
    mac.finalize().into_bytes().to_vec()
}

/// The lowercase hex SHA-256 of a payload.
pub(crate) fn payload_hash(payload: &[u8]) -> String {
    hex::encode(Sha256::digest(payload))
}

/// Percent-encodes everything but the unreserved characters (`A-Z a-z 0-9 - _ . ~`), and `/`
/// when `keep_slash` is set (paths).
pub(crate) fn uri_encode(value: &str, keep_slash: bool) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric()
            || matches!(byte, b'-' | b'_' | b'.' | b'~')
            || (keep_slash && byte == b'/')
        {
            out.push(char::from(byte));
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// The canonical query string: each name and value encoded, sorted by name then value, and
/// joined with `&`. A parameter without a value (`?versions`) is written `versions=`.
pub(crate) fn canonical_query(params: &[(&str, &str)]) -> String {
    let mut encoded: Vec<(String, String)> = params
        .iter()
        .map(|(name, value)| (uri_encode(name, false), uri_encode(value, false)))
        .collect();
    encoded.sort();
    encoded
        .iter()
        .map(|(name, value)| format!("{name}={value}"))
        .collect::<Vec<_>>()
        .join("&")
}

#[cfg(test)]
mod tests {
    use super::*;

    const ACCESS_KEY: &str = "AKIAIOSFODNN7EXAMPLE";
    const SECRET_KEY: &str = "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY";
    const EMPTY_HASH: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

    fn signer() -> Signer<'static> {
        Signer {
            access_key_id: ACCESS_KEY,
            secret_access_key: SECRET_KEY,
            region: "us-east-1",
            time: "2013-05-24T00:00:00Z".parse().unwrap(),
        }
    }

    /// AWS S3 documentation, "Signature Calculations for the Authorization Header",
    /// example "GET Object".
    #[test]
    fn signs_the_documented_get_object_example() {
        let signer = signer();
        assert_eq!(signer.date_header(), "20130524T000000Z");
        let authorization = signer.authorization(
            "GET",
            "/test.txt",
            "",
            &[
                ("host", "examplebucket.s3.amazonaws.com"),
                ("range", "bytes=0-9"),
                ("x-amz-content-sha256", EMPTY_HASH),
                ("x-amz-date", "20130524T000000Z"),
            ],
            EMPTY_HASH,
        );
        assert_eq!(
            authorization,
            "AWS4-HMAC-SHA256 Credential=AKIAIOSFODNN7EXAMPLE/20130524/us-east-1/s3/aws4_request,\
             SignedHeaders=host;range;x-amz-content-sha256;x-amz-date,\
             Signature=f0e8bdb87c964420e857bd35b5d6ed310bd44f0170aba48dd91039c6036bdb41"
        );
    }

    /// AWS S3 documentation, "Authenticating Requests: Using Query Parameters", example.
    #[test]
    fn presigns_the_documented_example() {
        let query =
            signer().presigned_query("/test.txt", "examplebucket.s3.amazonaws.com", 86_400, &[]);
        assert_eq!(
            query,
            "X-Amz-Algorithm=AWS4-HMAC-SHA256\
             &X-Amz-Credential=AKIAIOSFODNN7EXAMPLE%2F20130524%2Fus-east-1%2Fs3%2Faws4_request\
             &X-Amz-Date=20130524T000000Z&X-Amz-Expires=86400&X-Amz-SignedHeaders=host\
             &X-Amz-Signature=aeeed9bbccd4d02ee5c0109b86d86835f995330da4c265957d157751f604d404"
        );
    }

    #[test]
    fn encoding_follows_the_s3_rules() {
        assert_eq!(uri_encode("a/b c~d", true), "a/b%20c~d");
        assert_eq!(uri_encode("a/b", false), "a%2Fb");
        assert_eq!(uri_encode("caf\u{e9}", false), "caf%C3%A9");
        assert_eq!(
            canonical_query(&[("versions", ""), ("prefix", "a/b"), ("key-marker", "x")]),
            "key-marker=x&prefix=a%2Fb&versions="
        );
    }
}
