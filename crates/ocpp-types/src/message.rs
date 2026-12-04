//! Message envelope types for OCPP protocol

use crate::{CallErrorCode, MessageType, OcppError, OcppResult};
use serde::de::Error as _;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;
use uuid::Uuid;

/// OCPP message envelope that wraps all message types.
///
/// Serializes as the OCPP-J RPC frame: a JSON **array** whose first element is
/// the MessageTypeId (OCPP-J 1.6 section 4.1.3, OCPP 2.0.1 part 4 section 4.1):
///
/// | Frame | Wire form |
/// |---|---|
/// | CALL | `[2, "<uniqueId>", "<Action>", {payload}]` |
/// | CALLRESULT | `[3, "<uniqueId>", {payload}]` |
/// | CALLERROR | `[4, "<uniqueId>", "<errorCode>", "<errorDescription>", {errorDetails}]` |
///
/// Deserialization dispatches on the MessageTypeId, so a CALLERROR is never
/// misread as a CALL though both carry strings at the same positions
/// (Issue #321). Anything that is not such an array is refused.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum Message {
    /// Call message (request)
    Call(CallMessage),
    /// CallResult message (successful response)
    CallResult(CallResultMessage),
    /// CallError message (error response)
    CallError(CallErrorMessage),
}

impl Serialize for Message {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Message::Call(msg) => msg.serialize(serializer),
            Message::CallResult(msg) => msg.serialize(serializer),
            Message::CallError(msg) => msg.serialize(serializer),
        }
    }
}

impl<'de> Deserialize<'de> for Message {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        // Buffer the frame, then dispatch on the MessageTypeId. JSON (the only
        // wire format for OCPP-J) is self-describing, so buffering is sound.
        let value = Value::deserialize(deserializer)?;
        match frame_type_id(&value) {
            Some(2) => serde_json::from_value(value)
                .map(Message::Call)
                .map_err(D::Error::custom),
            Some(3) => serde_json::from_value(value)
                .map(Message::CallResult)
                .map_err(D::Error::custom),
            Some(4) => serde_json::from_value(value)
                .map(Message::CallError)
                .map_err(D::Error::custom),
            Some(other) => Err(D::Error::custom(format!(
                "OCPP-J frame: unsupported MessageTypeId {other} (expected 2, 3 or 4)"
            ))),
            None => Err(D::Error::custom(
                "OCPP-J frame: expected a JSON array starting with a MessageTypeId",
            )),
        }
    }
}

/// The MessageTypeId of an OCPP-J frame: the integer that starts the array.
fn frame_type_id(value: &Value) -> Option<u64> {
    value.as_array()?.first()?.as_u64()
}

/// Split an OCPP-J frame into its elements after checking its MessageTypeId and
/// its length (`min..=max` elements).
fn frame_elements<E: serde::de::Error>(
    value: Value,
    kind: &str,
    type_id: u8,
    min: usize,
    max: usize,
) -> Result<Vec<Value>, E> {
    let Value::Array(elements) = value else {
        return Err(E::custom(format!("{kind} frame: expected a JSON array")));
    };
    if elements.first().and_then(Value::as_u64) != Some(u64::from(type_id)) {
        return Err(E::custom(format!(
            "{kind} frame: MessageTypeId must be {type_id}"
        )));
    }
    if !(min..=max).contains(&elements.len()) {
        return Err(E::custom(format!(
            "{kind} frame: expected {}, got {} elements",
            if min == max {
                format!("{max} elements")
            } else {
                format!("{min} to {max} elements")
            },
            elements.len()
        )));
    }
    Ok(elements)
}

fn frame_string<E: serde::de::Error>(element: Value, kind: &str, what: &str) -> Result<String, E> {
    match element {
        Value::String(text) => Ok(text),
        other => Err(E::custom(format!(
            "{kind} frame: {what} must be a string, got {other}"
        ))),
    }
}

/// Human-readable frame representation, faithfully adapting the
/// mobilityhouse/ocpp reference's `Call`/`CallResult`/`CallError` `__repr__`
/// (`ocpp/messages.py`) — the `<Kind - field=…, …>` envelope its
/// `test_messages.py` representation tests pin. Delegates to the active
/// variant, so `format!("{message}")` renders whichever frame it holds.
///
/// See the per-variant `Display` impls below for the two faithful-adaptation
/// divergences from the Python `repr`: the payload is rendered as **compact
/// JSON** (Rust payloads are `serde_json::Value`, not Python dicts), and the
/// `CallResult` envelope omits `action` (the OCPP `[3, unique_id, payload]`
/// wire frame carries none — unlike the reference's in-memory `CallResult`
/// attribute).
impl std::fmt::Display for Message {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Message::Call(msg) => msg.fmt(f),
            Message::CallResult(msg) => msg.fmt(f),
            Message::CallError(msg) => msg.fmt(f),
        }
    }
}

impl Message {
    /// Get the message type
    pub fn message_type(&self) -> MessageType {
        match self {
            Message::Call(_) => MessageType::Call,
            Message::CallResult(_) => MessageType::CallResult,
            Message::CallError(_) => MessageType::CallError,
        }
    }

    /// Get the unique message ID
    pub fn unique_id(&self) -> &str {
        match self {
            Message::Call(msg) => &msg.unique_id,
            Message::CallResult(msg) => &msg.unique_id,
            Message::CallError(msg) => &msg.unique_id,
        }
    }

    /// Create a new Call message
    pub fn call<T>(action: String, payload: T) -> OcppResult<Self>
    where
        T: Serialize,
    {
        Ok(Message::Call(CallMessage {
            message_type: MessageType::Call,
            unique_id: Uuid::new_v4().to_string(),
            action,
            payload: serde_json::to_value(payload)?,
        }))
    }

    /// Create a CallResult message in response to a Call
    pub fn call_result<T>(unique_id: String, payload: T) -> OcppResult<Self>
    where
        T: Serialize,
    {
        Ok(Message::CallResult(CallResultMessage {
            message_type: MessageType::CallResult,
            unique_id,
            payload: serde_json::to_value(payload)?,
        }))
    }

    /// Create a CallError message in response to a Call
    pub fn call_error(
        unique_id: String,
        error_code: CallErrorCode,
        error_description: String,
        error_details: Option<serde_json::Value>,
    ) -> Self {
        Message::CallError(CallErrorMessage {
            message_type: MessageType::CallError,
            unique_id,
            error_code,
            error_description,
            error_details: error_details.unwrap_or(serde_json::Value::Object(Default::default())),
        })
    }
}

/// OCPP Call message (request). On the wire: `[2, "<uniqueId>", "<Action>", {payload}]`.
#[derive(Debug, Clone, PartialEq)]
pub struct CallMessage {
    /// Message type identifier (always 2 for Call)
    pub message_type: MessageType,
    /// Unique message identifier
    pub unique_id: String,
    /// Action name (e.g., "Authorize", "StartTransaction")
    pub action: String,
    /// Message payload
    pub payload: serde_json::Value,
}

impl Serialize for CallMessage {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        (
            u8::from(MessageType::Call),
            &self.unique_id,
            &self.action,
            &self.payload,
        )
            .serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for CallMessage {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let mut it =
            frame_elements::<D::Error>(Value::deserialize(deserializer)?, "CALL", 2, 4, 4)?
                .into_iter()
                .skip(1);
        let unique_id =
            frame_string::<D::Error>(it.next().unwrap_or_default(), "CALL", "uniqueId")?;
        let action = frame_string::<D::Error>(it.next().unwrap_or_default(), "CALL", "action")?;
        Ok(CallMessage {
            message_type: MessageType::Call,
            unique_id,
            action,
            payload: it.next().unwrap_or_default(),
        })
    }
}

impl CallMessage {
    /// Create a new Call message
    pub fn new<T>(action: String, payload: T) -> OcppResult<Self>
    where
        T: Serialize,
    {
        Ok(CallMessage {
            message_type: MessageType::Call,
            unique_id: Uuid::new_v4().to_string(),
            action,
            payload: serde_json::to_value(payload)?,
        })
    }

    /// Create a new Call message with a caller-supplied `unique_id`, used verbatim.
    ///
    /// Unlike [`CallMessage::new`] — which mints a fresh UUIDv4 — this preserves
    /// the caller's id exactly as given, so the caller can correlate the
    /// CALLRESULT it will later receive against an id it already owns (e.g. a job
    /// id from its own queue). Mirrors the caller-supplied branch of the
    /// mobilityhouse/ocpp reference's `ChargePoint.call(unique_id=…)`
    /// (`ocpp/charge_point.py`), where `unique_id = unique_id if unique_id is not
    /// None else str(self._unique_id_generator())`.
    ///
    /// The id is used exactly as passed — no normalization or truncation. The
    /// schema-level `maxLength: 36` bound on message ids is enforced at the
    /// wire/framing (schema-validation) layer, as elsewhere, not here.
    pub fn with_id<T>(unique_id: String, action: String, payload: T) -> OcppResult<Self>
    where
        T: Serialize,
    {
        Ok(CallMessage {
            message_type: MessageType::Call,
            unique_id,
            action,
            payload: serde_json::to_value(payload)?,
        })
    }

    /// Extract the payload as a specific type
    pub fn payload_as<T>(&self) -> OcppResult<T>
    where
        T: for<'de> Deserialize<'de>,
    {
        Ok(serde_json::from_value(self.payload.clone())?)
    }
}

/// Human-readable CALL frame, adapting the reference's
/// `Call.__repr__` — `<Call - unique_id=…, action=…, payload=…>`
/// ([`ocpp/messages.py`](https://github.com/mobilityhouse/ocpp/blob/master/ocpp/messages.py),
/// pinned by `test_messages.py::test_call_representation`).
///
/// Faithful-adaptation divergence: the payload is a [`serde_json::Value`], so
/// it renders as **compact JSON** (`{}`, `{"idTag":"T1"}`) via `Value`'s own
/// `Display`, not the reference's Python dict-repr (`{'idTag': 'T1'}`).
impl std::fmt::Display for CallMessage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "<Call - unique_id={}, action={}, payload={}>",
            self.unique_id, self.action, self.payload
        )
    }
}

/// OCPP CallResult message (successful response). On the wire:
/// `[3, "<uniqueId>", {payload}]`.
#[derive(Debug, Clone, PartialEq)]
pub struct CallResultMessage {
    /// Message type identifier (always 3 for CallResult)
    pub message_type: MessageType,
    /// Unique message identifier (same as corresponding Call)
    pub unique_id: String,
    /// Response payload
    pub payload: serde_json::Value,
}

impl Serialize for CallResultMessage {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        (
            u8::from(MessageType::CallResult),
            &self.unique_id,
            &self.payload,
        )
            .serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for CallResultMessage {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let mut it =
            frame_elements::<D::Error>(Value::deserialize(deserializer)?, "CALLRESULT", 3, 3, 3)?
                .into_iter()
                .skip(1);
        let unique_id =
            frame_string::<D::Error>(it.next().unwrap_or_default(), "CALLRESULT", "uniqueId")?;
        Ok(CallResultMessage {
            message_type: MessageType::CallResult,
            unique_id,
            payload: it.next().unwrap_or_default(),
        })
    }
}

impl CallResultMessage {
    /// Create a new CallResult message
    pub fn new<T>(unique_id: String, payload: T) -> OcppResult<Self>
    where
        T: Serialize,
    {
        Ok(CallResultMessage {
            message_type: MessageType::CallResult,
            unique_id,
            payload: serde_json::to_value(payload)?,
        })
    }

    /// Extract the payload as a specific type
    pub fn payload_as<T>(&self) -> OcppResult<T>
    where
        T: for<'de> Deserialize<'de>,
    {
        Ok(serde_json::from_value(self.payload.clone())?)
    }
}

/// Human-readable CALLRESULT frame, adapting the reference's
/// `CallResult.__repr__`
/// ([`ocpp/messages.py`](https://github.com/mobilityhouse/ocpp/blob/master/ocpp/messages.py),
/// pinned by `test_messages.py::test_call_result_representation`).
///
/// Two faithful-adaptation divergences from the Python `repr`:
/// - **No `action`.** The OCPP CALLRESULT wire frame is `[3, unique_id,
///   payload]` and carries no action; [`CallResultMessage`] models exactly that
///   and has no `action` field. The reference keeps `action` only as an
///   in-memory attribute on its `CallResult` object (set by the caller that
///   knows which CALL it answers), so rendering it here would mean inventing
///   data the envelope does not hold. The envelope therefore renders
///   `<CallResult - unique_id=…, payload=…>`.
/// - **Compact JSON payload**, as for [`CallMessage`] above (`{"status":
///   "Accepted"}` → `{"status":"Accepted"}`), not Python dict-repr.
impl std::fmt::Display for CallResultMessage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "<CallResult - unique_id={}, payload={}>",
            self.unique_id, self.payload
        )
    }
}

/// OCPP CallError message (error response). On the wire:
/// `[4, "<uniqueId>", "<errorCode>", "<errorDescription>", {errorDetails}]`.
///
/// Decoding accepts a frame without the trailing `errorDetails` (some stations
/// omit it) and reads it as `{}`; an error code outside [`CallErrorCode`] fails
/// the decode (see [`recover_inbound_call_error`] for correlating such a frame).
#[derive(Debug, Clone, PartialEq)]
pub struct CallErrorMessage {
    /// Message type identifier (always 4 for CallError)
    pub message_type: MessageType,
    /// Unique message identifier (same as corresponding Call)
    pub unique_id: String,
    /// Error code
    pub error_code: CallErrorCode,
    /// Human-readable error description
    pub error_description: String,
    /// Additional error details
    pub error_details: serde_json::Value,
}

impl Serialize for CallErrorMessage {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        (
            u8::from(MessageType::CallError),
            &self.unique_id,
            self.error_code.as_str(),
            &self.error_description,
            &self.error_details,
        )
            .serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for CallErrorMessage {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let mut it =
            frame_elements::<D::Error>(Value::deserialize(deserializer)?, "CALLERROR", 4, 4, 5)?
                .into_iter()
                .skip(1);
        let unique_id =
            frame_string::<D::Error>(it.next().unwrap_or_default(), "CALLERROR", "uniqueId")?;
        let error_code =
            CallErrorCode::deserialize(it.next().unwrap_or_default()).map_err(D::Error::custom)?;
        let error_description = frame_string::<D::Error>(
            it.next().unwrap_or_default(),
            "CALLERROR",
            "errorDescription",
        )?;
        Ok(CallErrorMessage {
            message_type: MessageType::CallError,
            unique_id,
            error_code,
            error_description,
            // Missing or `null` details read as the empty object the spec
            // requires.
            error_details: it
                .next()
                .filter(|details| !details.is_null())
                .unwrap_or_else(|| Value::Object(Default::default())),
        })
    }
}

impl CallErrorMessage {
    /// Create a new CallError message
    pub fn new(
        unique_id: String,
        error_code: CallErrorCode,
        error_description: String,
        error_details: Option<serde_json::Value>,
    ) -> Self {
        CallErrorMessage {
            message_type: MessageType::CallError,
            unique_id,
            error_code,
            error_description,
            error_details: error_details.unwrap_or(serde_json::Value::Object(Default::default())),
        }
    }

    /// Create a CallError message whose description defaults to the code's
    /// spec-canonical [`default_description`](CallErrorCode::default_description),
    /// mirroring the reference's `OCPPError(description=None)` fallback in
    /// [`ocpp/exceptions.py`](https://github.com/mobilityhouse/ocpp/blob/master/ocpp/exceptions.py)
    /// (`OCPPError.__init__` sets `description = default_description` when none is
    /// given — pinned by `tests/test_exceptions.py::test_exception_without_error_details`).
    ///
    /// Use this when emitting a CALLERROR carries no case-specific description and
    /// the canonical text is the correct wire value; pass an explicit description
    /// via [`CallErrorMessage::new`] otherwise. Details default to an empty object
    /// exactly as `new` (and the reference's `details or {}`) do.
    pub fn from_code(
        unique_id: String,
        error_code: CallErrorCode,
        error_details: Option<serde_json::Value>,
    ) -> Self {
        let description = error_code.default_description().to_string();
        CallErrorMessage::new(unique_id, error_code, description, error_details)
    }
}

/// Human-readable CALLERROR frame, adapting the reference's
/// `CallError.__repr__` — `<CallError - unique_id=…, error_code=…,
/// error_description=…, error_details=…>`
/// ([`ocpp/messages.py`](https://github.com/mobilityhouse/ocpp/blob/master/ocpp/messages.py),
/// pinned by `test_messages.py::test_call_error_representation`).
///
/// The `error_code` renders as its **wire spelling** (`GenericError`) via
/// [`CallErrorCode::as_str`], matching the reference — not the human `Display`
/// (`Generic error`) used in log/error text elsewhere. `error_details` renders
/// as compact JSON, the same divergence as the other frames.
impl std::fmt::Display for CallErrorMessage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "<CallError - unique_id={}, error_code={}, error_description={}, error_details={}>",
            self.unique_id,
            self.error_code.as_str(),
            self.error_description,
            self.error_details
        )
    }
}

/// Raw OCPP message as received over the wire (array format)
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
#[non_exhaustive]
pub enum RawMessage {
    /// Call message: [2, "unique_id", "action", payload]
    Call(u8, String, String, serde_json::Value),
    /// CallResult message: [3, "unique_id", payload]
    CallResult(u8, String, serde_json::Value),
    /// CallError message: [4, "unique_id", "error_code", "error_description", error_details]
    CallError(u8, String, String, String, serde_json::Value),
}

impl RawMessage {
    /// Convert raw message to typed message
    pub fn into_message(self) -> OcppResult<Message> {
        match self {
            RawMessage::Call(msg_type, unique_id, action, payload) => {
                if msg_type != 2 {
                    return Err(OcppError::InvalidMessageType(msg_type));
                }
                Ok(Message::Call(CallMessage {
                    message_type: MessageType::Call,
                    unique_id,
                    action,
                    payload,
                }))
            }
            RawMessage::CallResult(msg_type, unique_id, payload) => {
                if msg_type != 3 {
                    return Err(OcppError::InvalidMessageType(msg_type));
                }
                Ok(Message::CallResult(CallResultMessage {
                    message_type: MessageType::CallResult,
                    unique_id,
                    payload,
                }))
            }
            RawMessage::CallError(
                msg_type,
                unique_id,
                error_code_str,
                error_description,
                error_details,
            ) => {
                if msg_type != 4 {
                    return Err(OcppError::InvalidMessageType(msg_type));
                }

                let error_code = match error_code_str.as_str() {
                    "NotImplemented" => CallErrorCode::NotImplemented,
                    "NotSupported" => CallErrorCode::NotSupported,
                    "InternalError" => CallErrorCode::InternalError,
                    "ProtocolError" => CallErrorCode::ProtocolError,
                    "SecurityError" => CallErrorCode::SecurityError,
                    "FormationViolation" => CallErrorCode::FormationViolation,
                    "FormatViolation" => CallErrorCode::FormatViolation,
                    "PropertyConstraintViolation" => CallErrorCode::PropertyConstraintViolation,
                    "OccurenceConstraintViolation" => CallErrorCode::OccurenceConstraintViolation,
                    "OccurrenceConstraintViolation" => CallErrorCode::OccurrenceConstraintViolation,
                    "TypeConstraintViolation" => CallErrorCode::TypeConstraintViolation,
                    "GenericError" => CallErrorCode::GenericError,
                    "RpcFrameworkError" => CallErrorCode::RpcFrameworkError,
                    "MessageTypeNotSupported" => CallErrorCode::MessageTypeNotSupported,
                    _ => {
                        return Err(OcppError::ProtocolViolation {
                            message: format!("Unknown error code: {}", error_code_str),
                        })
                    }
                };

                Ok(Message::CallError(CallErrorMessage {
                    message_type: MessageType::CallError,
                    unique_id,
                    error_code,
                    error_description,
                    error_details,
                }))
            }
        }
    }
}

/// Recover an inbound CALLERROR frame that the strict [`Message`]
/// deserialize rejected, so the live transport recv loops can still resolve the
/// correlated pending CALL promptly instead of silently dropping the frame.
///
/// The wire `error_code` is untrusted input from a remote peer: a vendor-specific
/// code, a forward-compat code from a newer OCPP revision, or a buggy/malicious
/// peer can all put a value outside the 12-member [`CallErrorCode`] set on the
/// wire. `Message`'s strict `serde` decode (which routes a `"CALLERROR"` frame
/// through [`CallErrorMessage`]'s `error_code: CallErrorCode`) fails the *whole
/// frame* on such a value. Without this fallback the frame lands in the recv
/// loop's error arm and is dropped, so the outstanding `call()` — keyed by this
/// `unique_id` — is never rejected and blocks until its call-timeout fires,
/// surfacing a misleading [`OcppError::Timeout`] instead of a prompt, correlated
/// error carrying the peer's code + description (issue #381).
///
/// This is the faithful analog of the reference's `CallError.to_exception`
/// ([`ocpp/messages.py`](https://github.com/mobilityhouse/ocpp/blob/master/ocpp/messages.py)):
/// the frame always *unpacks* (its `unique_id` is preserved so the pending call
/// is still resolved — never left dangling, matching `_handle_call_error` in
/// [`ocpp/charge_point.py`](https://github.com/mobilityhouse/ocpp/blob/master/ocpp/charge_point.py)),
/// and only the code→error mapping distinguishes known from unknown: a recognized
/// code yields the typed [`OcppError::CallError`], while an out-of-spec code
/// yields [`OcppError::ProtocolViolation`] — the Rust analog of the reference's
/// `UnknownCallErrorCodeError`. The code mapping is **not** duplicated here;
/// this reuses the #260-hardened [`RawMessage::into_message`] as the single
/// source of truth by reshaping the parsed object into a [`RawMessage::CallError`].
///
/// Returns `None` when `text` is not a CALLERROR array (`[4, ...]`), or carries no string
/// `unique_id`/`error_code` — i.e. there is nothing to correlate — so the caller
/// treats it as an undecodable frame exactly as it did before. `error_description`
/// and `error_details` are best-effort: a peer that omits them still gets its
/// pending call resolved, with the same defaults [`CallErrorMessage::new`] applies.
pub fn recover_inbound_call_error(text: &str) -> Option<(String, OcppError)> {
    let value: serde_json::Value = serde_json::from_str(text).ok()?;
    if frame_type_id(&value) != Some(u64::from(u8::from(MessageType::CallError))) {
        return None;
    }
    let unique_id = value.get(1).and_then(|v| v.as_str())?.to_string();
    let error_code = value.get(2).and_then(|v| v.as_str())?.to_string();
    let error_description = value
        .get(3)
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string();
    let error_details = value
        .get(4)
        .cloned()
        .unwrap_or_else(|| serde_json::Value::Object(Default::default()));

    // Route through the shared tolerant decoder: a known code decodes to
    // `Message::CallError` (→ typed `OcppError::CallError`), an unknown code
    // returns `Err(OcppError::ProtocolViolation { "Unknown error code: …" })`.
    let err = match RawMessage::CallError(
        4,
        unique_id.clone(),
        error_code,
        error_description,
        error_details,
    )
    .into_message()
    {
        Ok(Message::CallError(frame)) => OcppError::from(&frame),
        // `RawMessage::CallError` only ever decodes to `Message::CallError`; any
        // other outcome means the frame is not correlatable as a CALLERROR.
        Ok(_) => return None,
        Err(e) => e,
    };
    Some((unique_id, err))
}

impl From<Message> for RawMessage {
    fn from(message: Message) -> Self {
        match message {
            Message::Call(msg) => RawMessage::Call(2, msg.unique_id, msg.action, msg.payload),
            Message::CallResult(msg) => RawMessage::CallResult(3, msg.unique_id, msg.payload),
            Message::CallError(msg) => RawMessage::CallError(
                4,
                msg.unique_id,
                msg.error_code.as_str().to_string(),
                msg.error_description,
                msg.error_details,
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn test_call_message_creation() {
        let payload = json!({"idTag": "12345"});
        let msg = CallMessage::new("Authorize".to_string(), &payload).unwrap();

        assert_eq!(msg.action, "Authorize");
        assert_eq!(msg.message_type, MessageType::Call);
        assert!(!msg.unique_id.is_empty());
        assert_eq!(msg.payload, payload);
    }

    #[test]
    fn test_call_result_message_creation() {
        let payload = json!({"idTagInfo": {"status": "Accepted"}});
        let msg = CallResultMessage::new("12345".to_string(), &payload).unwrap();

        assert_eq!(msg.unique_id, "12345");
        assert_eq!(msg.message_type, MessageType::CallResult);
        assert_eq!(msg.payload, payload);
    }

    #[test]
    fn test_call_error_message_creation() {
        let msg = CallErrorMessage::new(
            "12345".to_string(),
            CallErrorCode::NotImplemented,
            "Action not implemented".to_string(),
            None,
        );

        assert_eq!(msg.unique_id, "12345");
        assert_eq!(msg.message_type, MessageType::CallError);
        assert_eq!(msg.error_code, CallErrorCode::NotImplemented);
        assert_eq!(msg.error_description, "Action not implemented");
    }

    #[test]
    fn test_message_enum() {
        let payload = json!({"test": "data"});
        let msg = Message::call("TestAction".to_string(), &payload).unwrap();

        assert_eq!(msg.message_type(), MessageType::Call);
        assert!(!msg.unique_id().is_empty());
    }

    /// Each `Message` variant must round-trip through `serde_json` back to the
    /// *same* variant. The regression guarded here (Issue #321): a `CALLERROR`
    /// deserialized to `Message::Call` under the old `untagged` first-match,
    /// because its `"2"` string error code satisfied `CallMessage`'s action
    /// field — so an inbound CALLERROR was never correlated to its pending call.
    #[test]
    fn message_variants_round_trip_by_discriminator() {
        let call = Message::Call(
            CallMessage::new("Heartbeat".to_string(), json!({"idTag": "T1"})).unwrap(),
        );
        let call_result =
            Message::CallResult(CallResultMessage::new("id-1".to_string(), json!({})).unwrap());
        let call_error = Message::call_error(
            "id-2".to_string(),
            CallErrorCode::InternalError,
            "central system unavailable".to_string(),
            Some(json!({"retryAfter": 30})),
        );

        for msg in [&call, &call_result, &call_error] {
            let text = serde_json::to_string(msg).unwrap();
            let back: Message = serde_json::from_str(&text).unwrap();
            assert_eq!(
                &back, msg,
                "variant must survive a serde round-trip: {text}"
            );
        }

        // The specific regression: a CALLERROR frame decodes as CallError, with
        // its error code + description + details intact — not as a Call.
        let text = serde_json::to_string(&call_error).unwrap();
        match serde_json::from_str::<Message>(&text).unwrap() {
            Message::CallError(e) => {
                assert_eq!(e.error_code, CallErrorCode::InternalError);
                assert_eq!(e.error_description, "central system unavailable");
                assert_eq!(e.error_details, json!({"retryAfter": 30}));
            }
            other => panic!("a CALLERROR must decode as Message::CallError, got {other:?}"),
        }
    }

    /// A frame whose MessageTypeId is missing or unrecognized is rejected,
    /// rather than silently coerced onto a variant.
    #[test]
    fn message_rejects_unknown_discriminator() {
        assert!(serde_json::from_str::<Message>(r#"[5,"x","Heartbeat",{}]"#).is_err());
        assert!(serde_json::from_str::<Message>(r#"["x"]"#).is_err());
        assert!(serde_json::from_str::<Message>(r#"[]"#).is_err());
        // The MessageTypeId is a number, not its name or a numeric string.
        assert!(serde_json::from_str::<Message>(r#"["2","x","Heartbeat",{}]"#).is_err());
        assert!(serde_json::from_str::<Message>(r#"["CALL","x","Heartbeat",{}]"#).is_err());
    }

    /// The wire form is the OCPP-J array, byte for byte (OCPP-J 1.6 section
    /// 4.1.3, OCPP 2.0.1 part 4 section 4.1). A station or CSMS from another
    /// vendor reads exactly these frames.
    #[test]
    fn frames_go_on_the_wire_as_ocpp_j_arrays() {
        let call = Message::Call(
            CallMessage::with_id(
                "19223201".to_string(),
                "BootNotification".to_string(),
                json!({"chargePointVendor": "VendorX", "chargePointModel": "SingleSocketCharger"}),
            )
            .unwrap(),
        );
        assert_eq!(
            serde_json::to_string(&call).unwrap(),
            r#"[2,"19223201","BootNotification",{"chargePointModel":"SingleSocketCharger","chargePointVendor":"VendorX"}]"#
        );

        let result = Message::call_result(
            "19223201".to_string(),
            json!({"currentTime": "2013-02-01T20:53:32.486Z", "interval": 300, "status": "Accepted"}),
        )
        .unwrap();
        assert_eq!(
            serde_json::to_string(&result).unwrap(),
            r#"[3,"19223201",{"currentTime":"2013-02-01T20:53:32.486Z","interval":300,"status":"Accepted"}]"#
        );

        let error = Message::call_error(
            "19223201".to_string(),
            CallErrorCode::NotImplemented,
            "No handler".to_string(),
            None,
        );
        assert_eq!(
            serde_json::to_string(&error).unwrap(),
            r#"[4,"19223201","NotImplemented","No handler",{}]"#
        );
    }

    /// Frames from another implementation decode, including the spec's own
    /// examples with whitespace.
    #[test]
    fn frames_from_the_wire_decode_by_message_type_id() {
        let call: Message = serde_json::from_str(
            r#"[2, "19223201", "BootNotification", {"chargePointVendor": "VendorX", "chargePointModel": "SingleSocketCharger"}]"#,
        )
        .unwrap();
        match call {
            Message::Call(c) => {
                assert_eq!(c.unique_id, "19223201");
                assert_eq!(c.action, "BootNotification");
                assert_eq!(c.payload["chargePointVendor"], "VendorX");
            }
            other => panic!("{other:?}"),
        }

        let result: Message =
            serde_json::from_str(r#"[3, "19223201", {"status": "Accepted"}]"#).unwrap();
        assert!(matches!(result, Message::CallResult(r) if r.payload["status"] == "Accepted"));

        let error: Message = serde_json::from_str(
            r#"[4, "162376037", "NotSupported", "SetDisplayMessageRequest not implemented", {}]"#,
        )
        .unwrap();
        match error {
            Message::CallError(e) => {
                assert_eq!(e.error_code, CallErrorCode::NotSupported);
                assert_eq!(
                    e.error_description,
                    "SetDisplayMessageRequest not implemented"
                );
            }
            other => panic!("{other:?}"),
        }

        // A CALLERROR without the trailing details reads them as `{}`.
        let error: Message = serde_json::from_str(r#"[4, "1", "GenericError", "boom"]"#).unwrap();
        assert!(matches!(error, Message::CallError(e) if e.error_details == json!({})));
    }

    /// Frames of the wrong shape are refused, not guessed at.
    #[test]
    fn malformed_frames_are_refused() {
        for text in [
            // The pre-1.0 object form of this library was never OCPP-J.
            r#"{"0":"CALL","1":"x","2":"Heartbeat","3":{}}"#,
            r#"[2,"x","Heartbeat"]"#,
            r#"[2,"x","Heartbeat",{},{}]"#,
            r#"[2,7,"Heartbeat",{}]"#,
            r#"[2,"x",7,{}]"#,
            r#"[3,"x"]"#,
            r#"[3,"x",{},{}]"#,
            r#"[4,"x","GenericError"]"#,
            r#"[4,"x","GenericError","d",{},{}]"#,
            r#"[4,"x",7,"d",{}]"#,
        ] {
            assert!(
                serde_json::from_str::<Message>(text).is_err(),
                "must refuse {text}"
            );
        }
    }

    #[test]
    fn test_raw_message_conversion() {
        let payload = json!({"idTag": "12345"});
        let call_msg = CallMessage::new("Authorize".to_string(), &payload).unwrap();
        let message = Message::Call(call_msg.clone());

        let raw: RawMessage = message.into();
        let converted_back = raw.into_message().unwrap();

        if let Message::Call(converted_call) = converted_back {
            assert_eq!(converted_call.action, call_msg.action);
            assert_eq!(converted_call.unique_id, call_msg.unique_id);
            assert_eq!(converted_call.payload, call_msg.payload);
        } else {
            panic!("Expected Call message");
        }
    }

    #[test]
    fn test_call_message_serialization() {
        let payload = json!({"idTag": "TEST123"});
        let msg = CallMessage::new("Authorize".to_string(), &payload).unwrap();

        let json_str = serde_json::to_string(&msg).unwrap();
        let deserialized: CallMessage = serde_json::from_str(&json_str).unwrap();

        assert_eq!(msg, deserialized);
    }

    #[test]
    fn test_call_error_serialization() {
        let msg = CallErrorMessage::new(
            "test-id".to_string(),
            CallErrorCode::InternalError,
            "Test error".to_string(),
            Some(json!({"detail": "more info"})),
        );

        let json_str = serde_json::to_string(&msg).unwrap();
        let deserialized: CallErrorMessage = serde_json::from_str(&json_str).unwrap();

        assert_eq!(msg, deserialized);
    }

    #[test]
    fn test_raw_message_invalid_type() {
        let raw = RawMessage::Call(5, "test".to_string(), "Action".to_string(), json!({}));
        let result = raw.into_message();
        assert!(result.is_err());

        if let Err(OcppError::InvalidMessageType(5)) = result {
            // Expected
        } else {
            panic!("Expected InvalidMessageType error");
        }
    }

    /// Build a raw CALLERROR frame carrying `code` and parse it back, asserting
    /// the error-code string round-trips to the same [`CallErrorCode`] variant.
    fn parse_call_error_code(code: &str) -> OcppResult<CallErrorCode> {
        let raw = RawMessage::CallError(
            4,
            "uid-1".to_string(),
            code.to_string(),
            "desc".to_string(),
            json!({}),
        );
        match raw.into_message()? {
            Message::CallError(msg) => Ok(msg.error_code),
            other => panic!("expected CallError, got {other:?}"),
        }
    }

    #[test]
    fn spec_defined_call_error_codes_all_round_trip() {
        // Every code the reference `ocpp/exceptions.py` defines must survive
        // as_str() -> wire -> into_message() -> same variant, so a peer's
        // CALLERROR is never dropped as "unknown".
        let codes = [
            CallErrorCode::NotImplemented,
            CallErrorCode::NotSupported,
            CallErrorCode::InternalError,
            CallErrorCode::ProtocolError,
            CallErrorCode::SecurityError,
            CallErrorCode::FormationViolation,
            CallErrorCode::FormatViolation,
            CallErrorCode::PropertyConstraintViolation,
            CallErrorCode::OccurenceConstraintViolation,
            CallErrorCode::OccurrenceConstraintViolation,
            CallErrorCode::TypeConstraintViolation,
            CallErrorCode::GenericError,
            CallErrorCode::RpcFrameworkError,
            CallErrorCode::MessageTypeNotSupported,
        ];
        for code in codes {
            let parsed = parse_call_error_code(code.as_str())
                .unwrap_or_else(|e| panic!("{} failed to parse: {e:?}", code.as_str()));
            assert_eq!(parsed, code, "{} did not round-trip", code.as_str());
        }
    }

    #[test]
    fn incoming_2_0_1_format_violation_parses_instead_of_being_rejected() {
        // Regression: a spec-compliant 2.0.1 peer reports a malformed payload
        // with `FormatViolation` (the corrected 2.0.1 spelling). It must parse,
        // not fall through to ProtocolViolation("Unknown error code").
        assert_eq!(
            parse_call_error_code("FormatViolation").unwrap(),
            CallErrorCode::FormatViolation
        );
    }

    #[test]
    fn incoming_1_6j_occurence_constraint_violation_parses() {
        // Regression: a 1.6J device using the errata spelling
        // `OccurenceConstraintViolation` (single-r) must parse.
        assert_eq!(
            parse_call_error_code("OccurenceConstraintViolation").unwrap(),
            CallErrorCode::OccurenceConstraintViolation
        );
    }

    #[test]
    fn genuinely_unknown_call_error_code_still_rejected() {
        // Codes outside the spec must still be rejected (mirrors the reference's
        // UnknownCallErrorCodeError), rather than silently accepted.
        let err = parse_call_error_code("TotallyMadeUpCode").unwrap_err();
        match err {
            OcppError::ProtocolViolation { message } => {
                assert!(message.contains("TotallyMadeUpCode"), "got: {message}");
            }
            other => panic!("expected ProtocolViolation, got {other:?}"),
        }
    }

    /// Build the OCPP-J wire text for a CALLERROR carrying any code string, as
    /// a peer would send it.
    fn wire_call_error(
        unique_id: &str,
        code: &str,
        desc: &str,
        details: serde_json::Value,
    ) -> String {
        serde_json::to_string(&json!([4, unique_id, code, desc, details])).unwrap()
    }

    #[test]
    fn recover_unknown_error_code_preserves_unique_id_as_protocol_violation() {
        // The primary #381 regression: a peer sends a CALLERROR with an
        // out-of-spec code (`418`). Strict `Message` decode rejects the whole
        // frame, but recovery must still surface the `unique_id` (so the pending
        // call can be rejected) and map the unknown code to `ProtocolViolation`.
        let text = wire_call_error("call-teapot", "418", "I'm a teapot", json!({}));
        let (unique_id, err) =
            recover_inbound_call_error(&text).expect("an unknown-code CALLERROR must be recovered");
        assert_eq!(unique_id, "call-teapot", "the correlation key must survive");
        match err {
            OcppError::ProtocolViolation { message } => {
                assert!(message.contains("418"), "got: {message}");
            }
            other => panic!("expected ProtocolViolation for an unknown code, got {other:?}"),
        }
    }

    #[test]
    fn recover_known_error_code_yields_typed_call_error() {
        // Regression: a recognized code must still surface as the typed
        // `OcppError::CallError` with code + description + details intact — the
        // recovery path must not flatten known codes into `ProtocolViolation`.
        let text = wire_call_error(
            "call-known",
            "InternalError",
            "central system unavailable",
            json!({"retryAfter": 30}),
        );
        let (unique_id, err) =
            recover_inbound_call_error(&text).expect("a known-code CALLERROR must be recovered");
        assert_eq!(unique_id, "call-known");
        assert_eq!(
            err,
            OcppError::CallError {
                code: CallErrorCode::InternalError,
                description: "central system unavailable".to_string(),
                details: json!({"retryAfter": 30}),
            }
        );
    }

    #[test]
    fn recover_ignores_non_call_error_frames() {
        // CALL and CALLRESULT frames are handled by the normal decode path; the
        // recovery helper must decline them (returning `None`) so its caller only
        // ever uses it as a CALLERROR-specific fallback.
        let call =
            serde_json::to_string(&CallMessage::new("Heartbeat".to_string(), json!({})).unwrap())
                .unwrap();
        assert!(recover_inbound_call_error(&call).is_none());

        let call_result =
            serde_json::to_string(&CallResultMessage::new("id-1".to_string(), json!({})).unwrap())
                .unwrap();
        assert!(recover_inbound_call_error(&call_result).is_none());

        // Not JSON at all → None (no panic).
        assert!(recover_inbound_call_error("not json").is_none());
    }

    #[test]
    fn recover_declines_call_error_without_correlatable_ids() {
        // A CALLERROR missing its `unique_id` (or `error_code`) cannot be
        // correlated to a pending call, so recovery declines it rather than
        // fabricating a key.
        let no_uid = serde_json::to_string(&json!([4, null, "418", "d", {}])).unwrap();
        assert!(recover_inbound_call_error(&no_uid).is_none());

        let no_code = serde_json::to_string(&json!([4, "uid", null, "d", {}])).unwrap();
        assert!(recover_inbound_call_error(&no_code).is_none());
    }

    #[test]
    fn recover_defaults_missing_description_and_details() {
        // Description/details are best-effort: a peer that omits them still gets
        // its pending call resolved, with the empty-object detail default.
        let text = serde_json::to_string(&json!([4, "uid-min", "GenericError"])).unwrap();
        let (unique_id, err) =
            recover_inbound_call_error(&text).expect("a minimal CALLERROR must still recover");
        assert_eq!(unique_id, "uid-min");
        assert_eq!(
            err,
            OcppError::CallError {
                code: CallErrorCode::GenericError,
                description: String::new(),
                details: json!({}),
            }
        );
    }

    #[test]
    fn test_payload_extraction() {
        #[derive(Debug, PartialEq, Serialize, Deserialize)]
        struct TestPayload {
            id_tag: String,
        }

        let payload = TestPayload {
            id_tag: "TEST123".to_string(),
        };

        let msg = CallMessage::new("Authorize".to_string(), &payload).unwrap();
        let extracted: TestPayload = msg.payload_as().unwrap();

        assert_eq!(extracted, payload);
    }
}
