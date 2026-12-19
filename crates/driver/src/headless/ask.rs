//! Interactive `ask@2` presenter: the tool waits on the host, the host
//! answers the call identity.
//!
//! The pending dialog is not stored here: the tool's own `<ask status=
//! running>` element (its `<input>` carries the questions) is the fact the
//! host projects the dialog from, and the answers become the tool's result
//! through the ordinary dispatch path (ADR 0008). This route only pairs a
//! waiting invocation with the reply the host sends for its call id — the
//! same runtime index shape as [`omp_agent::ApprovalRoute`].

use std::{
	collections::BTreeMap,
	future::Future,
	pin::Pin,
	sync::{Arc, Weak},
};

use omp_core::Str;
use omp_tools::ask::{AskPresenter, Fault, Presentation, Question, Selection};
use parking_lot::Mutex;

/// What the host decided for one pending dialog.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum AskReply {
	/// Selections in question order.
	Answers(Vec<Selection>),
	/// The user dismissed the dialog (Esc).
	Cancelled,
}

/// Where a delivered answer came from. A reply at the owner's terminal is a
/// person at the keyboard; one over the owner socket is whatever process
/// reaches that socket, so the host does not take it as a person's approval
/// (ADR 0061 M2).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AnswerOrigin {
	/// The owner's own terminal dialog.
	OwnerTerminal,
	/// The owner socket's `answer_ui` request.
	OwnerSocket,
}

/// A reply and where it came from, as the waiting call receives it.
type Delivery = (AnswerOrigin, AskReply);

/// Cloneable route between the environment's `ask` tool and the host.
#[derive(Clone, Default)]
pub struct AskRoute {
	answered: Arc<Mutex<BTreeMap<Str, Answered>>>,
	pending:  Arc<Mutex<BTreeMap<Str, Arc<flume::Sender<Delivery>>>>>,
}

/// Removes one presenter registration when its future completes or is
/// dropped, without disturbing a newer presenter that reused the call id.
struct PendingRegistration {
	pending: Arc<Mutex<BTreeMap<Str, Arc<flume::Sender<Delivery>>>>>,
	id:      Str,
	sender:  Weak<flume::Sender<Delivery>>,
}

impl Drop for PendingRegistration {
	fn drop(&mut self) {
		let Some(sender) = self.sender.upgrade() else {
			return;
		};
		let mut pending = self.pending.lock();
		if pending
			.get(&self.id)
			.is_some_and(|current| Arc::ptr_eq(current, &sender))
		{
			pending.remove(&self.id);
		}
	}
}

impl AskRoute {
	/// Creates an empty route.
	#[must_use]
	pub fn new() -> Self {
		Self::default()
	}

	/// Delivers the host's reply for the waiting call `id`. Returns `false`
	/// when no dialog with that identity is waiting (already answered, or
	/// the turn was interrupted).
	pub fn answer(&self, id: &str, origin: AnswerOrigin, reply: AskReply) -> bool {
		let Some(sender) = self.pending.lock().remove(id) else {
			return false;
		};
		sender.try_send((origin, reply)).is_ok()
	}

	/// Call identities currently waiting on the host, in filing order.
	#[must_use]
	pub fn answered(&self, id: &str) -> Option<Answered> {
		self.answered.lock().get(&Str::new(id)).cloned()
	}

	/// Records each delivered answer under its question id, with the question as
	/// asked.
	fn journal(&self, questions: &[Question], selections: &[Selection], origin: AnswerOrigin) {
		let mut answered = self.answered.lock();
		for (question, selection) in questions.iter().zip(selections) {
			answered.insert(question.id.clone(), Answered {
				question: question.clone(),
				selection: selection.clone(),
				origin,
			});
		}
	}

	/// Call identities currently waiting for a host answer, in filing order.
	#[must_use]
	pub fn pending(&self) -> Vec<Str> {
		self.pending.lock().keys().cloned().collect()
	}
}

impl AskPresenter for AskRoute {
	fn present<'p>(
		&'p self,
		questions: &'p [Question],
		invocation: Option<&'p str>,
	) -> Pin<Box<dyn Future<Output = Result<Presentation, Fault>> + Send + 'p>> {
		Box::pin(async move {
			let Some(id) = invocation else {
				return Err(Fault::Presenter {
					message: Str::new_static("interactive ask requires a call identity"),
				});
			};
			let (reply, response) = flume::bounded(1);
			let sender = Arc::new(reply);
			let registration = PendingRegistration {
				pending: Arc::clone(&self.pending),
				id:      Str::new(id),
				sender:  Arc::downgrade(&sender),
			};
			self
				.pending
				.lock()
				.insert(registration.id.clone(), Arc::clone(&sender));
			drop(sender);
			let outcome = response.recv_async().await;
			match outcome {
				Ok((origin, AskReply::Answers(selections))) => {
					let selections = align(questions, selections);
					self.journal(questions, &selections, origin);
					Ok(Presentation { selections })
				},
				Ok((_, AskReply::Cancelled)) => Err(Fault::cancelled()),
				Err(_) => Err(Fault::Presenter {
					message: Str::new_static("ask host went away before answering"),
				}),
			}
		})
	}
}

/// Orders the host's selections like the questions and fills any the host
/// skipped, so the presentation always has one selection per question.
fn align(questions: &[Question], mut selections: Vec<Selection>) -> Vec<Selection> {
	questions
		.iter()
		.map(|question| {
			selections
				.iter()
				.position(|selection| selection.id == question.id)
				.map_or_else(
					|| Selection {
						id:           question.id.clone(),
						selected:     Vec::new(),
						custom_input: None,
						note:         None,
						timed_out:    false,
					},
					|at| selections.swap_remove(at),
				)
		})
		.collect()
}

/// A question the route delivered an answer to, with the question as it was
/// asked.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Answered {
	/// Question as it was presented to the user.
	pub question:  Question,
	/// Selection delivered for that question.
	pub selection: Selection,
	/// Where the answer was delivered from.
	pub origin:    AnswerOrigin,
}

#[cfg(test)]
mod tests {
	use omp_tools::ask::OptionItem;

	use super::*;

	fn question(id: &'static str) -> Question {
		Question {
			id:          Str::new_static(id),
			question:    Str::new_static("Which?"),
			header:      None,
			options:     vec![OptionItem {
				label:       Str::new_static("A"),
				description: None,
				preview:     None,
			}],
			multi:       false,
			recommended: Some(0),
		}
	}

	#[tokio::test]
	async fn answers_reach_the_waiting_call_by_identity_in_question_order() {
		let route = AskRoute::new();
		let questions = [question("first"), question("second")];
		let waiting = {
			let route = route.clone();
			let questions = questions.clone();
			tokio::spawn(async move { route.present(&questions, Some("call-1")).await })
		};
		while route.pending().is_empty() {
			tokio::task::yield_now().await;
		}
		assert!(
			!route.answer("call-9", AnswerOrigin::OwnerTerminal, AskReply::Cancelled),
			"unknown identity is ignored"
		);
		assert!(route.answer(
			"call-1",
			AnswerOrigin::OwnerTerminal,
			AskReply::Answers(vec![Selection {
				id:           Str::new_static("second"),
				selected:     vec![Str::new_static("A")],
				custom_input: None,
				note:         None,
				timed_out:    false,
			}]),
		));
		let presentation = waiting.await.expect("task").expect("answered");
		assert_eq!(presentation.selections.len(), 2);
		assert_eq!(presentation.selections[0].id, "first");
		assert!(presentation.selections[0].selected.is_empty());
		assert_eq!(presentation.selections[1].selected, [Str::new_static("A")]);
		assert!(route.pending().is_empty());
	}

	#[tokio::test]
	async fn dropping_presenter_unregisters_call_and_allows_same_id_reuse() {
		let route = AskRoute::new();
		let questions = [question("only")];
		let mut abandoned = route.present(&questions, Some("call-reused"));
		assert!(futures::poll!(abandoned.as_mut()).is_pending());
		assert_eq!(route.pending(), [Str::new_static("call-reused")]);

		drop(abandoned);
		assert!(route.pending().is_empty());

		let mut replacement = route.present(&questions, Some("call-reused"));
		assert!(futures::poll!(replacement.as_mut()).is_pending());
		assert!(route.answer(
			"call-reused",
			AnswerOrigin::OwnerTerminal,
			AskReply::Answers(vec![Selection {
				id:           Str::new_static("only"),
				selected:     vec![Str::new_static("A")],
				custom_input: None,
				note:         None,
				timed_out:    false,
			}]),
		));
		let presentation = replacement.await.expect("replacement answered");
		assert_eq!(presentation.selections[0].selected, [Str::new_static("A")]);
		assert!(route.pending().is_empty());
	}

	#[tokio::test]
	async fn completed_presenter_does_not_remove_a_new_same_id_registration() {
		let route = AskRoute::new();
		let questions = [question("only")];
		let mut first = route.present(&questions, Some("call-race"));
		assert!(futures::poll!(first.as_mut()).is_pending());
		assert!(route.answer(
			"call-race",
			AnswerOrigin::OwnerTerminal,
			AskReply::Answers(Vec::new())
		));

		let mut second = route.present(&questions, Some("call-race"));
		assert!(futures::poll!(second.as_mut()).is_pending());
		first.await.expect("first answered");
		assert_eq!(route.pending(), [Str::new_static("call-race")]);

		assert!(route.answer(
			"call-race",
			AnswerOrigin::OwnerTerminal,
			AskReply::Answers(Vec::new())
		));
		second.await.expect("second answered");
		assert!(route.pending().is_empty());
	}

	#[tokio::test]
	async fn cancel_is_the_user_cancel_fault() {
		let route = AskRoute::new();
		let questions = [question("only")];
		let waiting = {
			let route = route.clone();
			let questions = questions.clone();
			tokio::spawn(async move { route.present(&questions, Some("call-2")).await })
		};
		while route.pending().is_empty() {
			tokio::task::yield_now().await;
		}
		assert!(route.answer("call-2", AnswerOrigin::OwnerTerminal, AskReply::Cancelled));
		let fault = waiting.await.expect("task").expect_err("cancelled");
		assert_eq!(fault, Fault::cancelled());
	}

	#[tokio::test]
	async fn a_call_without_identity_cannot_be_answered() {
		let route = AskRoute::new();
		let fault = route
			.present(&[question("only")], None)
			.await
			.expect_err("no identity");
		assert!(matches!(fault, Fault::Presenter { .. }));
	}
	#[tokio::test]
	async fn delivered_answer_is_journaled_with_the_question_as_asked() {
		let route = AskRoute::new();
		let questions = [question("pick")];
		let waiting = {
			let route = route.clone();
			let questions = questions.clone();
			tokio::spawn(async move { route.present(&questions, Some("call-journal")).await })
		};
		while route.pending().is_empty() {
			tokio::task::yield_now().await;
		}
		assert!(route.answered("pick").is_none(), "nothing is journaled before the user answers");
		assert!(route.answer(
			"call-journal",
			AnswerOrigin::OwnerTerminal,
			AskReply::Answers(vec![Selection {
				id:           Str::new_static("pick"),
				selected:     vec![Str::new_static("A")],
				custom_input: None,
				note:         None,
				timed_out:    false,
			}]),
		));
		waiting.await.expect("task").expect("answered");
		let delivered = route
			.answered("pick")
			.expect("the delivered answer is journaled");
		assert_eq!(delivered.question, questions[0]);
		assert_eq!(delivered.selection.selected, [Str::new_static("A")]);
		assert_eq!(delivered.origin, AnswerOrigin::OwnerTerminal);
	}

	#[tokio::test]
	async fn an_answer_over_the_owner_socket_is_journaled_as_such() {
		let route = AskRoute::new();
		let questions = [question("socket")];
		let waiting = {
			let route = route.clone();
			let questions = questions.clone();
			tokio::spawn(async move { route.present(&questions, Some("call-socket")).await })
		};
		while route.pending().is_empty() {
			tokio::task::yield_now().await;
		}
		assert!(route.answer(
			"call-socket",
			AnswerOrigin::OwnerSocket,
			AskReply::Answers(vec![Selection {
				id:           Str::new_static("socket"),
				selected:     vec![Str::new_static("A")],
				custom_input: None,
				note:         None,
				timed_out:    false,
			}]),
		));
		waiting.await.expect("task").expect("answered");
		assert_eq!(route.answered("socket").expect("journaled").origin, AnswerOrigin::OwnerSocket);
	}
}
