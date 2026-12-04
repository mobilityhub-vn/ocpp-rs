//! Encode and decode OCPP-J frames with typed errors.
//!
//! [`Message`] itself serializes to and from the OCPP-J array form with
//! `serde_json`. [`MessageSerializer`] adds what a transport needs around
//! that: a per-version size limit, and decoding failures reported as
//! [`OcppError`] values (`Json` for text that is not JSON, `InvalidMessageType`
//! for an unknown MessageTypeId, `ProtocolViolation` for an unknown CALLERROR
//! code) rather than as a `serde_json` error.

use crate::OcppAction;
use ocpp_types::{Message, OcppError, OcppResult, OcppVersion, RawMessage};

use serde_json::Value;
use std::collections::HashMap;

/// Encoder and decoder for OCPP-J frames, with a size limit per OCPP version.
pub struct MessageSerializer {
    version_rules: HashMap<OcppVersion, SerializationRules>,
}

/// The limits [`MessageSerializer`] applies to one OCPP version.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct SerializationRules {
    /// Maximum frame size in bytes, checked on encode and on decode.
    pub max_message_size: usize,
}

/// Date/time format options for [`format::format_timestamp`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum DateTimeFormat {
    /// RFC 3339 format (ISO 8601)
    Rfc3339,
    /// Custom format string
    Custom(&'static str),
}

impl SerializationRules {
    /// Rules with the given maximum frame size in bytes.
    pub fn with_max_message_size(max_message_size: usize) -> Self {
        Self { max_message_size }
    }
}

impl Default for SerializationRules {
    /// A 64 KiB frame limit.
    fn default() -> Self {
        Self {
            max_message_size: 65536,
        }
    }
}

impl MessageSerializer {
    /// A serializer with a 64 KiB frame limit for OCPP 1.6J and 128 KiB for
    /// OCPP 2.0.1.
    pub fn new() -> Self {
        let mut version_rules = HashMap::new();
        version_rules.insert(
            OcppVersion::V16J,
            SerializationRules::with_max_message_size(65536),
        );
        version_rules.insert(
            OcppVersion::V201,
            SerializationRules::with_max_message_size(131072),
        );
        Self { version_rules }
    }

    /// Replace the rules for `version`.
    pub fn set_version_rules(&mut self, version: OcppVersion, rules: SerializationRules) {
        self.version_rules.insert(version, rules);
    }

    /// The rules applied to `version`.
    pub fn rules(&self, version: OcppVersion) -> SerializationRules {
        self.version_rules
            .get(&version)
            .cloned()
            .unwrap_or_default()
    }

    /// Encode a frame as OCPP-J text, refusing one over the version's size limit.
    pub fn serialize_message(&self, message: &Message, version: OcppVersion) -> OcppResult<String> {
        let rules = self.rules(version);
        let json_str = serde_json::to_string(message).map_err(|e| OcppError::Json {
            message: e.to_string(),
        })?;
        if json_str.len() > rules.max_message_size {
            return Err(OcppError::ValidationError {
                message: format!(
                    "Message size {} exceeds maximum allowed size {}",
                    json_str.len(),
                    rules.max_message_size
                ),
            });
        }
        Ok(json_str)
    }

    /// Decode OCPP-J text, refusing a frame over the version's size limit.
    pub fn deserialize_message(&self, json_str: &str, version: OcppVersion) -> OcppResult<Message> {
        let rules = self.rules(version);
        if json_str.len() > rules.max_message_size {
            return Err(OcppError::ValidationError {
                message: format!(
                    "Message size {} exceeds maximum allowed size {}",
                    json_str.len(),
                    rules.max_message_size
                ),
            });
        }
        let raw: RawMessage = serde_json::from_str(json_str).map_err(|e| OcppError::Json {
            message: e.to_string(),
        })?;
        raw.into_message()
    }

    /// Serialize an action payload to a JSON value.
    pub fn serialize_payload<T: OcppAction>(&self, payload: &T) -> OcppResult<Value> {
        serde_json::to_value(payload).map_err(|e| OcppError::Json {
            message: e.to_string(),
        })
    }

    /// Deserialize an action payload from a JSON value.
    pub fn deserialize_payload<T: OcppAction>(&self, value: &Value) -> OcppResult<T> {
        serde_json::from_value(value.clone()).map_err(|e| OcppError::Json {
            message: e.to_string(),
        })
    }
}

impl Default for MessageSerializer {
    fn default() -> Self {
        Self::new()
    }
}

/// Utilities for working with OCPP message formats
pub mod format {
    use super::*;

    /// Format a timestamp according to OCPP requirements
    pub fn format_timestamp(
        timestamp: chrono::DateTime<chrono::Utc>,
        format: DateTimeFormat,
    ) -> String {
        match format {
            DateTimeFormat::Rfc3339 => timestamp.to_rfc3339(),
            DateTimeFormat::Custom(fmt) => timestamp.format(fmt).to_string(),
        }
    }

    /// Parse a timestamp from string according to OCPP requirements
    pub fn parse_timestamp(timestamp_str: &str) -> OcppResult<chrono::DateTime<chrono::Utc>> {
        chrono::DateTime::parse_from_rfc3339(timestamp_str)
            .map(|dt| dt.with_timezone(&chrono::Utc))
            .map_err(|e| OcppError::ValidationError {
                message: format!("Invalid timestamp format: {}", e),
            })
    }

    /// Validate JSON structure for OCPP message
    pub fn validate_json_structure(json_value: &Value) -> OcppResult<()> {
        // Must be an array
        if !json_value.is_array() {
            return Err(OcppError::ProtocolViolation {
                message: "OCPP message must be a JSON array".to_string(),
            });
        }

        let array = json_value.as_array().unwrap();

        // Must have at least 3 elements
        if array.len() < 3 {
            return Err(OcppError::ProtocolViolation {
                message: "OCPP message array must have at least 3 elements".to_string(),
            });
        }

        // First element must be message type (number)
        if !array[0].is_number() {
            return Err(OcppError::ProtocolViolation {
                message: "First element must be message type number".to_string(),
            });
        }

        // Compared as the full integer: a cast to `u8` would read 258 as 2.
        let msg_type = array[0].as_u64();
        if !matches!(msg_type, Some(2..=4)) {
            return Err(OcppError::ProtocolViolation {
                message: format!("Invalid message type: {}", array[0]),
            });
        }

        // Second element must be unique ID (string)
        if !array[1].is_string() {
            return Err(OcppError::ProtocolViolation {
                message: "Second element must be unique ID string".to_string(),
            });
        }

        // Validate based on message type
        match msg_type {
            Some(2) => validate_call_structure(array)?,
            Some(3) => validate_call_result_structure(array)?,
            _ => validate_call_error_structure(array)?,
        }

        Ok(())
    }

    fn validate_call_structure(array: &[Value]) -> OcppResult<()> {
        if array.len() != 4 {
            return Err(OcppError::ProtocolViolation {
                message: "Call message must have exactly 4 elements".to_string(),
            });
        }

        // Third element must be action (string)
        if !array[2].is_string() {
            return Err(OcppError::ProtocolViolation {
                message: "Third element must be action string".to_string(),
            });
        }

        // Fourth element must be payload (object)
        if !array[3].is_object() {
            return Err(OcppError::ProtocolViolation {
                message: "Fourth element must be payload object".to_string(),
            });
        }

        Ok(())
    }

    fn validate_call_result_structure(array: &[Value]) -> OcppResult<()> {
        if array.len() != 3 {
            return Err(OcppError::ProtocolViolation {
                message: "CallResult message must have exactly 3 elements".to_string(),
            });
        }

        // Third element must be payload (object)
        if !array[2].is_object() {
            return Err(OcppError::ProtocolViolation {
                message: "Third element must be payload object".to_string(),
            });
        }

        Ok(())
    }

    fn validate_call_error_structure(array: &[Value]) -> OcppResult<()> {
        if array.len() != 5 {
            return Err(OcppError::ProtocolViolation {
                message: "CallError message must have exactly 5 elements".to_string(),
            });
        }

        // Third element must be error code (string)
        if !array[2].is_string() {
            return Err(OcppError::ProtocolViolation {
                message: "Third element must be error code string".to_string(),
            });
        }

        // Fourth element must be error description (string)
        if !array[3].is_string() {
            return Err(OcppError::ProtocolViolation {
                message: "Fourth element must be error description string".to_string(),
            });
        }

        // Fifth element must be error details (object)
        if !array[4].is_object() {
            return Err(OcppError::ProtocolViolation {
                message: "Fifth element must be error details object".to_string(),
            });
        }

        Ok(())
    }
}

/// Pretty printing utilities for debugging
pub mod pretty {
    use super::*;

    /// Pretty print a message for debugging
    pub fn print_message(message: &Message) -> String {
        match serde_json::to_string_pretty(message) {
            Ok(json) => json,
            Err(_) => format!("{:?}", message),
        }
    }

    /// Format message summary for logging
    pub fn format_message_summary(message: &Message) -> String {
        match message {
            Message::Call(call) => {
                format!("CALL [{}] {}", call.unique_id, call.action)
            }
            Message::CallResult(result) => {
                format!("CALL_RESULT [{}]", result.unique_id)
            }
            Message::CallError(error) => {
                format!(
                    "CALL_ERROR [{}] {}: {}",
                    error.unique_id, error.error_code, error.error_description
                )
            }
            other => other.to_string(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ocpp_types::{CallErrorCode, CallErrorMessage, CallMessage, CallResultMessage};
    use serde_json::json;

    #[test]
    fn test_message_serializer_creation() {
        let serializer = MessageSerializer::new();
        assert_eq!(serializer.rules(OcppVersion::V16J).max_message_size, 65536);
        assert_eq!(serializer.rules(OcppVersion::V201).max_message_size, 131072);
    }

    #[test]
    fn test_serialize_call_message() {
        let serializer = MessageSerializer::new();
        let call = CallMessage::new("Heartbeat".to_string(), json!({})).unwrap();
        let message = Message::Call(call);

        let serialized = serializer
            .serialize_message(&message, OcppVersion::V16J)
            .unwrap();
        assert!(serialized.contains("Heartbeat"));
        assert!(serialized.starts_with('['));
        assert!(serialized.ends_with(']'));
    }

    #[test]
    fn test_serialize_call_result_message() {
        let serializer = MessageSerializer::new();
        let result = CallResultMessage::new(
            "test-id".to_string(),
            json!({"currentTime": "2024-01-01T00:00:00Z"}),
        )
        .unwrap();
        let message = Message::CallResult(result);

        let serialized = serializer
            .serialize_message(&message, OcppVersion::V16J)
            .unwrap();
        assert!(serialized.contains("test-id"));
        assert!(serialized.contains("currentTime"));
    }

    #[test]
    fn test_serialize_call_error_message() {
        let serializer = MessageSerializer::new();
        let error = CallErrorMessage::new(
            "test-id".to_string(),
            CallErrorCode::InternalError,
            "Test error".to_string(),
            None,
        );
        let message = Message::CallError(error);

        let serialized = serializer
            .serialize_message(&message, OcppVersion::V16J)
            .unwrap();
        assert!(serialized.contains("test-id"));
        assert!(serialized.contains("InternalError"));
        assert!(serialized.contains("Test error"));
    }

    #[test]
    fn test_deserialize_message() {
        let serializer = MessageSerializer::new();
        let json_str = r#"[2, "test-id", "Heartbeat", {}]"#;

        let message = serializer
            .deserialize_message(json_str, OcppVersion::V16J)
            .unwrap();

        match message {
            Message::Call(call) => {
                assert_eq!(call.unique_id, "test-id");
                assert_eq!(call.action, "Heartbeat");
            }
            _ => panic!("Expected Call message"),
        }
    }

    #[test]
    fn test_message_size_validation() {
        let rules = SerializationRules::with_max_message_size(10);

        let mut serializer = MessageSerializer::new();
        serializer.set_version_rules(OcppVersion::V201, rules);

        let call = CallMessage::new(
            "VeryLongActionNameThatExceedsLimit".to_string(),
            json!({"veryLongFieldName": "veryLongValue"}),
        )
        .unwrap();
        let message = Message::Call(call);

        let result = serializer.serialize_message(&message, OcppVersion::V201);
        assert!(result.is_err());
        // The other version keeps its own limit.
        assert!(serializer
            .serialize_message(&message, OcppVersion::V16J)
            .is_ok());
    }

    #[test]
    fn test_json_validation() {
        // Valid Call message
        let valid_call = json!([2, "test-id", "Action", {}]);
        assert!(format::validate_json_structure(&valid_call).is_ok());

        // Valid CallResult message
        let valid_result = json!([3, "test-id", {}]);
        assert!(format::validate_json_structure(&valid_result).is_ok());

        // Valid CallError message
        let valid_error = json!([4, "test-id", "InternalError", "Error description", {}]);
        assert!(format::validate_json_structure(&valid_error).is_ok());

        // Invalid: not an array
        let invalid_not_array = json!({"not": "array"});
        assert!(format::validate_json_structure(&invalid_not_array).is_err());

        // Invalid: too few elements
        let invalid_short = json!([2, "test-id"]);
        assert!(format::validate_json_structure(&invalid_short).is_err());

        // Invalid: wrong message type
        let invalid_msg_type = json!([1, "test-id", "Action", {}]);
        assert!(format::validate_json_structure(&invalid_msg_type).is_err());

        // Invalid: a type id that only truncates to 2 (258 = 0x102), and a
        // non-integer one
        let truncated_msg_type = json!([258, "test-id", "Action", {}]);
        assert!(format::validate_json_structure(&truncated_msg_type).is_err());
        let fractional_msg_type = json!([2.5, "test-id", "Action", {}]);
        assert!(format::validate_json_structure(&fractional_msg_type).is_err());

        // Invalid: unique ID not string
        let invalid_id = json!([2, 123, "Action", {}]);
        assert!(format::validate_json_structure(&invalid_id).is_err());
    }

    #[test]
    fn test_timestamp_formatting() {
        let timestamp = chrono::DateTime::from_timestamp(1640995200, 0).unwrap();

        let rfc3339 = format::format_timestamp(timestamp, DateTimeFormat::Rfc3339);
        assert!(rfc3339.contains("2022-01-01"));

        let parsed = format::parse_timestamp(&rfc3339).unwrap();
        assert_eq!(parsed.timestamp(), timestamp.timestamp());
    }

    #[test]
    fn test_pretty_printing() {
        let call = CallMessage::new("Test".to_string(), json!({})).unwrap();
        let message = Message::Call(call);

        let pretty = pretty::print_message(&message);
        assert!(!pretty.is_empty());

        let summary = pretty::format_message_summary(&message);
        assert!(summary.contains("CALL"));
        assert!(summary.contains("Test"));
    }
}
