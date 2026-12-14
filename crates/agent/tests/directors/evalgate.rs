//! Evalgate mode: the /ratchet Director binds its mode prompt (ADR 0061 R3).

use omp_agent::directors::{evalgate::Evalgate, mode_prompt};

use crate::harness::Harness;

#[test]
fn binds_prompt_mode() {
	let mut world = Harness::new();
	let con = omp_con::Ctx::new();
	world.engage(Evalgate::new());
	world.stack.apply_binds(world.session.dom(), &con);
	assert_eq!(con.get("ai_prompt_mode"), Some(omp_con::Value::Str("evalgate".into())));
	world.remove_director("evalgate");
	world.stack.apply_binds(world.session.dom(), &con);
	assert_eq!(con.get("ai_prompt_mode"), Some(omp_con::Value::Str("".into())));
}

#[test]
fn mode_prompt_names_the_stops_and_the_status_line() {
	let text = mode_prompt("evalgate").expect("evalgate has a mode prompt");
	for stop in ["Intake", "Approvals", "Report"] {
		assert!(text.contains(stop), "stop {stop} is missing from the mode prompt");
	}
	assert!(text.contains("status line"), "status line is missing from the mode prompt");
}
