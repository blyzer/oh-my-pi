//! Provenance gates for model-attributed writes (ADR 0072 D2, S1).
//!
//! These pin the engine's own rules: an unflagged variable refuses a
//! `SetSource::Model` write, a flagged one commits to the session layer, and
//! `READONLY`/`UNSAFE` apply to a model write as they do to a script write.
//! Persistence and restart behaviour of model writes are not covered here.

use omp_con::{ConError, Ctx, Origin, SetSource, Value, VarFlags};

omp_con::var! {
	/// Not model-writable: the default, so a model write is refused.
	pub static PLAIN_VAR = test::model_plain: i32 {
		default: 0,
		flags: archive,
	};
	/// Model-writable and otherwise ordinary.
	pub static OK_VAR = test::model_ok: i32 {
		default: 0,
		flags: archive | model_writable,
	};
	/// Model-writable but read-only to scripts; `READONLY` must still bind a model.
	pub static RO_VAR = test::model_ro: i32 {
		default: 0,
		flags: readonly | model_writable,
	};
	/// Model-writable but `UNSAFE`; a model write needs `sv_cheats` on.
	pub static UNSAFE_VAR = test::model_unsafe: i32 {
		default: 0,
		flags: unsafe | model_writable,
	};
}

#[test]
fn a_model_write_to_an_unflagged_variable_is_refused() {
	let ctx = Ctx::new();
	let err = ctx
		.set_value("test::model_plain", Value::Int(5), SetSource::Model)
		.unwrap_err();
	assert!(matches!(err, ConError::ModelVarDenied { .. }), "{err:?}");
	assert_eq!(PLAIN_VAR.get(&ctx), 0, "a refused model write leaves the value");
}

#[test]
fn a_model_write_to_a_flagged_variable_commits_to_the_session_layer() {
	let ctx = Ctx::new();
	ctx.set_value("test::model_ok", Value::Int(7), SetSource::Model)
		.expect("a model-writable variable accepts a model write");
	assert_eq!(OK_VAR.get(&ctx), 7);
	assert_eq!(ctx.value_origin("test::model_ok").unwrap(), Origin::Session);
}

#[test]
fn a_model_write_respects_read_only() {
	let ctx = Ctx::new();
	let err = ctx
		.set_value("test::model_ro", Value::Int(3), SetSource::Model)
		.unwrap_err();
	assert!(matches!(err, ConError::ReadOnly { .. }), "{err:?}");
	assert_eq!(RO_VAR.get(&ctx), 0);
}

#[test]
fn a_model_write_to_an_unsafe_variable_waits_for_cheats() {
	let ctx = Ctx::new();
	let err = ctx
		.set_value("test::model_unsafe", Value::Int(3), SetSource::Model)
		.unwrap_err();
	assert!(matches!(err, ConError::UnsafeGated { .. }), "{err:?}");

	ctx.run("sv_cheats true")
		.expect("a human console enables the gate");
	ctx.set_value("test::model_unsafe", Value::Int(3), SetSource::Model)
		.expect("with sv_cheats on, the model write is admitted");
	assert_eq!(UNSAFE_VAR.get(&ctx), 3);
}

#[test]
fn a_model_write_cannot_enable_sv_cheats() {
	let ctx = Ctx::new();
	let err = ctx
		.set_value("sv_cheats", Value::Bool(true), SetSource::Model)
		.unwrap_err();
	assert!(matches!(err, ConError::ModelVarDenied { .. }), "{err:?}");
	assert!(!ctx.unsafe_enabled(), "the gate stays off after a refused model write");
}

#[test]
fn a_script_write_to_an_unflagged_variable_is_unchanged() {
	let ctx = Ctx::new();
	ctx.run("test::model_plain 3")
		.expect("the model-writable flag does not gate console writes");
	assert_eq!(PLAIN_VAR.get(&ctx), 3);
	assert_eq!(ctx.value_origin("test::model_plain").unwrap(), Origin::Session);
}

#[test]
fn the_model_writable_flag_is_distinct_from_the_others() {
	let flags = VarFlags::MODEL_WRITABLE;
	assert!(flags.contains(VarFlags::MODEL_WRITABLE));
	assert!(!flags.contains(VarFlags::PROJECT));
	assert!(!flags.contains(VarFlags::SESSION));
	assert!(!flags.contains(VarFlags::READONLY));
	assert!(!flags.contains(VarFlags::UNSAFE));
}
