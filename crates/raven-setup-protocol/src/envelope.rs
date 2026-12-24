// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Versioned request/response envelopes and message parsing.

use core::fmt;
use serde::de::Error as DeError;
use serde::ser::SerializeStruct;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;

use crate::error::{ErrorCode, ProtocolError};
use crate::version::{PROTOCOL_NAME, ProtocolRange, ProtocolVersion};

/// Protocol method names carried by a [`RequestEnvelope`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Method {
    /// Negotiate protocol version and client features.
    Hello,
    /// List installed modules and extensions without activating code.
    Catalog,
    /// Activate a class module if needed and return its descriptor.
    Describe,
    /// Return one capability's JSON Schema and action metadata.
    Schema,
    /// Explicitly activate a module.
    Activate,
    /// Explicitly deactivate a module.
    Deactivate,
    /// Report registry and module health without starting inactive modules.
    Health,
    /// Subscribe to registry, operation, transaction and session events.
    Subscribe,
    /// Open a revision-bound draft session for one class.
    OpenSession,
    /// Close a draft session.
    CloseSession,
    /// Observe class state categories and the opaque class revision.
    Probe,
    /// Render one declarative page view for a session.
    View,
    /// Invoke a typed query, mutation or operation capability.
    Invoke,
    /// Validate a session draft without mutation.
    Validate,
    /// Produce a one-use plan bound to base and draft revisions.
    Plan,
    /// Re-probe authoritative state and refresh a session draft.
    Refresh,
    /// Atomically consume a plan and start a journaled transaction.
    Apply,
    /// Inspect a transaction journal record.
    TransactionGet,
    /// List bounded transaction summaries for an authorised caller.
    TransactionList,
    /// Confirm an awaiting-confirmation transaction before its deadline.
    Confirm,
    /// Explicitly roll back or compensate a transaction with its rollback token.
    Rollback,
    /// Inspect an asynchronous operation record.
    OperationGet,
    /// List asynchronous operation records.
    OperationList,
    /// Request cancellation of an asynchronous operation.
    OperationCancel,
}

impl Method {
    /// The stable wire spelling of this method.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Hello => "hello",
            Self::Catalog => "catalog",
            Self::Describe => "describe",
            Self::Schema => "schema",
            Self::Activate => "activate",
            Self::Deactivate => "deactivate",
            Self::Health => "health",
            Self::Subscribe => "subscribe",
            Self::OpenSession => "open_session",
            Self::CloseSession => "close_session",
            Self::Probe => "probe",
            Self::View => "view",
            Self::Invoke => "invoke",
            Self::Validate => "validate",
            Self::Plan => "plan",
            Self::Refresh => "refresh",
            Self::Apply => "apply",
            Self::TransactionGet => "transaction_get",
            Self::TransactionList => "transaction_list",
            Self::Confirm => "confirm",
            Self::Rollback => "rollback",
            Self::OperationGet => "operation_get",
            Self::OperationList => "operation_list",
            Self::OperationCancel => "operation_cancel",
        }
    }
}

impl fmt::Display for Method {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// A request envelope carrying a correlation id, method and JSON object parameters.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RequestEnvelope {
    /// Protocol family name, always [`PROTOCOL_NAME`] on valid messages.
    pub protocol: String,
    /// Selected protocol version.
    pub version: ProtocolVersion,
    /// Caller-chosen correlation id echoed in the response.
    pub id: String,
    /// Requested protocol method.
    pub method: Method,
    /// JSON object parameters for the method.
    pub params: Value,
}

impl RequestEnvelope {
    /// Construct a request at [`ProtocolVersion::CURRENT`].
    pub fn new(id: impl Into<String>, method: Method, params: Value) -> Self {
        Self {
            protocol: PROTOCOL_NAME.to_owned(),
            version: ProtocolVersion::CURRENT,
            id: id.into(),
            method,
            params,
        }
    }
}

/// Response payload discriminated by the envelope's `ok` boolean.
#[derive(Clone, Debug, PartialEq)]
pub enum ResponseBody {
    /// Successful response carrying a JSON result.
    Ok {
        /// Method result.
        result: Value,
    },
    /// Failed response carrying a typed error.
    Error {
        /// Typed error payload.
        error: ProtocolError,
    },
}

/// A response envelope carrying either a success result or a typed error.
#[derive(Clone, Debug, PartialEq)]
pub struct ResponseEnvelope {
    /// Protocol family name, always [`PROTOCOL_NAME`] on valid messages.
    pub protocol: String,
    /// Selected protocol version.
    pub version: ProtocolVersion,
    /// Correlation id copied from the request.
    pub id: String,
    /// Success result or typed error payload.
    pub body: ResponseBody,
}

impl ResponseEnvelope {
    /// Construct a successful response at [`ProtocolVersion::CURRENT`].
    pub fn success(id: impl Into<String>, result: Value) -> Self {
        Self {
            protocol: PROTOCOL_NAME.to_owned(),
            version: ProtocolVersion::CURRENT,
            id: id.into(),
            body: ResponseBody::Ok { result },
        }
    }

    /// Construct an error response at [`ProtocolVersion::CURRENT`].
    pub fn failure(id: impl Into<String>, error: ProtocolError) -> Self {
        Self {
            protocol: PROTOCOL_NAME.to_owned(),
            version: ProtocolVersion::CURRENT,
            id: id.into(),
            body: ResponseBody::Error { error },
        }
    }

    /// Return the success result when this response succeeded.
    pub fn result(&self) -> Option<&Value> {
        match &self.body {
            ResponseBody::Ok { result } => Some(result),
            ResponseBody::Error { .. } => None,
        }
    }

    /// Return the error when this response failed.
    pub fn error(&self) -> Option<&ProtocolError> {
        match &self.body {
            ResponseBody::Ok { .. } => None,
            ResponseBody::Error { error } => Some(error),
        }
    }
}

impl Serialize for ResponseEnvelope {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        let mut state = serializer.serialize_struct("ResponseEnvelope", 5)?;
        state.serialize_field("protocol", &self.protocol)?;
        state.serialize_field("version", &self.version)?;
        state.serialize_field("id", &self.id)?;
        match &self.body {
            ResponseBody::Ok { result } => {
                state.serialize_field("ok", &true)?;
                state.serialize_field("result", result)?;
            }
            ResponseBody::Error { error } => {
                state.serialize_field("ok", &false)?;
                state.serialize_field("error", error)?;
            }
        }
        state.end()
    }
}

#[derive(Deserialize)]
struct RawResponse {
    protocol: String,
    version: ProtocolVersion,
    id: String,
    ok: bool,
    #[serde(default)]
    result: Option<Value>,
    #[serde(default)]
    error: Option<ProtocolError>,
}

impl<'de> Deserialize<'de> for ResponseEnvelope {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let raw = RawResponse::deserialize(deserializer)?;
        let body = if raw.ok {
            if raw.error.is_some() {
                return Err(D::Error::custom("ok=true response cannot carry error"));
            }
            let result = raw
                .result
                .ok_or_else(|| D::Error::custom("ok=true response requires result"))?;
            ResponseBody::Ok { result }
        } else {
            if raw.result.is_some() {
                return Err(D::Error::custom("ok=false response cannot carry result"));
            }
            let error = raw
                .error
                .ok_or_else(|| D::Error::custom("ok=false response requires error"))?;
            ResponseBody::Error { error }
        };
        Ok(Self {
            protocol: raw.protocol,
            version: raw.version,
            id: raw.id,
            body,
        })
    }
}

/// A parsed protocol message: either a request or a response.
#[derive(Clone, Debug, PartialEq)]
pub enum Message {
    /// A request envelope.
    Request(RequestEnvelope),
    /// A response envelope.
    Response(ResponseEnvelope),
}

impl Message {
    /// Protocol family carried by this message.
    pub fn protocol(&self) -> &str {
        match self {
            Self::Request(request) => &request.protocol,
            Self::Response(response) => &response.protocol,
        }
    }

    /// Protocol version carried by this message.
    pub fn version(&self) -> ProtocolVersion {
        match self {
            Self::Request(request) => request.version,
            Self::Response(response) => response.version,
        }
    }

    /// Correlation id carried by this message.
    pub fn id(&self) -> &str {
        match self {
            Self::Request(request) => &request.id,
            Self::Response(response) => &response.id,
        }
    }

    /// Validate the protocol name and version against a supported range.
    pub fn validate_version(&self, supported: &ProtocolRange) -> Result<(), ProtocolError> {
        if self.protocol() != PROTOCOL_NAME {
            return Err(ProtocolError::new(
                ErrorCode::Proto,
                format!("unsupported protocol family `{}`", self.protocol()),
            ));
        }
        supported.validate()?;
        if !supported.contains(self.version()) {
            return Err(version_mismatch(
                format!("{}..{}", supported.min, supported.max),
                self.version().to_string(),
            ));
        }
        Ok(())
    }

    /// Validate the protocol name and require the exact negotiated version.
    pub fn validate_negotiated(&self, negotiated: ProtocolVersion) -> Result<(), ProtocolError> {
        if self.protocol() != PROTOCOL_NAME {
            return Err(ProtocolError::new(
                ErrorCode::Proto,
                format!("unsupported protocol family `{}`", self.protocol()),
            ));
        }
        if self.version() != negotiated {
            return Err(version_mismatch(
                negotiated.to_string(),
                self.version().to_string(),
            ));
        }
        Ok(())
    }

    /// Parse and validate a message against a supported protocol range.
    ///
    /// The protocol family and version are checked before the body is decoded, so an incompatible
    /// version carrying unknown required fields is rejected with [`ErrorCode::Proto`]. Unknown
    /// optional fields are ignored by the body decoders for minor-version compatibility.
    pub fn parse(input: &str, supported: &ProtocolRange) -> Result<Self, ProtocolError> {
        supported.validate()?;
        parse_with(input, |version| {
            if !supported.contains(version) {
                return Err(version_mismatch(
                    format!("{}..{}", supported.min, supported.max),
                    version.to_string(),
                ));
            }
            Ok(())
        })
    }

    /// Parse and require the exact negotiated protocol version.
    pub fn parse_negotiated(
        input: &str,
        negotiated: ProtocolVersion,
    ) -> Result<Self, ProtocolError> {
        parse_with(input, |version| {
            if version != negotiated {
                return Err(version_mismatch(
                    negotiated.to_string(),
                    version.to_string(),
                ));
            }
            Ok(())
        })
    }

    /// Parse using the version range implemented by this crate.
    pub fn from_json(input: &str) -> Result<Self, ProtocolError> {
        Self::parse(input, &ProtocolRange::CURRENT)
    }

    /// Serialize this message as compact UTF-8 JSON.
    pub fn to_json(&self) -> Result<String, ProtocolError> {
        match self {
            Self::Request(request) => serde_json::to_string(request),
            Self::Response(response) => serde_json::to_string(response),
        }
        .map_err(|error| ProtocolError::new(ErrorCode::Usage, error.to_string()))
    }
}

fn usage(message: impl Into<String>) -> ProtocolError {
    ProtocolError::new(ErrorCode::Usage, message)
}

fn version_mismatch(expected: String, current: String) -> ProtocolError {
    ProtocolError::new(
        ErrorCode::Proto,
        format!("protocol version mismatch: expected {expected}, got {current}"),
    )
    .with_details(serde_json::json!({
        "expected": expected,
        "current": current,
    }))
}

fn parse_with<F>(input: &str, check_version: F) -> Result<Message, ProtocolError>
where
    F: FnOnce(ProtocolVersion) -> Result<(), ProtocolError>,
{
    let value: Value =
        serde_json::from_str(input).map_err(|error| usage(format!("invalid JSON: {error}")))?;
    let object = value
        .as_object()
        .ok_or_else(|| usage("protocol envelope must be a JSON object"))?;

    let protocol = object
        .get("protocol")
        .and_then(Value::as_str)
        .ok_or_else(|| usage("missing required string field `protocol`"))?;
    if protocol != PROTOCOL_NAME {
        return Err(ProtocolError::new(
            ErrorCode::Proto,
            format!("unsupported protocol family `{protocol}`"),
        ));
    }

    let version_value = object
        .get("version")
        .ok_or_else(|| usage("missing required field `version`"))?;
    let version: ProtocolVersion = serde_json::from_value(version_value.clone())
        .map_err(|error| usage(format!("invalid protocol version: {error}")))?;
    check_version(version)?;

    let has_method = object.contains_key("method");
    let has_ok = object.contains_key("ok");
    match (has_method, has_ok) {
        (true, true) => Err(usage("envelope cannot contain both `method` and `ok`")),
        (false, false) => Err(usage("envelope requires `method` or `ok`")),
        (true, false) => {
            let request: RequestEnvelope = serde_json::from_value(value)
                .map_err(|error| usage(format!("invalid request envelope: {error}")))?;
            validate_body_id(&request.id)?;
            if !request.params.is_object() {
                return Err(usage("request `params` must be a JSON object"));
            }
            Ok(Message::Request(request))
        }
        (false, true) => {
            let response: ResponseEnvelope = serde_json::from_value(value)
                .map_err(|error| usage(format!("invalid response envelope: {error}")))?;
            validate_body_id(&response.id)?;
            Ok(Message::Response(response))
        }
    }
}

fn validate_body_id(id: &str) -> Result<(), ProtocolError> {
    if id.is_empty() {
        Err(usage("envelope `id` must not be empty"))
    } else {
        Ok(())
    }
}

impl Serialize for Message {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        match self {
            Self::Request(request) => request.serialize(serializer),
            Self::Response(response) => response.serialize(serializer),
        }
    }
}

#[cfg(test)]
#[path = "envelope_ut.rs"]
mod tests;
