//! ADR 0050, second amendment: the depth a subagent is spawned at is a
//! host-written value. A console or cfg script write cannot lift it, and the
//! host's own spawn write still sets it.

use omp_con::{Ctx, Origin};
use omp_driver::subagent::settings::SV_TASK_RECURSION_DEPTH;

#[test]
fn a_console_write_cannot_lift_the_recursion_depth() {
	let ctx = Ctx::new();
	SV_TASK_RECURSION_DEPTH
		.set_in(&ctx, 1, Origin::Class)
		.expect("the host sets the depth, as spawn does");
	// Mutation check: changing the flag back to `session` lets this script write
	// lift the depth to 0, and the assertion below fails.
	let _ = ctx.run("sv_task_recursion_depth 0");
	assert_eq!(SV_TASK_RECURSION_DEPTH.get(&ctx), 1, "the console write is refused");
	SV_TASK_RECURSION_DEPTH
		.set_in(&ctx, 2, Origin::Class)
		.expect("the host still sets the depth after a refused script write");
	assert_eq!(SV_TASK_RECURSION_DEPTH.get(&ctx), 2);
}
