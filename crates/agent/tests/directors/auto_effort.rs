use omp_con::{Ctx, Value};

#[test]
fn ai_auto_effort_defaults_off() {
	let ctx = Ctx::new();
	assert_eq!(ctx.get("ai_auto_effort"), Some(Value::Bool(false)));
}
