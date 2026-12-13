//! Provenance gates for model-attributed writes (ADR 0072 D2, S1).
//!
//! These pin the engine's own rules: an unflagged variable refuses a
//! `SetSource::Model` write, a flagged one commits to the session layer, and
//! `READONLY`/`UNSAFE` apply to a model write as they do to a script write.
//! The last groups cover replay. A journaled write restores with the provenance
//! its journal token recorded: a model write, or an unknown write to a
//! `model_writable` variable, must not become persistence-eligible; a user or
//! script write may be (ADR 0072 D2; option A2 of the journal provenance
//! proposal).

use std::sync::Arc;

use omp_con::{
	ConError, Ctx, DumpOptions, Origin, SetSource, Source, Value, VarFlags, WriteProvenance,
};
use parking_lot::Mutex;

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
	/// Persistable and model-writable, so persistence would be possible if a
	/// replayed write lost its model tag.
	pub static REPLAY_VAR = test::model_replay: i32 {
		default: 0,
		flags: archive | session | model_writable,
	};
	/// Persistable and session-journaled, but not model-writable: replay must
	/// keep treating it as an ordinary session write.
	pub static REPLAY_PLAIN_VAR = test::replay_plain: i32 {
		default: 0,
		flags: archive | session,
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

// ADR 0072 test plan, S1 (T1 to T5). The IDs and behaviours are the ADR's.

#[test]
fn model_writes_are_refused_unless_the_variable_opts_in() {
	let ctx = Ctx::new();
	let err = ctx
		.set_value_report("test::model_plain", Value::Int(5), SetSource::Model)
		.unwrap_err();
	assert!(matches!(err, ConError::ModelVarDenied { .. }), "{err:?}");
	assert_eq!(PLAIN_VAR.get(&ctx), 0, "the refused write leaves the value");

	ctx.set_value_report("test::model_ok", Value::Int(5), SetSource::Model)
		.expect("the model_writable fixture accepts the same call");
	assert_eq!(OK_VAR.get(&ctx), 5);
}

#[test]
fn model_writes_are_never_dumped() {
	let saved: Arc<Mutex<Vec<String>>> = Arc::default();
	let saved_in = Arc::clone(&saved);
	let ctx = Ctx::builder()
		.saver(move |_name, contents| {
			saved_in.lock().push(contents.to_string());
			Ok(())
		})
		.build();

	let report = ctx
		.set_value_report("test::model_ok", Value::Int(9), SetSource::Model)
		.expect("a permitted model write");
	assert_eq!(report.committed_to, Origin::Session);
	assert_eq!(OK_VAR.get(&ctx), 9);

	let dump = ctx.dump();
	assert!(!dump.as_str().contains("test::model_ok"), "{dump}");
	let with_session_defaults = ctx
		.dump_with_options(DumpOptions { include_session_defaults: true, ..DumpOptions::default() });
	assert!(!with_session_defaults.as_str().contains("test::model_ok"), "{with_session_defaults}");

	ctx.run("writecfg").expect("writecfg");
	let saved = saved.lock();
	assert!(!saved.is_empty(), "writecfg saved nothing to inspect");
	assert!(saved.iter().all(|text| !text.contains("test::model_ok")), "{saved:?}");
}

#[test]
fn model_writes_still_honour_readonly_and_unsafe() {
	let ctx = Ctx::new();
	let err = ctx
		.set_value_report("test::model_ro", Value::Int(3), SetSource::Model)
		.unwrap_err();
	assert!(matches!(err, ConError::ReadOnly { .. }), "{err:?}");

	let ctx = Ctx::new();
	let err = ctx
		.set_value_report("test::model_unsafe", Value::Int(3), SetSource::Model)
		.unwrap_err();
	assert!(matches!(err, ConError::UnsafeGated { .. }), "{err:?}");
	ctx.set_value("sv_cheats", Value::Bool(true), SetSource::Code)
		.expect("the host enables the gate");
	ctx.set_value_report("test::model_unsafe", Value::Int(3), SetSource::Model)
		.expect("with sv_cheats on, the model write is admitted");
	assert_eq!(UNSAFE_VAR.get(&ctx), 3);
}

#[test]
fn model_unset_is_gated_like_model_set() {
	let ctx = Ctx::new();
	ctx.run("test::model_plain 3").expect("a console write");
	let err = ctx
		.unset_with_source("test::model_plain", &Origin::Session, SetSource::Model)
		.unwrap_err();
	assert!(matches!(err, ConError::ModelVarDenied { .. }), "{err:?}");
	assert_eq!(PLAIN_VAR.get(&ctx), 3, "the refused removal leaves the value");

	ctx.run("reset test::model_plain")
		.expect("a console reset still works");
	assert_eq!(PLAIN_VAR.get(&ctx), 0);
}

#[test]
fn the_model_cannot_enable_sv_cheats() {
	let ctx = Ctx::new();
	let err = ctx
		.set_value_report("sv_cheats", Value::Bool(true), SetSource::Model)
		.unwrap_err();
	assert!(matches!(err, ConError::ModelVarDenied { .. }), "{err:?}");
	assert!(!ctx.unsafe_enabled());

	ctx.run("sv_cheats true")
		.expect("the console still enables it");
	assert!(ctx.unsafe_enabled());
}

omp_con::var! {
	/// Model-writable bool: the target of `toggle` through a model stream.
	pub static MODEL_TOGGLE_VAR = test::model_toggle: bool {
		default: false,
		flags: archive | model_writable,
	};
	/// Ordinary bool, not model-writable: a model `toggle` must refuse it.
	pub static PLAIN_TOGGLE_VAR = test::plain_toggle: bool {
		default: false,
		flags: archive,
	};
}

#[test]
fn a_model_stream_write_commits_as_model_and_is_never_persisted() {
	let (ctx, saved) = ctx_with_saver();
	ctx.exec_model("test::model_ok 9")
		.expect("a model-stream write to a model-writable variable");
	assert_eq!(OK_VAR.get(&ctx), 9);
	assert!(!persisted_text(&ctx).contains("test::model_ok"), "{}", persisted_text(&ctx));

	ctx.run("writecfg").expect("writecfg");
	let saved = saved.lock();
	assert!(saved.iter().all(|text| !text.contains("test::model_ok")), "{saved:?}");
}

#[test]
fn a_model_stream_write_to_an_unflagged_variable_is_refused() {
	let ctx = Ctx::new();
	let err = ctx.exec_model("test::model_plain 5").unwrap_err();
	assert!(matches!(err, ConError::ModelVarDenied { .. }), "{err:?}");
	assert_eq!(PLAIN_VAR.get(&ctx), 0, "a refused model-stream write leaves the value");
}

#[test]
fn a_model_stream_toggle_keeps_model_provenance_and_refuses_an_unflagged_bool() {
	let (ctx, _saved) = ctx_with_saver();
	ctx.exec_model("toggle test::model_toggle")
		.expect("toggle of a model-writable bool");
	assert!(MODEL_TOGGLE_VAR.get(&ctx));
	assert!(!persisted_text(&ctx).contains("test::model_toggle"), "{}", persisted_text(&ctx));

	let err = ctx.exec_model("toggle test::plain_toggle").unwrap_err();
	assert!(matches!(err, ConError::ModelVarDenied { .. }), "{err:?}");
	assert!(!PLAIN_TOGGLE_VAR.get(&ctx), "a refused model toggle leaves the value");
}

#[test]
fn a_model_stream_refuses_commands_reads_and_actions() {
	let ctx = Ctx::new();
	for stmt in
		["writecfg", "reset test::model_ok", "alias x sv_cheats", "+attack", "test::model_ok"]
	{
		let err = ctx.exec_model(stmt).unwrap_err();
		assert!(matches!(err, ConError::ModelCommandDenied { .. }), "{stmt}: {err:?}");
	}
	assert_eq!(OK_VAR.get(&ctx), 0, "no refused statement wrote the variable");
}

omp_con::action! {
	/// Probe action: a model stream must refuse even its bare name.
	pub static MODEL_PROBE_ACTION = test::model_probe;
}

#[test]
fn a_model_stream_refuses_a_bare_action_name_without_running_it() {
	let ctx = Ctx::new();
	let err = ctx.exec_model("test::model_probe").unwrap_err();
	assert!(matches!(err, ConError::ModelCommandDenied { .. }), "{err:?}");
}

#[test]
fn a_console_stream_write_still_commits_as_script_and_persists() {
	let (ctx, _saved) = ctx_with_saver();
	ctx.exec("test::model_plain 5", Source::Console)
		.expect("a console write to an unflagged variable");
	assert_eq!(PLAIN_VAR.get(&ctx), 5);
	assert!(persisted_text(&ctx).contains("test::model_plain"), "{}", persisted_text(&ctx));

	ctx.exec("toggle test::plain_toggle", Source::Console)
		.expect("a console toggle of an ordinary bool");
	assert!(PLAIN_TOGGLE_VAR.get(&ctx));
	assert!(persisted_text(&ctx).contains("test::plain_toggle"), "{}", persisted_text(&ctx));
}

/// The session journal records what `subscribe_provenanced_session_writes`
/// publishes, so the model stream must publish `Model` while the console and
/// trusted host code publish `User` and `Script` (ADR 0072 D2; option A2 of the
/// journal provenance proposal).
#[test]
fn a_model_stream_write_is_published_with_model_provenance() {
	let ctx = Ctx::new();
	let writes = ctx.subscribe_provenanced_session_writes();

	ctx.exec_model("test::model_replay 4")
		.expect("a model-stream write to a model-writable variable");
	ctx.exec("test::replay_plain 5", Source::Console)
		.expect("a console write");
	ctx.set_value("test::replay_plain", Value::Int(6), SetSource::Code)
		.expect("a host-code write");

	let published: Vec<_> = writes
		.try_iter()
		.map(|(name, write)| {
			let (value, provenance) = write.expect("a committed write, not a reset");
			(name.as_str().to_owned(), value, provenance)
		})
		.collect();
	assert_eq!(published, [
		("test::model_replay".to_owned(), Value::Int(4), WriteProvenance::Model),
		("test::replay_plain".to_owned(), Value::Int(5), WriteProvenance::User),
		("test::replay_plain".to_owned(), Value::Int(6), WriteProvenance::Script),
	]);
}

// Replay: a replayed write to a `model_writable` variable is restored
// model-tagged when its provenance is `Model`, or `Unknown` (a legacy record).
// The legacy form, `restore_session_write`, is the `Unknown` provenance.

const SAVED: &str = "config.cfg";

type Saved = Arc<Mutex<Vec<String>>>;

fn ctx_with_saver() -> (Ctx, Saved) {
	let saved: Saved = Arc::default();
	let saved_in = Arc::clone(&saved);
	let ctx = Ctx::builder()
		.saver(move |_name, contents| {
			saved_in.lock().push(contents.to_string());
			Ok(())
		})
		.build();
	(ctx, saved)
}

/// What `writecfg` persists: the same dump `write_cfg` hands the saver.
fn persisted_text(ctx: &Ctx) -> String {
	ctx.dump_with_options(DumpOptions {
		include_archived_defaults: true,
		include_session_defaults: true,
		..DumpOptions::default()
	})
	.as_str()
	.to_owned()
}

fn has_line(text: &str, line: &str) -> bool {
	text.lines().any(|candidate| candidate == line)
}

/// The user saved `A` (3) in `config.cfg`; a journal replay restores `B` (9).
fn ctx_with_saved_a_then_replayed_b() -> (Ctx, Saved) {
	let (ctx, saved) = ctx_with_saver();
	ctx.exec("test::model_replay 3", Source::Config(SAVED.into()))
		.expect("the user's saved preference");
	ctx.restore_session_write("test::model_replay", "9")
		.expect("replay restores the journaled value");
	(ctx, saved)
}

#[test]
fn a_replayed_write_to_a_model_writable_var_is_not_persisted() {
	let (ctx, saved) = ctx_with_saved_a_then_replayed_b();
	assert_eq!(REPLAY_VAR.get(&ctx), 9, "the replayed write takes effect for the session");
	assert_eq!(ctx.value_origin("test::model_replay").unwrap(), Origin::Session);

	let dump = persisted_text(&ctx);
	assert!(has_line(&dump, "test::model_replay 3"), "the saved preference is kept: {dump}");
	assert!(!dump.contains("test::model_replay 9"), "the replayed value must not persist: {dump}");

	ctx.write_cfg(SAVED).expect("write_cfg");
	let saved = saved.lock();
	assert!(!saved.is_empty(), "write_cfg saved nothing to inspect");
	for text in saved.iter() {
		assert!(has_line(text, "test::model_replay 3"), "{text}");
		assert!(!text.contains("test::model_replay 9"), "{text}");
	}
}

#[test]
fn a_replayed_write_keeps_the_users_saved_preference() {
	let (ctx, _saved) = ctx_with_saved_a_then_replayed_b();
	assert_eq!(REPLAY_VAR.get(&ctx), 9);

	ctx.reset("test::model_replay")
		.expect("dropping the session override");
	assert_eq!(REPLAY_VAR.get(&ctx), 3, "the archive layer underneath was never touched");
	assert!(has_line(&persisted_text(&ctx), "test::model_replay 3"));
}

#[test]
fn a_replayed_write_to_an_ordinary_var_is_unchanged() {
	let (ctx, saved) = ctx_with_saver();
	ctx.exec("test::replay_plain 3", Source::Config(SAVED.into()))
		.expect("the user's saved preference");
	ctx.restore_session_write("test::replay_plain", "5")
		.expect("replay restores the journaled value");
	assert_eq!(REPLAY_PLAIN_VAR.get(&ctx), 5);
	assert_eq!(ctx.value_origin("test::replay_plain").unwrap(), Origin::Session);

	let dump = persisted_text(&ctx);
	assert!(has_line(&dump, "test::replay_plain 5"), "an unflagged variable persists: {dump}");

	ctx.write_cfg(SAVED).expect("write_cfg");
	let saved = saved.lock();
	assert!(
		saved
			.iter()
			.all(|text| has_line(text, "test::replay_plain 5")),
		"{saved:?}"
	);
}

#[test]
fn a_replay_to_writecfg_to_restart_round_trip_keeps_the_saved_value() {
	let (ctx, saved) = ctx_with_saved_a_then_replayed_b();
	ctx.write_cfg(SAVED).expect("write_cfg");
	let text = saved
		.lock()
		.last()
		.cloned()
		.expect("write_cfg saved a script");

	let restarted = Ctx::new();
	restarted
		.exec(&text, Source::Config(SAVED.into()))
		.expect("the saved cfg replays");
	assert_eq!(REPLAY_VAR.get(&restarted), 3, "the restart sees the user's value, not the replay's");
}

#[test]
fn a_replayed_write_still_meets_the_model_gates() {
	let ctx = Ctx::new();
	let err = ctx
		.restore_session_write("test::model_ro", "3")
		.unwrap_err();
	assert!(matches!(err, ConError::ReadOnly { .. }), "{err:?}");
	assert_eq!(RO_VAR.get(&ctx), 0);

	let err = ctx
		.restore_session_write("test::model_unsafe", "3")
		.unwrap_err();
	assert!(matches!(err, ConError::UnsafeGated { .. }), "{err:?}");
	assert_eq!(UNSAFE_VAR.get(&ctx), 0);

	let err = ctx
		.restore_session_write("test::model_replay", "9; test::model_ok 4")
		.unwrap_err();
	assert!(matches!(err, ConError::Invalid { .. } | ConError::Parse(_)), "{err:?}");
	assert_eq!(OK_VAR.get(&ctx), 0, "a journaled value never runs another command");
}

#[test]
fn restore_with_provenance_model_is_session_only_and_excluded_from_dump() {
	let (ctx, saved) = ctx_with_saver();
	ctx.exec("test::model_replay 3", Source::Config(SAVED.into()))
		.expect("the user's saved preference");
	ctx.restore_session_write_as("test::model_replay", "9", WriteProvenance::Model)
		.expect("a model restore to a writable variable");
	assert_eq!(REPLAY_VAR.get(&ctx), 9, "the model write takes effect");
	assert_eq!(ctx.value_origin("test::model_replay").unwrap(), Origin::Session);

	let dump = persisted_text(&ctx);
	assert!(has_line(&dump, "test::model_replay 3"), "{dump}");
	assert!(!dump.contains("test::model_replay 9"), "{dump}");
	ctx.write_cfg(SAVED).expect("write_cfg");
	for text in saved.lock().iter() {
		assert!(!text.contains("test::model_replay 9"), "{text}");
	}
}

#[test]
fn restore_with_provenance_user_and_script_are_dumped() {
	for provenance in [WriteProvenance::User, WriteProvenance::Script] {
		let (ctx, _saved) = ctx_with_saver();
		ctx.exec("test::model_replay 3", Source::Config(SAVED.into()))
			.expect("the user's saved preference");
		ctx.restore_session_write_as("test::model_replay", "9", provenance)
			.expect("a known non-model restore");
		assert_eq!(REPLAY_VAR.get(&ctx), 9, "{provenance:?} takes effect");

		let dump = persisted_text(&ctx);
		assert!(has_line(&dump, "test::model_replay 9"), "{provenance:?}: {dump}");
	}
}

/// Unknown provenance on a variable that is not model-writable replays as it
/// did before provenance was recorded, so `writecfg` persists it.
#[test]
fn restore_with_provenance_unknown_on_an_ordinary_variable_is_dumped() {
	let (ctx, _saved) = ctx_with_saver();
	ctx.exec("test::replay_plain 3", Source::Config(SAVED.into()))
		.expect("the user's saved preference");
	ctx.restore_session_write_as("test::replay_plain", "5", WriteProvenance::Unknown)
		.expect("an unknown restore to an ordinary variable");
	assert!(has_line(&persisted_text(&ctx), "test::replay_plain 5"));
}

#[test]
fn restore_with_provenance_model_to_an_unflagged_variable_is_refused() {
	let ctx = Ctx::new();
	let err = ctx
		.restore_session_write_as("test::model_plain", "3", WriteProvenance::Model)
		.unwrap_err();
	assert!(matches!(err, ConError::ModelVarDenied { .. }), "{err:?}");
	assert_eq!(PLAIN_VAR.get(&ctx), 0);
}
