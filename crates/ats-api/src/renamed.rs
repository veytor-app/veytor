//! Request headers and cookies whose names changed after 1.0.0 (ADR 0019). The server reads the
//! new name and still accepts the old one until 2.0.

use axum::extract::Request;
use axum::http::HeaderMap;
use axum::http::header::COOKIE;
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};

use crate::auth::cookie_named;
use crate::error::ApiError;

/// The request headers with an old name, as `(new, old)`.
const REQUEST_HEADERS: [(&str, &str); 2] = [
    (
        crate::auth::BACKGROUND_HEADER,
        crate::auth::OLD_BACKGROUND_HEADER,
    ),
    (
        crate::routes::candidate_exports::SESSION_REFERENCE_HEADER,
        crate::routes::candidate_exports::OLD_SESSION_REFERENCE_HEADER,
    ),
];

/// Answers `400` to a request that sends a header under both names with different values:
/// which one the client means is not known. After it, a handler can read either.
pub(crate) async fn refuse_conflicting_headers(request: Request, next: Next) -> Response {
    let headers = request.headers();
    let conflict = REQUEST_HEADERS.iter().any(|(name, old)| {
        headers.contains_key(*name)
            && headers.contains_key(*old)
            && !headers.get_all(*name).iter().eq(headers.get_all(*old))
    });
    if conflict {
        return ApiError::MalformedRequest.into_response();
    }
    next.run(request).await
}

/// The first value of header `name`, else of `old`.
pub(crate) fn header<'a>(headers: &'a HeaderMap, name: &str, old: &str) -> Option<&'a [u8]> {
    headers
        .get(name)
        .or_else(|| headers.get(old))
        .map(|value| value.as_bytes())
}

/// The value of the cookie `name`, else of `old`. Once the request carries the new name, even
/// with a value that is not well-formed, the old cookie does not count.
pub(crate) fn cookie<'a>(headers: &'a HeaderMap, name: &str, old: &str) -> Option<&'a str> {
    let wanted = if cookie_named(headers, name) {
        name
    } else {
        old
    };
    headers
        .get_all(COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(';'))
        .filter_map(|pair| pair.trim().split_once('='))
        .find(|(found, _)| *found == wanted)
        .map(|(_, value)| value.trim())
}

#[cfg(test)]
mod tests {
    use axum::Router;
    use axum::body::Body;
    use axum::http::{HeaderName, HeaderValue, StatusCode};
    use axum::middleware;
    use axum::routing::get;
    use tower::ServiceExt;

    use super::*;

    fn headers(pairs: &[(&str, &str)]) -> HeaderMap {
        let mut headers = HeaderMap::new();
        for (name, value) in pairs {
            headers.append(
                HeaderName::from_bytes(name.as_bytes()).unwrap(),
                HeaderValue::from_str(value).unwrap(),
            );
        }
        headers
    }

    #[test]
    fn the_new_cookie_wins_and_the_old_one_still_counts_alone() {
        let read =
            |value: &str| cookie(&headers(&[("cookie", value)]), "new", "old").map(str::to_owned);
        assert_eq!(read("new=a").as_deref(), Some("a"));
        assert_eq!(read("old=b").as_deref(), Some("b"));
        assert_eq!(read("old=b; new=a").as_deref(), Some("a"));
        assert_eq!(read("old=b; new=").as_deref(), Some(""));
        assert_eq!(read("old=b; new"), None);
        assert_eq!(read("other=c"), None);
    }

    #[tokio::test]
    async fn a_header_under_both_names_must_hold_the_same_value() {
        let router = Router::new()
            .route("/", get(|| async { StatusCode::NO_CONTENT }))
            .layer(middleware::from_fn(refuse_conflicting_headers));
        for (name, old) in REQUEST_HEADERS {
            for (pairs, status) in [
                (vec![(name, "1")], StatusCode::NO_CONTENT),
                (vec![(old, "1")], StatusCode::NO_CONTENT),
                (vec![(name, "1"), (old, "1")], StatusCode::NO_CONTENT),
                (vec![(name, "1"), (old, "2")], StatusCode::BAD_REQUEST),
                (
                    vec![(name, "1"), (old, "1"), (old, "2")],
                    StatusCode::BAD_REQUEST,
                ),
            ] {
                let mut request = Request::get("/").body(Body::empty()).unwrap();
                *request.headers_mut() = headers(&pairs);
                let response = router.clone().oneshot(request).await.unwrap();
                assert_eq!(response.status(), status, "{pairs:?}");
            }
            let read = headers(&[(old, "2")]);
            assert_eq!(header(&read, name, old), Some(b"2".as_slice()));
        }
    }
}
