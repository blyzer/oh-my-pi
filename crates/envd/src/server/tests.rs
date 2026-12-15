//! Owner-local dispatch tests.
//!
//! One module, split across files so each stays under the
//! module-size budget. Paths remain `server::tests::*`.
include!("tests/protocol.rs");
include!("tests/probes.rs");
include!("tests/client_device.rs");
include!("tests/scope_gates.rs");
include!("tests/process_owners.rs");
