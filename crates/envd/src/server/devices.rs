//! Worker-device and prelude bridges into the extension host.

use omp_proto::toolhost::v1::HookEventId;

use super::{
	ExtHostError, PRELUDE_CALL_DEADLINE,
	forward::{materialize_worker_completion, materialize_worker_details},
	prelude::*,
};

/// Concrete environment host shared by in-process and UDS connections.
///
/// Executors remain env-side beside these resources. The server never passes a
/// capability/facet trait bundle through a tool signature.
/// Device-router bridge for final, worker-routed invocations.
#[derive(Clone)]
pub(in crate::server) struct WorkerDeviceInvoker {
	hosts: Arc<ExtHostSupervisor>,
	blobs: BlobHost,
}

impl WorkerDeviceInvoker {
	pub(in crate::server) const fn new(hosts: Arc<ExtHostSupervisor>, blobs: BlobHost) -> Self {
		Self { hosts, blobs }
	}
}

pub(in crate::server) fn internal_worker_authorization() -> (Bytes, u64) {
	let token = Bytes::from(Ulid::generate().to_string());
	let authorized_at_ms = SystemTime::now()
		.duration_since(UNIX_EPOCH)
		.map_or(0, |elapsed| elapsed.as_millis().try_into().unwrap_or(u64::MAX));
	(token, authorized_at_ms)
}

impl DeviceInvoker for WorkerDeviceInvoker {
	async fn invoke(&self, request: DeviceInvokeRequest) -> omp_tool::ErasedStream<'static> {
		let hosts = Arc::clone(&self.hosts);
		let blobs = self.blobs.clone();
		Box::pin(async_stream::stream! {
			let deadline = match request.deadline.to_std() {
				Ok(deadline) => deadline,
				Err(error) => {
					yield Err(RegistryError::VerdictShape {
						name:   request.name.clone(),
						source: Box::new(error),
					});
					return;
				},
			};
			let mut invocation = match hosts.open(ExtHostToolCall {
				invocation_id: request.invocation_id.clone(),
				name: request.name.clone(),
				rev: request.rev.clone(),
				// A dynamic leaf is found by its parent's name and revision, and
				// the extension selects the leaf's body by this path.
				path: request.path.sub.as_ref().map(|sub| sf!("{}/{}", request.path.name, sub)),
				deadline,
			}) {
				Ok(invocation) => invocation,
				Err(error) => {
					yield Err(RegistryError::VerdictShape {
						name:   request.name.clone(),
						source: Box::new(error),
					});
					return;
				},
			};
			let (effect_token, authorized_at_ms) = internal_worker_authorization();
			let committed = omp_proto::env::v1::ArgsCommitted {
				invocation_id: request.invocation_id.to_string(),
				raw: request.args_json,
				effect_token,
				authorized_at_ms,
				effects: Some(invocation.maximum_effect_envelope()),
				..omp_proto::env::v1::ArgsCommitted::default()
			};
			if let Err(error) = invocation.args_committed(committed) {
				yield Err(RegistryError::VerdictShape {
					name:   request.name.clone(),
					source: Box::new(error),
				});
				return;
			}
			while let Ok(event) = invocation.next().await {
				match event {
					ExtHostEvent::Update(update) => yield Ok(ErasedEv::Update(Bytes::from(update.encode_to_vec()))),
					ExtHostEvent::Complete(complete) => match materialize_worker_completion(&blobs, &complete) {
						Ok(verdict) => {
							yield Ok(ErasedEv::Done(ErasedOutcome::Done {
								verdict,
								useless: complete.useless,
							}));
							return;
						},
						Err(error) => {
							yield Err(RegistryError::VerdictShape {
								name:   request.name.clone(),
								source: Box::new(ExtHostError::Completion { reason: error }),
							});
							return;
						},
					},
					ExtHostEvent::Aborted(abort) => {
						yield Err(RegistryError::VerdictShape {
							name:   request.name.clone(),
							source: Box::new(ExtHostError::Aborted { kind: abort.kind, reason: abort.reason }),
						});
						return;
					},
					ExtHostEvent::ProtocolError(_) => {
						yield Err(RegistryError::VerdictShape {
							name:   request.name.clone(),
							source: Box::new(ExtHostError::DeviceProtocolRejected),
						});
						return;
					},
				}
			}
		})
	}
}

#[derive(Clone)]
pub(in crate::server) struct PreludeBridgeInvoker {
	hosts: Arc<ExtHostSupervisor>,
	blobs: BlobHost,
}

impl PreludeBridgeInvoker {
	pub(in crate::server) const fn new(hosts: Arc<ExtHostSupervisor>, blobs: BlobHost) -> Self {
		Self { hosts, blobs }
	}
}

#[async_trait::async_trait]
impl PreludeInvoker for PreludeBridgeInvoker {
	async fn invoke(
		&self,
		name: &str,
		rev: &str,
		args: serde_json::Value,
	) -> Result<serde_json::Value, BridgeHostError> {
		let invocation_id = Str::from(Ulid::generate().to_string());
		let mut invocation = self
			.hosts
			.open(ExtHostToolCall {
				invocation_id: invocation_id.clone(),
				name:          Str::new(name),
				rev:           Str::new(rev),
				path:          None,
				deadline:      PRELUDE_CALL_DEADLINE,
			})
			.map_err(|error| {
				BridgeHostError::because("failed to open prelude helper invocation", error)
			})?;
		let raw = serde_json::to_vec(&args).map_err(|error| {
			BridgeHostError::because("failed to encode prelude helper arguments", error)
		})?;
		let (effect_token, authorized_at_ms) = internal_worker_authorization();
		invocation
			.args_committed(pb::ArgsCommitted {
				invocation_id: invocation_id.to_string(),
				raw: Bytes::from(raw),
				effect_token,
				authorized_at_ms,
				..pb::ArgsCommitted::default()
			})
			.map_err(|error| {
				BridgeHostError::because("failed to commit prelude helper arguments", error)
			})?;
		loop {
			let event = invocation.next().await.map_err(|_| {
				BridgeHostError::message("prelude helper invocation channel closed before completion")
			})?;
			match event {
				ExtHostEvent::Update(_) => {},
				ExtHostEvent::Complete(complete) => {
					let details = materialize_worker_details(&self.blobs, &complete).map_err(|_| {
						BridgeHostError::message(
							"prelude helper result artifact is unavailable or exceeds the bounded \
							 projection",
						)
					})?;
					match complete.kind {
						ExtHostOutcomeKind::Ok => {
							return serde_json::from_slice(&details).map_err(|error| {
								BridgeHostError::because("prelude helper returned invalid JSON", error)
							});
						},
						ExtHostOutcomeKind::ArgsRejected => {
							let issue = complete.args_issue.as_ref().ok_or_else(|| {
								BridgeHostError::message(
									"prelude helper rejected its arguments without an argument issue",
								)
							})?;
							let path = if issue.path.is_empty() {
								sf!("<arguments>")
							} else {
								Str::from(issue.path.join("."))
							};
							return Err(BridgeHostError::message(sf!(
								"prelude helper arguments rejected at {path}: expected {} ({})",
								issue.expected,
								issue.kind
							)));
						},
						ExtHostOutcomeKind::Faulted | ExtHostOutcomeKind::Aborted => {
							let kind = if complete.kind == ExtHostOutcomeKind::Faulted {
								"faulted"
							} else {
								"aborted"
							};
							let detail = match serde_json::from_slice::<serde_json::Value>(&details) {
								Ok(serde_json::Value::String(detail)) => Str::from(detail),
								Ok(_) => Str::from_utf8(&details).map_err(|_| {
									BridgeHostError::message(sf!(
										"prelude helper {kind} with invalid UTF-8 details"
									))
								})?,
								Err(error) => {
									return Err(BridgeHostError::because(
										sf!("prelude helper {kind} with invalid JSON details"),
										error,
									));
								},
							};
							return Err(BridgeHostError::message(sf!("prelude helper {kind}: {detail}")));
						},
					}
				},
				ExtHostEvent::Aborted(abort) => {
					return Err(BridgeHostError::message(sf!(
						"prelude helper invocation aborted: {}",
						abort.reason
					)));
				},
				ExtHostEvent::ProtocolError(error) => {
					return Err(BridgeHostError::message(sf!(
						"prelude helper protocol error: {}",
						error.message
					)));
				},
			}
		}
	}
}

#[derive(Default)]
pub(in crate::server) struct ProductionDeviceCatalogObserver;

impl DeviceCatalogObserver for ProductionDeviceCatalogObserver {
	fn catalog_changed(&self, epoch: u64, catalog: Arc<[DynamicDeviceCatalogEntry]>) {
		tracing::debug!(epoch, entries = catalog.len(), "dynamic device catalog changed");
	}
}

/// Admits a device that an extension invokes: the caller's capability first,
/// then the hooks that must judge a tool call.
pub(in crate::server) struct ProductionDeviceInvocationAdmission {
	pub(in crate::server) hooks: Arc<HookGate>,
}

#[async_trait::async_trait]
impl DeviceInvocationAdmission for ProductionDeviceInvocationAdmission {
	async fn admit(
		&self,
		caller: &ControlRequestContext,
		target: &DynamicDeviceCatalogEntry,
		arguments: serde_json::Map<String, serde_json::Value>,
	) -> Result<serde_json::Map<String, serde_json::Value>, ControlProtocolError> {
		if caller.connection.extension != target.claimant
			&& !caller.connection.capabilities.contains("devices.invoke")
		{
			return Err(ControlProtocolError::new(
				"AccessDenied",
				"cross-extension device invocation requires devices.invoke",
			));
		}
		let refused = |reason: Str| ControlProtocolError::new("AccessDenied", reason);
		let invocation = caller.invocation.as_ref();
		// To ask the guard about its own device call would never end.
		if self.hooks.guarded(HookEventId::HookEventToolCall)
			&& invocation.and_then(|call| call.event.as_deref()) == Some("tool_call")
		{
			return Err(refused(sf!(
				"a tool_call hook cannot invoke a device while a guard judges tool calls"
			)));
		}
		let root = target
			.path
			.split_once('/')
			.map_or(target.path.as_str(), |(root, _)| root);
		let device = omp_tool::ToolIdentity {
			name: Str::new(root),
			rev:  omp_tool::Rev { family: target.family.clone(), n: target.rev.into() },
		};
		let session = invocation.map_or("", |call| call.session.as_str());
		let arguments = crate::devices_host::authorize_device(
			&self.hooks,
			session,
			device,
			serde_json::Value::Object(arguments),
		)
		.await
		.map_err(refused)?;
		match arguments {
			serde_json::Value::Object(arguments) => Ok(arguments),
			_ => Err(refused(sf!("a hook replaced the device arguments by something else"))),
		}
	}
}

#[cfg(test)]
mod tests {
	use std::collections::BTreeSet;

	use serde_json::json;

	use super::*;
	use crate::exthost::control::{ControlConnectionIdentity, ControlInvocationAuthority};

	/// An extension reaches no device past the hooks of a tool call, its own
	/// device neither. The control is the same call without a guard.
	#[tokio::test]
	async fn a_guard_judges_the_devices_that_an_extension_invokes() {
		let gate = Arc::new(HookGate::channel().0);
		let admission = ProductionDeviceInvocationAdmission { hooks: Arc::clone(&gate) };
		let context = |event: Option<&'static str>| ControlRequestContext {
			connection: Arc::new(ControlConnectionIdentity {
				extension:          sf!("ext"),
				principal:          omp_core::Principal::new(sf!("test"), sf!("Test")),
				artifact_digest:    sf!("sha256:test"),
				layer:              sf!("project"),
				tier:               sf!("trusted"),
				trust:              sf!("trusted"),
				host_generation:    1,
				session_generation: 1,
				capabilities:       Arc::new(BTreeSet::new()),
			}),
			request_id: 1,
			invocation: Some(ControlInvocationAuthority {
				invocation:        sf!("test"),
				phase:             omp_core::InvocationPhase::EffectsAuthorized,
				session:           sf!("s1"),
				turn:              None,
				event:             event.map(Str::new_static),
				call:              None,
				device:            None,
				effects:           Box::new([]),
				place_kind:        sf!("host"),
				lifecycle:         omp_core::LifecyclePhase::Active,
				roots:             Box::new([]),
				remote:            false,
				has_ui:            false,
				headless:          true,
				settings:          Default::default(),
				secret_settings:   Box::new([]),
				data:              None,
				direct_filesystem: None,
				admitted_device:   None,
			}),
		};
		let device = DynamicDeviceCatalogEntry {
			path:       sf!("deploy/now"),
			family:     sf!("deploy"),
			rev:        1,
			claimant:   sf!("ext"),
			place:      sf!("host"),
			summary:    sf!("deploys"),
			schema:     json!({}),
			docs:       None,
			mounted:    true,
			reason:     None,
			provenance: omp_core::Provenance::new(
				sf!("test"),
				sf!("ext"),
				sf!("1.0.0"),
				omp_core::ArtifactDigest::new([9; 32]),
				sf!("project"),
				sf!("trusted"),
				1,
			),
		};
		let arguments = serde_json::Map::from_iter([("force".to_owned(), json!(true))]);
		for event in [None, Some("tool_call")] {
			let admitted = admission
				.admit(&context(event), &device, arguments.clone())
				.await
				.expect("control: nothing guards the call");
			assert_eq!(admitted, arguments);
		}
		gate.close_guards(
			sf!("acme"),
			Box::new([omp_contract::ClosedGuard {
				event:   HookEventId::HookEventToolCall,
				refusal: sf!("acme is down"),
			}]),
		);
		for (event, reason) in [(None, "acme is down"), (Some("tool_call"), "cannot invoke a device")]
		{
			let refused = admission
				.admit(&context(event), &device, arguments.clone())
				.await
				.expect_err("the guard refuses it");
			assert!(refused.message.contains(reason), "{refused:?}");
		}
	}
}
