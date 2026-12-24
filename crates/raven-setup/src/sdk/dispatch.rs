// SPDX-License-Identifier: BSD-3-Clause
// Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

//! Capability registration, typed dispatch and protocol request handling.

use std::collections::BTreeMap;

use serde_json::Value;

use crate::catalog::{CapabilityAction, CapabilityDescriptor, SchemaParams, SchemaResult};
use crate::session::{InvokeParams, InvokeResult};
use crate::wire::{
    ErrorCode, FeatureSet, HelloParams, HelloResult, Message, Method, PROTOCOL_NAME, ProtocolError,
    ProtocolRange, RequestEnvelope, ResponseBody, ResponseEnvelope, negotiate,
};

use super::descriptor::validate_capability;
use super::validation::validate_arguments;

/// A typed handler for one registered capability.
pub trait CapabilityHandler {
    /// Validate/handle arguments after schema validation and return the typed invoke result.
    fn handle(&self, arguments: Value) -> Result<InvokeResult, ProtocolError>;
}

impl<F> CapabilityHandler for F
where
    F: Fn(Value) -> Result<InvokeResult, ProtocolError>,
{
    fn handle(&self, arguments: Value) -> Result<InvokeResult, ProtocolError> {
        self(arguments)
    }
}

struct RegisteredCapability {
    descriptor: CapabilityDescriptor,
    handler: Box<dyn CapabilityHandler>,
}

/// Module-side capability registry and request dispatcher.
pub struct Dispatcher {
    protocol_range: ProtocolRange,
    features: FeatureSet,
    capabilities: BTreeMap<String, RegisteredCapability>,
}

impl Dispatcher {
    /// Create a dispatcher for the given local protocol range.
    pub fn new(protocol_range: ProtocolRange) -> Result<Self, ProtocolError> {
        protocol_range.validate()?;
        Ok(Self {
            protocol_range,
            features: FeatureSet::new(),
            capabilities: BTreeMap::new(),
        })
    }

    /// Advertise optional protocol features in `hello`.
    pub fn with_features(mut self, features: FeatureSet) -> Self {
        self.features = features;
        self
    }

    /// Register one capability descriptor and its typed handler.
    pub fn register(
        &mut self,
        descriptor: CapabilityDescriptor,
        handler: impl CapabilityHandler + 'static,
    ) -> Result<(), ProtocolError> {
        validate_capability(&descriptor)?;
        if self.capabilities.contains_key(&descriptor.id) {
            return Err(ProtocolError::new(
                ErrorCode::Conflict,
                format!("capability `{}` is already registered", descriptor.id),
            ));
        }
        self.capabilities.insert(
            descriptor.id.clone(),
            RegisteredCapability {
                descriptor,
                handler: Box::new(handler),
            },
        );
        Ok(())
    }

    /// Return one registered capability's schema and action metadata.
    pub fn schema(&self, capability: &str) -> Result<SchemaResult, ProtocolError> {
        let registered = self.capabilities.get(capability).ok_or_else(|| {
            ProtocolError::new(
                ErrorCode::Unavailable,
                format!("capability `{capability}` is not registered"),
            )
        })?;
        let descriptor = &registered.descriptor;
        Ok(SchemaResult {
            capability: descriptor.id.clone(),
            schema: descriptor.schema.clone(),
            action: Some(CapabilityAction {
                kind: descriptor.kind,
                summary: descriptor.summary.clone(),
                semantics: descriptor.semantics,
                confirmed_commit: descriptor.confirmed_commit.clone(),
            }),
        })
    }

    /// Validate arguments and dispatch one capability invocation.
    pub fn invoke(
        &self,
        capability: &str,
        arguments: &Value,
    ) -> Result<InvokeResult, ProtocolError> {
        let registered = self.capabilities.get(capability).ok_or_else(|| {
            ProtocolError::new(
                ErrorCode::Unavailable,
                format!("capability `{capability}` is not registered"),
            )
        })?;
        validate_arguments(&registered.descriptor.schema, arguments)?;
        registered.handler.handle(arguments.clone())
    }

    /// Handle one request envelope and produce a response envelope.
    pub fn handle_request(&self, request: &RequestEnvelope) -> ResponseEnvelope {
        let result = Message::Request(request.clone())
            .validate_version(&self.protocol_range)
            .and_then(|()| self.dispatch_request(request));
        let body = match result {
            Ok(result) => ResponseBody::Ok { result },
            Err(error) => ResponseBody::Error { error },
        };
        ResponseEnvelope {
            protocol: PROTOCOL_NAME.to_owned(),
            version: request.version,
            id: request.id.clone(),
            body,
        }
    }

    fn dispatch_request(&self, request: &RequestEnvelope) -> Result<Value, ProtocolError> {
        let value = match request.method {
            Method::Hello => {
                let params: HelloParams = parse_params(&request.params, "hello")?;
                let protocol = negotiate(&self.protocol_range, &params.protocol_range)?;
                let features = if self.features.is_empty() {
                    None
                } else {
                    Some(self.features.clone())
                };
                to_value(
                    HelloResult {
                        protocol,
                        features,
                        server: "raven-setup-sdk".to_owned(),
                    },
                    "hello result",
                )?
            }
            Method::Schema => {
                let params: SchemaParams = parse_params(&request.params, "schema")?;
                to_value(self.schema(&params.capability)?, "schema result")?
            }
            Method::Invoke => {
                let params: InvokeParams = parse_params(&request.params, "invoke")?;
                to_value(
                    self.invoke(&params.capability, &params.arguments)?,
                    "invoke result",
                )?
            }
            method => {
                return Err(ProtocolError::new(
                    ErrorCode::Usage,
                    format!("unsupported SDK method `{}`", method.as_str()),
                ));
            }
        };
        Ok(value)
    }
}

fn parse_params<T: serde::de::DeserializeOwned>(
    params: &Value,
    method: &str,
) -> Result<T, ProtocolError> {
    serde_json::from_value(params.clone()).map_err(|error| {
        ProtocolError::new(
            ErrorCode::Usage,
            format!("invalid `{method}` parameters: {error}"),
        )
    })
}

fn to_value<T: serde::Serialize>(value: T, label: &str) -> Result<Value, ProtocolError> {
    serde_json::to_value(value).map_err(|error| {
        ProtocolError::new(
            ErrorCode::Usage,
            format!("failed to serialize {label}: {error}"),
        )
    })
}

#[cfg(test)]
#[path = "dispatch_ut.rs"]
mod tests;
