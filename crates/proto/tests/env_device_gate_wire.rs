//! Verifies `OpenSessionRequest.device_gate` is additive (ADR 0048; ADR 0058
//! C1, P0-1).
//!
//! The gate round-trips at tag 6. A request written before the field existed
//! decodes with no gate, which the environment reads as closed, so a client
//! that predates the field reaches no session-scoped device.

use omp_proto::{
	env::v1::{OpenSessionRequest, SessionDeviceGate},
	prost::Message,
};

#[test]
fn device_gate_round_trips_at_tag_six() {
	let placed = OpenSessionRequest {
		cwd_uri: "file:///work".into(),
		device_gate: Some(SessionDeviceGate {
			config_device_enabled: true,
			recursion_depth:       0,
			props:                 Default::default(),
		}),
		..Default::default()
	};
	let decoded =
		OpenSessionRequest::decode(placed.encode_to_vec().as_slice()).expect("decode placed");
	assert_eq!(decoded, placed);
}

#[test]
fn a_request_without_the_gate_decodes_with_none() {
	// cwd_uri (field 1) alone: what a client built before the field sends.
	let legacy = [0x0a, 0x06, b'f', b'i', b'l', b'e', b':', b'/'];
	let old = OpenSessionRequest::decode(legacy.as_slice()).expect("legacy request decodes");
	assert_eq!(old.device_gate, None);
	assert_eq!(old.encode_to_vec(), legacy);
}

#[test]
fn the_gate_is_length_delimited_field_six() {
	// Field 6, wire type 2: key 0x32, then the length-prefixed gate.
	let gate = SessionDeviceGate {
		config_device_enabled: true,
		recursion_depth:       0,
		props:                 Default::default(),
	};
	let body = gate.encode_to_vec();
	let mut bytes = vec![0x32, u8::try_from(body.len()).expect("small gate")];
	bytes.extend_from_slice(&body);
	let decoded = OpenSessionRequest::decode(bytes.as_slice()).expect("decode tag six");
	assert_eq!(decoded.device_gate, Some(gate));
}
