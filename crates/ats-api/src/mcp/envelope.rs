//! The strict JSON-RPC 2.0 envelope: one message per request (MCP spec §6.2).

use std::collections::HashSet;
use std::fmt;

use serde::de::{Deserializer as _, IgnoredAny, MapAccess, Visitor};
use serde_json::{Map, Value, json};

/// The body does not parse as JSON.
pub const PARSE_ERROR: i64 = -32700;
/// The body is not one JSON-RPC 2.0 message of an accepted shape.
pub const INVALID_REQUEST: i64 = -32600;
pub const METHOD_NOT_FOUND: i64 = -32601;
pub const INVALID_PARAMS: i64 = -32602;
pub const INTERNAL_ERROR: i64 = -32603;

/// The most characters of a string `id`.
const MAX_ID_CHARS: usize = 128;

/// A request's `id`: a string or a signed 64-bit integer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Id {
    String(String),
    Number(i64),
}

impl Id {
    fn read(value: &Value) -> Option<Self> {
        match value {
            Value::String(text) if text.chars().count() <= MAX_ID_CHARS => {
                Some(Self::String(text.clone()))
            }
            Value::Number(number) => number.as_i64().map(Self::Number),
            _ => None,
        }
    }

    fn to_value(&self) -> Value {
        match self {
            Self::String(text) => Value::from(text.as_str()),
            Self::Number(number) => Value::from(*number),
        }
    }
}

/// An accepted message.
#[derive(Debug, PartialEq)]
pub enum Message {
    Request {
        id: Id,
        method: String,
        params: Map<String, Value>,
    },
    Notification {
        method: String,
    },
    /// An answer to a server request, which this server never sends: accepted and discarded.
    ClientResponse,
}

/// A refused body: the error code, and the message's `id` when that `id` is valid.
#[derive(Debug, PartialEq, Eq)]
pub struct Refusal {
    pub code: i64,
    pub id: Option<Id>,
}

/// The message in `body`, or why it is none.
pub fn parse(body: &[u8]) -> Result<Message, Refusal> {
    let refuse = |code, id| Refusal { code, id };
    let value: Value = serde_json::from_slice(body).map_err(|_| refuse(PARSE_ERROR, None))?;
    let Value::Object(mut members) = value else {
        return Err(refuse(INVALID_REQUEST, None));
    };
    // `Value` keeps the last of two equal members, so duplicates are looked for in the text.
    let duplicates = duplicated(body);
    let id = members
        .get("id")
        .filter(|_| !duplicates.contains("id"))
        .and_then(Id::read);
    let invalid = || refuse(INVALID_REQUEST, id.clone());
    if !duplicates.is_empty() || members.remove("jsonrpc") != Some(json!("2.0")) {
        return Err(invalid());
    }
    let present_id = members.remove("id").is_some();
    if present_id && id.is_none() {
        return Err(invalid());
    }
    if let Some(method) = members.remove("method") {
        let Value::String(method) = method else {
            return Err(invalid());
        };
        let params = match members.remove("params") {
            None => Map::new(),
            Some(Value::Object(params)) => params,
            Some(_) => return Err(invalid()),
        };
        if !members.is_empty() {
            return Err(invalid());
        }
        return Ok(match id {
            Some(id) => Message::Request { id, method, params },
            None => Message::Notification { method },
        });
    }
    let result = members.remove("result");
    let error = members.remove("error");
    let one_outcome = match (&result, &error) {
        (Some(_), None) => true,
        (None, Some(error)) => is_error_object(error),
        _ => false,
    };
    if id.is_some() && one_outcome && members.is_empty() {
        Ok(Message::ClientResponse)
    } else {
        Err(invalid())
    }
}

/// An object with an integer `code`, a string `message`, and an optional `data`.
fn is_error_object(value: &Value) -> bool {
    value.as_object().is_some_and(|error| {
        error
            .get("code")
            .is_some_and(|code| code.is_i64() || code.is_u64())
            && error.get("message").is_some_and(Value::is_string)
            && error
                .keys()
                .all(|key| matches!(key.as_str(), "code" | "message" | "data"))
    })
}

/// The member names that the object in `body` holds more than once.
fn duplicated(body: &[u8]) -> HashSet<String> {
    struct Names;

    impl<'de> Visitor<'de> for Names {
        type Value = HashSet<String>;

        fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
            formatter.write_str("an object")
        }

        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
            let mut seen = HashSet::new();
            let mut twice = HashSet::new();
            while let Some(name) = map.next_key::<String>()? {
                map.next_value::<IgnoredAny>()?;
                if !seen.insert(name.clone()) {
                    twice.insert(name);
                }
            }
            Ok(twice)
        }
    }

    serde_json::Deserializer::from_slice(body)
        .deserialize_map(Names)
        .unwrap_or_default()
}

/// A successful response.
pub fn success(id: &Id, result: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id.to_value(), "result": result })
}

/// An error response. `pointer` is the `data` of invalid parameters.
pub fn failure(id: Option<&Id>, code: i64, pointer: Option<&str>) -> Value {
    let message = match code {
        PARSE_ERROR => "Parse error",
        INVALID_REQUEST => "Invalid request",
        METHOD_NOT_FOUND => "Method not found",
        INVALID_PARAMS => "Invalid params",
        _ => "Internal error",
    };
    let mut error = json!({ "code": code, "message": message });
    if let Some(pointer) = pointer {
        error["data"] = json!({ "pointer": pointer });
    }
    json!({ "jsonrpc": "2.0", "id": id.map(Id::to_value), "error": error })
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    /// One case per shape and per refusal: the answer, and whether the `id` is echoed.
    #[test]
    fn the_shapes_of_the_spec_are_accepted_and_every_other_is_refused() {
        let request = parse(br#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#);
        assert!(matches!(request, Ok(Message::Request { .. })));
        assert!(matches!(
            parse(br#"{"jsonrpc":"2.0","method":"notifications/initialized","params":{}}"#),
            Ok(Message::Notification { .. })
        ));
        for accepted in [
            r#"{"jsonrpc":"2.0","id":"a","result":null}"#,
            r#"{"jsonrpc":"2.0","id":2,"error":{"code":-1,"message":"no","data":[1]}}"#,
        ] {
            assert_eq!(parse(accepted.as_bytes()), Ok(Message::ClientResponse));
        }
        for (body, code, echoed) in [
            ("", PARSE_ERROR, false),
            ("{", PARSE_ERROR, false),
            ("[]", INVALID_REQUEST, false),
            ("1", INVALID_REQUEST, false),
            (r#"{"id":1,"method":"ping"}"#, INVALID_REQUEST, true),
            (
                r#"{"jsonrpc":"1.0","id":1,"method":"ping"}"#,
                INVALID_REQUEST,
                true,
            ),
            (
                r#"{"jsonrpc":"2.0","id":null,"method":"ping"}"#,
                INVALID_REQUEST,
                false,
            ),
            (
                r#"{"jsonrpc":"2.0","id":1.5,"method":"ping"}"#,
                INVALID_REQUEST,
                false,
            ),
            (
                r#"{"jsonrpc":"2.0","id":9223372036854775808,"method":"ping"}"#,
                INVALID_REQUEST,
                false,
            ),
            (
                r#"{"jsonrpc":"2.0","id":1,"id":2,"method":"ping"}"#,
                INVALID_REQUEST,
                false,
            ),
            (
                r#"{"jsonrpc":"2.0","id":1,"method":"ping","method":"ping"}"#,
                INVALID_REQUEST,
                true,
            ),
            (
                r#"{"jsonrpc":"2.0","id":1,"method":7}"#,
                INVALID_REQUEST,
                true,
            ),
            (
                r#"{"jsonrpc":"2.0","id":1,"method":"ping","params":[]}"#,
                INVALID_REQUEST,
                true,
            ),
            (
                r#"{"jsonrpc":"2.0","id":1,"method":"ping","extra":0}"#,
                INVALID_REQUEST,
                true,
            ),
            (r#"{"jsonrpc":"2.0","id":1}"#, INVALID_REQUEST, true),
            (r#"{"jsonrpc":"2.0","result":1}"#, INVALID_REQUEST, false),
            (
                r#"{"jsonrpc":"2.0","id":1,"result":1,"error":{"code":1,"message":"x"}}"#,
                INVALID_REQUEST,
                true,
            ),
            (
                r#"{"jsonrpc":"2.0","id":1,"error":{"code":1.5,"message":"x"}}"#,
                INVALID_REQUEST,
                true,
            ),
            (
                r#"{"jsonrpc":"2.0","id":1,"result":1,"params":{}}"#,
                INVALID_REQUEST,
                true,
            ),
        ] {
            let refusal = parse(body.as_bytes()).expect_err(body);
            assert_eq!(refusal.code, code, "{body}");
            assert_eq!(refusal.id.is_some(), echoed, "{body}");
        }
        let long = format!(
            r#"{{"jsonrpc":"2.0","id":"{}","method":"ping"}}"#,
            "a".repeat(129)
        );
        assert_eq!(parse(long.as_bytes()).expect_err("long id").id, None);
    }

    proptest! {
        /// Any bytes are classified without a panic.
        #[test]
        fn parsing_never_panics(body in proptest::collection::vec(any::<u8>(), 0..256)) {
            let _ = parse(&body);
        }
    }
}
