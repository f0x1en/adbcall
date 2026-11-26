//! JSON-RPC 2.0 envelope (<https://www.jsonrpc.org/specification>).

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// The `jsonrpc` member of every message.
pub const VERSION: &str = "2.0";

/// Request id: a number or a string, chosen by the client.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Id {
    /// Numeric id.
    Num(i64),
    /// String id.
    Str(String),
}

/// A call from a client. Without an `id` it is a notification and gets no response.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Request {
    /// Always `"2.0"`.
    pub jsonrpc: String,
    /// Absent for notifications.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<Id>,
    /// Method name, e.g. `sms.list`.
    pub method: String,
    /// Named parameters; missing means `{}`.
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub params: Value,
}

impl Request {
    /// A request with `id`, `method` and `params`.
    #[must_use]
    pub fn new(id: Id, method: &str, params: Value) -> Self {
        Self {
            jsonrpc: VERSION.into(),
            id: Some(id),
            method: method.into(),
            params,
        }
    }
}

/// An error object.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, thiserror::Error)]
#[error("{message} (code {code})")]
pub struct RpcError {
    /// One of the codes in [`code`].
    pub code: i32,
    /// Human-readable message.
    pub message: String,
    /// Extra detail, e.g. the list of connected phones for an ambiguous request.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

impl RpcError {
    /// Error with `code` and `message`, no data.
    #[must_use]
    pub fn new(code: i32, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            data: None,
        }
    }
}

/// Error codes. The first five are JSON-RPC's own; the rest are adbcall's.
pub mod code {
    /// The line is not valid JSON.
    pub const PARSE_ERROR: i32 = -32700;
    /// Valid JSON, but not a request object.
    pub const INVALID_REQUEST: i32 = -32600;
    /// Unknown method.
    pub const METHOD_NOT_FOUND: i32 = -32601;
    /// Parameters do not match the method.
    pub const INVALID_PARAMS: i32 = -32602;
    /// A bug in the daemon.
    pub const INTERNAL_ERROR: i32 = -32603;
    /// No phone is connected, or none with the given serial.
    pub const NO_DEVICE: i32 = -32001;
    /// Several phones are connected and no `device` was given; `data` lists them.
    pub const AMBIGUOUS_DEVICE: i32 = -32002;
    /// The phone or its Android version cannot do this.
    pub const UNSUPPORTED: i32 = -32003;
    /// The phone refused the request.
    pub const REJECTED: i32 = -32004;
    /// A parameter value is unusable (e.g. a number with letters).
    pub const INVALID_INPUT: i32 = -32005;
    /// Talking to the phone failed (adb error, unexpected output).
    pub const PHONE_ERROR: i32 = -32010;
}

/// The answer to a request.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Response {
    /// Always `"2.0"`.
    pub jsonrpc: String,
    /// The request's id; `null` if the request could not be read.
    pub id: Option<Id>,
    /// Present on success; `Some(Value::Null)` for methods that return nothing.
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub result: Option<Value>,
    /// Present on failure.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<RpcError>,
}

impl Response {
    /// A success response.
    #[must_use]
    pub fn ok(id: Option<Id>, result: Value) -> Self {
        Self {
            jsonrpc: VERSION.into(),
            id,
            result: Some(result),
            error: None,
        }
    }

    /// An error response.
    #[must_use]
    pub fn err(id: Option<Id>, error: RpcError) -> Self {
        Self {
            jsonrpc: VERSION.into(),
            id,
            result: None,
            error: Some(error),
        }
    }

    /// The result, or the error.
    ///
    /// # Errors
    /// The response's [`RpcError`], or an internal error if it has neither member.
    pub fn into_result(self) -> Result<Value, RpcError> {
        match (self.result, self.error) {
            (_, Some(e)) => Err(e),
            (Some(v), None) => Ok(v),
            (None, None) => Err(RpcError::new(
                code::INTERNAL_ERROR,
                "response has neither result nor error",
            )),
        }
    }
}

/// A member that is present is `Some`, even when it is `null` (plain `Option` would read a
/// present `null` as absent, losing successful results of methods that return nothing).
fn present<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<Value>, D::Error> {
    Value::deserialize(d).map(Some)
}

/// A message without id, sent by the daemon for events.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Notification {
    /// Always `"2.0"`.
    pub jsonrpc: String,
    /// Event name, e.g. `sms.received`.
    pub method: String,
    /// Event payload.
    pub params: Value,
}

/// Anything a client can receive.
#[derive(Debug, Clone, PartialEq)]
pub enum Incoming {
    /// The answer to one of the client's requests.
    Response(Response),
    /// An event.
    Notification(Notification),
}

impl Incoming {
    /// Tell a response from a notification: notifications have `method` and no `id`.
    ///
    /// # Errors
    /// If `line` is not valid JSON or matches neither shape.
    pub fn parse(line: &str) -> Result<Self, serde_json::Error> {
        let value: Value = serde_json::from_str(line)?;
        if value.get("method").is_some() && value.get("id").is_none() {
            serde_json::from_value(value).map(Self::Notification)
        } else {
            serde_json::from_value(value).map(Self::Response)
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn requests_match_the_spec_examples() {
        let r: Request = serde_json::from_str(
            r#"{"jsonrpc":"2.0","method":"subtract","params":{"a":1},"id":"x"}"#,
        )
        .unwrap();
        assert_eq!(r.id, Some(Id::Str("x".into())));
        let n: Request = serde_json::from_str(r#"{"jsonrpc":"2.0","method":"ping"}"#).unwrap();
        assert_eq!((n.id, n.params), (None, Value::Null));
        assert_eq!(
            serde_json::to_value(Request::new(Id::Num(1), "sms.list", json!({"limit": 5})))
                .unwrap(),
            json!({"jsonrpc":"2.0","id":1,"method":"sms.list","params":{"limit":5}})
        );
    }

    #[test]
    fn responses_carry_result_or_error_never_both() {
        let ok = serde_json::to_value(Response::ok(Some(Id::Num(7)), json!([1]))).unwrap();
        assert_eq!(ok, json!({"jsonrpc":"2.0","id":7,"result":[1]}));
        let err = Response::err(None, RpcError::new(code::PARSE_ERROR, "bad json"));
        assert_eq!(
            serde_json::to_value(&err).unwrap(),
            json!({"jsonrpc":"2.0","id":null,"error":{"code":-32700,"message":"bad json"}})
        );
        assert_eq!(err.into_result().unwrap_err().code, code::PARSE_ERROR);
    }

    #[test]
    fn a_null_result_is_a_success_not_a_missing_member() {
        let r: Response =
            serde_json::from_str(r#"{"jsonrpc":"2.0","id":1,"result":null}"#).unwrap();
        assert_eq!(r.into_result().unwrap(), Value::Null);
        let r: Response = serde_json::from_str(r#"{"jsonrpc":"2.0","id":1}"#).unwrap();
        assert!(r.into_result().is_err());
    }

    #[test]
    fn incoming_tells_responses_from_notifications() {
        assert!(matches!(
            Incoming::parse(r#"{"jsonrpc":"2.0","method":"sms.received","params":{}}"#).unwrap(),
            Incoming::Notification(_)
        ));
        assert!(matches!(
            Incoming::parse(r#"{"jsonrpc":"2.0","id":3,"result":true}"#).unwrap(),
            Incoming::Response(_)
        ));
        assert!(Incoming::parse("{nope").is_err());
    }
}
