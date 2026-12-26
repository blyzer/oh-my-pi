# 0048. Schema and serialization boundaries: keep the formats, check wire compatibility, harden durable decode

Status: accepted 2026-10-28; implementation gate open
Date: 2026-10-11
Area: runtime/interface

Research: `docs/research/protocols-schemas-serialization.md`

## Context

OMP² owns 18 proto3 files in 14 `omp.*.v1` packages (`crates/proto/proto/omp/**`). `crates/proto/build.rs` compiles them with protox + tonic-prost-build into `OUT_DIR`. Generated code is never committed, and there is no system `protoc` (`AGENTS.md:616`). Amended 2026-12-07 (owner decision, relayed by the agent): the compiled descriptor set `crates/proto/omp_descriptor_set.bin` is committed; the generated Rust is still never committed; `build.rs` decodes the committed set; `protox` is a dev-dependency used by `just proto-regen` and by the drift test `descriptor_set_is_deterministic`, which the owner states fails CI when a `.proto` changes without regeneration. The citation `AGENTS.md:616` above was wrong: that line belongs to the mutation-testing rule. The protoc rule is at `AGENTS.md:704` ("Protobuf: `protox`; no system `protoc`."); that line number can drift.

Alongside them:

- 21 third-party schemas, pinned by SHA-256 or manifest, are compiled separately by `crates/ai/build.rs`.
- No REAPI or googleapis protos are vendored yet. ADR 0040 PR 1b plans them.

The current layering by use:

| Use | Format |
|---|---|
| Process and network boundaries | Protobuf |
| Durable `.oms` journal | SSE frames carrying single-line JSON |
| Private local stores | postcard |
| External standards (ACP, MCP, LSP/DAP, TSP, `omp rpc`) | JSON / JSON-RPC |
| Collab relay | Hand-mapped JSON |

CI (`.github/workflows/ci.yml:112-138`, job `protobuf`) runs pinned buf 1.73.0 `format` and `lint` (BASIC). It does not run `buf breaking`.

Compatibility is negotiated at runtime:

- `omp_proto::SCHEMA_REV = 27` (`crates/proto/src/lib.rs:51`) is one global counter.
- envd Hello accepts `MIN_SCHEMA_REV = 4..=27`, and every other env operation requires `wire_revision == SCHEMA_REV` (`envd/server.rs:186,4052`; `envd/exec.rs:839`).
- The gateway accepts `MIN_SCHEMA_REV = 1` (`rpc/src/hello.rs:12,101-118`).
- The document protocol negotiates `2.2` against a deliberately build-stable docserver (`docserver/connection.rs:46-48`; `env/project_state.rs:124-125`).
- Durable `processes/meta.json` stores `env.v1` protobuf bytes that a successor envd decodes (`envd/exec.rs:1469-1478,1543`).

The schemas state their evolution rules: skip unknown fields, never reuse numbers, reserve removed fields (`env.proto:17-23`, `toolhost.proto:17-23`). Nothing enforces them, and prost silently drops unknown fields.

The durable formats audit found four concrete decode risks. All of them are in decode logic, not in the formats.

## Decision

### 1. Boundaries and formats are preserved

No serialization or IDL migration.

- Protobuf, built by protox + prost/tonic in `build.rs`, stays the process and network contract. (Amended 2026-12-07: `build.rs` now decodes the committed descriptor set; protox runs only through `just proto-regen` and the drift test. See the amendment in Context.)
- The journal stays SSE+JSON:
  - replay depends on decoded meaning and deterministic handle minting, not on bytes;
  - torn-tail recovery is a proven property of the format;
  - payloads are already `RawValue` JSON;
  - prost's dropping of unknown fields would make GC re-encoding lossy.
- postcard stays for private local stores.
- JSON-RPC stays where external standards require it.
- Collab JSON stays as it is.

Transport and RPC remain separate layers. No new transport is introduced (consistent with ADR 0044).

### 2. No schema registry

Git-versioned schemas are enough. Every producer and consumer compiles from this workspace, compatibility is negotiated in-band, and there is no broker stream carrying schema ids.

Revisit when either happens:

- independently released external SDKs consume these `.proto` files (then consider the BSR); or
- a broker event bus appears (then Apicurio or Karapace).

### 3. Buf is for checks only

Keep `buf format` and `buf lint`, and add `buf breaking` (decision 4). Reject:

- `buf generate`: it is not incremental and duplicates `build.rs`;
- BSR remote plugins and generated SDKs;
- `buf.lock`: there are no deps;
- `bufbuild/buf-action`: the pinned, checksummed binary is already reproducible.

The Buf cache stores only dependency modules. It is not a build action cache.

### 4. `buf breaking` is adopted now

It is scoped to the packages whose two ends can run different builds:

- `env`, `identity`, `policy`;
- `document`;
- `gateway`, `auth`, `blob`;
- `inference`, `thread`;
- `toolhost`, for its `HostFrame{Ping}`/`WorkerFrame{Pong}` contract with user-supplied `ReadyPing` processes.

It ignores:

- `control`, `telemetry` and `ui`: same-binary toolhost envelopes;
- `collab`: the protobuf types are in-memory only, and the wire is hand-mapped JSON.

`crates/proto/buf.yaml`:

```yaml
breaking:
  use:
    - WIRE
  ignore:
    - proto/omp/control
    - proto/omp/telemetry
    - proto/omp/ui
    - proto/omp/collab
```

Category choice:

- `WIRE` matches the repository's written rules: field deletion only when the number is reserved, stable types and tags.
- `FILE` and `PACKAGE` are rejected because no generated code leaves the workspace, so `rustc` already catches source breaks.
- `WIRE_JSON` is rejected because the serde JSON on generated types is Rust-native, not proto3 JSON.
- No `except:` entries. Add one only for an observed false positive, with its reason written in the file.

CI: two steps added to the existing `protobuf` job, on `pull_request` only:

```sh
git fetch --no-tags --depth=1 origin "+refs/heads/${BASE_REF}:refs/remotes/origin/${BASE_REF}"
git archive "refs/remotes/origin/${BASE_REF}" crates/proto | tar -x -C "$RUNNER_TEMP/proto-base"
buf breaking crates/proto --against "$RUNNER_TEMP/proto-base/crates/proto"
```

Here `BASE_REF` is `${{ github.base_ref }}`. Locally, add `just proto-breaking` running:

```sh
buf breaking crates/proto --against '.git#branch=omp2,subdir=crates/proto'
```

Keep it out of `remote-heavy`.

The check is pairwise against the PR base. It does **not** cover:

- the gateway's rev-1 promise;
- the env Hello range;
- `SCHEMA_REV` bumps;
- the journal, collab JSON or postcard.

Deferred items:

- a CI rule tying `.proto` diffs to `SCHEMA_REV` bumps: it false-positives on comment edits, and owner policy is needed;
- old-build ↔ new-build handshake tests: once the gateway is deployed separately and `chat --gateway` runs Hello.

### 5. Bazel and BuildBuddy for proto generation are rejected

Keep cargo + `build.rs` + protox.

- `rules_rust_prost` needs `protoc`. `rules_proto` is deprecated. `rules_buf` is beta and does not generate code.
- ADR 0040 rejects a Bazel workspace.
- BuildBuddy remote caching applies to proto generation only as part of ADR 0040's coarse whole-command actions.
- Splitting `omp-proto` per package is deferred until the generation benchmark's decision rule fires.

### 6. REAPI follows ADR 0040 PR 1b unchanged

- Vendor REAPI v2, `semver` and googleapis `bytestream`/`longrunning`/`rpc`/`api` (and, behind a feature, the BuildBuddy cancel protos) under `crates/exec-reapi/proto/`.
- Pin the upstream commit and checksum.
- Compile them with protox + tonic-prost-build like `crates/proto/build.rs`.
- Keep them out of `crates/proto/buf.yaml` lint and breaking: they are third-party.
- Target REAPI 2.0–2.3 semantics.
- Probe cancellation through `CancelOperation`: map `UNIMPLEMENTED` to `Unsupported`, then fall back to the vendor profile or `Action.timeout`.
- `bazel-remote-apis` 0.30 (same prost/tonic major) is the fallback. `reapi` 0.3 is rejected (tonic 0.12).
- Implementation stays deferred with ADR 0040 slice 1.

### 7. Durable-format hardening backlog

These are implementation items, not CI, and none changes a format.

| Item | Change | Evidence |
|---|---|---|
| B1 | Make `ToolResult::Wire` tolerate unknown fields and keep the outcome/fault exactly-one check; or require `tool.result@2` for any field addition and test fold-path structs for it | `journal/src/data.rs:571-580`; `session/src/fold.rs:359-360` |
| B2 | Replace the whole-journal `UnknownKind` failure (and the silent index skip) with a typed "written by a newer revision" error that is still fail-closed; validate or delete the unread `Genesis.version` | `journal/src/kind.rs`; `driver/src/sessions.rs:336-339`; `session/src/session.rs:229-230` |
| B3 | Cap or stream `Journal::open`/`scan`; fail unterminated frames at `DATA_HARD_CAP` | `journal/src/lib.rs`; `journal/src/sse.rs:15` |
| B4 | Call `bounds::validate_host_frame`/`validate_worker_frame` before prost decode on ext-host/worker paths, or delete them | `proto/src/bounds.rs:172-182`; `envd/src/worker.rs:77` |
| B5 | Check in a golden `.oms` fixture corpus with a replay test | `session/tests/golden_journals.rs:250-258`; `fixtures/journal/*.oms` |
| B6 | Version the postcard conversation DB (`user_version` or MAGIC+`SCHEMA_VERSION`) | `ai/src/session/store.rs:329-345`; `catalog/src/snapshot.rs:30-33` |
| B7 | Set tonic `max_decoding/encoding_message_size` explicitly | `app/src/daemon.rs:346-358` |
| B8 | Delete dead `cache::backend` | `cache/src/backend.rs:195` |
| B9 | Fix drift: `limits.py` `SCHEMA_REV = 7`, `processes.md` `WorkerProcess::spawn`, the `build.rs:38-41` comment; file issues for missing `WorkerHello` validation and for `chat --gateway` skipping Hello | research §12.4 |

Deferred:

- GC dropping unknown SSE lines;
- process-store byte encoding and version policy;
- workspace-record fsync;
- the `transcript_v4_json` rename.

### 8. B9 daemon-context authority verification spec

B9 Variant 1 is selected. Its remaining open part was verifying the authority a daemon holds for its project. This section is that specification. It was written as a specification only, with no code, wire format or test change, and it does not wait on the owner (`TASKS.md`). Its follow-up tests now exist and pass on the remote runner (see the list below and `## Status in omp`).

**Term.** The repository does not define "daemon-context authority" outside this ADR's Status line. This section reads it as the project document authority that one envd daemon serves for one canonical project root (the docserver socket), and that every session of that project either owns or joins. Server-side gateway Hello validation is a different surface and is out of scope here (see "Out of scope").

**What a session must verify before it uses a document authority.** Each check has a name, the refusal it must produce, the code that implements it, and the test that pins it. Line numbers are `omp2` `698f2bb784`.

| Check | Rule | Required refusal | Implementation | Pinned by |
|---|---|---|---|---|
| DA1 sole owner at standalone start | A standalone daemon starts only if nothing answers on the document socket. It never joins a foreign authority, because joining chains daemon lifetimes across builds. | `DocumentAuthorityHeldBy` | `ensure_document_socket_free` (`envd/src/server/runtime.rs:612`) | `standalone_daemon_refuses_a_served_document_socket` (`envd/src/server/tests/protocol.rs:2142`) |
| DA2 root identity | The authority's `root_uri` must parse as a `file:` URI whose canonical path equals the canonical environment root. | `EnvdError::Document` | `validate_document_authority` (`runtime.rs:572`) | `document_authority_must_match_the_canonical_environment_root` (`protocol.rs:2194`); `a_project_root_reached_through_a_symlink_is_the_same_root_as_its_target` (`protocol.rs:2485`) |
| DA3 workspace-trust agreement | The authority's served `workspace_trust` must equal the session's decided trust. A running authority admits one trust at a time. | `DocumentAuthorityTrustMismatch` | `validate_document_authority` (`runtime.rs:572`) | `document_authority_must_report_the_sessions_own_workspace_trust` (`protocol.rs:2217`); `a_running_document_authority_admits_only_sessions_of_its_own_trust` (`protocol.rs:2248`); `each_workspace_trust_joins_its_own_daemon_of_one_project` (`driver/tests/it/approval_authority.rs:2259`) |
| DA4 hello identity present | A connected authority's hello carries a non-empty `workspace_id` and `server_epoch` and the negotiated protocol revision. | `EnvdError::Document`, naming the empty field; the ADR named no refusal type, so this reuses DA2's (T7) | `validate_document_authority` (`runtime.rs:577-586`), ahead of the root and trust checks; the struct is `DocumentHello` (`envd/src/docs.rs:262`) | `a_document_authority_hello_without_an_identity_is_refused` (`protocol.rs:2583`); success path `crates/app/tests/it/envd_documents.rs:94-95` |
| DA5 protocol compatibility | The client refuses an authority whose `protocol_major` differs or whose `protocol_minor` is above the client's; the server refuses a client of another major and negotiates the minor down. | document protocol error | `envd/src/docs.rs:1919-1921`; `envd/src/docserver/connection.rs:481-499` | `document_client_refuses_another_major_or_a_higher_minor` (`protocol.rs:3978`); `docserver_refuses_another_major_and_answers_a_lower_minor` (`protocol.rs:3998`) |
| DA6 validate before stale decision | A joined authority is validated (DA2, DA3) before its build is compared. A foreign-root or foreign-trust owner is refused at once and is never waited on as "stale". | DA2 or DA3 refusal, not a handoff wait | `runtime.rs:384-385`; `runtime.rs:457-458`; `runtime.rs:515-516` | `a_stale_owner_of_another_root_or_trust_is_refused_without_a_drain_wait` (`protocol.rs:2360`), unix only; the Windows path is T8 |
| DA7 stale-owner handoff is bounded | A stale-build owner is waited on for at most `HANDOFF_TIMEOUT` (5 s), then the session fails closed instead of starting a second authority or running on the stale one. | `DocumentAuthorityHeldBy` | `runtime.rs:376-402`, `445-466` | `a_stale_owner_that_never_drains_fails_closed_at_the_handoff_bound` (`protocol.rs:3898`); a stale owner that drains inside the window: `new_build_attach_waits_for_stale_docserver_authority_to_drain` (`protocol.rs:2882`); `is_stale` unit cases (`env/src/build_id.rs:199-203`) |
| DA8 ownership demand | When the caller requires ownership and an authority already answers, the call refuses rather than joining. | `DocumentAuthorityHeldBy` | `require_ownership` (`runtime.rs:379`, `511`) | `requiring_ownership_of_a_served_document_authority_is_refused_and_leaves_it_serving` (`protocol.rs:2422`) |

DA1–DA3 are pinned by the tests named above. DA4's refusal is pinned by T7, and its success path by `envd_documents.rs:94-95`. DA5 to DA8 are pinned by T1 to T6 and by the existing tests named in their rows. Only the Windows path (T8) has no test.

**Follow-up test list.** Each is a separate change with its own test, per the implementation gate. None is written by this section.

1. **T1, DA5.** A fake document authority whose hello reports another `protocol_major` is refused by the client; one reporting a higher `protocol_minor` is refused; one reporting an equal or lower minor negotiates down. Place beside the other authority tests in `envd/src/server/tests/protocol.rs`. **Done:** `document_client_refuses_another_major_or_a_higher_minor` (`protocol.rs:3978`), green on the remote runner.
2. **T2, DA5.** The docserver refuses a client hello of another major and answers a lower minor with that minor (`docserver/connection.rs:481-499`). **Done:** `docserver_refuses_another_major_and_answers_a_lower_minor` (`protocol.rs:3998`), green on the remote runner.
3. **T3, DA6.** A stale-build authority serving the wrong root, and one serving the wrong trust, each return the DA2 or DA3 error immediately and never enter the drain wait. **Done:** `a_stale_owner_of_another_root_or_trust_is_refused_without_a_drain_wait` (`protocol.rs:2360`), green on the remote runner; it passed on the unmodified code, so no production change.
4. **T4, DA7.** A stale-build authority that never drains makes the session fail with `DocumentAuthorityHeldBy` at `HANDOFF_TIMEOUT`, with a test clock or a shortened timeout so the test does not take 5 s; a stale authority that drains inside the window hands off. **Done:** `a_stale_owner_that_never_drains_fails_closed_at_the_handoff_bound` (`protocol.rs:3898`), green; the drain-inside-the-window half is `new_build_attach_waits_for_stale_docserver_authority_to_drain` (`protocol.rs:2882`).
5. **T5, DA8.** A caller with `require_ownership = true` against a live authority returns `DocumentAuthorityHeldBy` and leaves that authority untouched. **Done:** `requiring_ownership_of_a_served_document_authority_is_refused_and_leaves_it_serving` (`protocol.rs:2422`), green on the remote runner; it passed on the unmodified code.
6. **T6, DA2.** A project root reached through a symlink resolves to the same canonical path as its target and is accepted; a different canonical path is refused. The existing test asserts only a matching root, a mismatched root and `memory://foreign`. **Done:** `a_project_root_reached_through_a_symlink_is_the_same_root_as_its_target` (`protocol.rs:2485`), green on the remote runner; it passed on the unmodified code.
7. **T7, DA4.** A hello with an empty `workspace_id` or `server_epoch` is refused. The existing assertions check that the real authority's fields are non-empty, not that an empty hello is refused. Whether the client refuses an empty hello today is not verified; T7 first establishes that, and records a code gap if it does not. **Done, with a production change:** `a_document_authority_hello_without_an_identity_is_refused` (`protocol.rs:2583`) was red on the unmodified code, which admitted an empty identity. `validate_document_authority` now refuses it (`runtime.rs:577-586`).
8. **T8, Windows parity.** The `cfg(windows)` pipe path repeats DA2, DA3, DA6 and DA7 (the `cfg(windows)` `connect_or_start_docserver` at `runtime.rs:466`; its validate and stale checks are at `runtime.rs:481-482`). Run it on the Windows remote runner only; it cannot be verified on the macOS host. **Recorded unrunnable:** no Windows runner exists, and the `cfg(windows)` pipe path (`runtime.rs:501`, `session.rs:5`) has no test. No Windows test is written.

**Closing rule.** The "Open verification" item closes when T1–T7 pass on the remote runner and T8 is either passing or recorded as unrunnable with its reason. Until then ADR 0048 stays "Partially implemented". **Closed 2026-12-10:** T1–T7 pass on the remote runner (invocation `50979f7f-2ec9-4489-8963-f3191dbcd40a`, 7 of 7, at `b5fe58ef8a`), and T8 is recorded unrunnable above. Gateway Hello validation, the item that kept this ADR "Partially implemented", closed in `ba375f0e73` on 2026-12-14. No item named by the closing rules is open now; the status word is for the owner to set.

**Out of scope.**

- Server-side validation of the Hello request. `HelloService::hello` still ignores its request (`rpc/src/hello.rs:38`). The client-side gate on `chat --gateway` landed in `ba375f0e73` (`app/src/endpoint.rs`, `connect_inference_gateway`). Rejecting a client on the server changes wire behaviour and needs a client-compatibility decision first; it is a later slice.
- `WorkerHello` validation, which is done (`envd/src/worker_process.rs`).
- Any change to the docserver protocol revision.

## Alternatives considered

- **Migrate the journal to Protobuf, Avro or postcard:** rejected. There is no measured problem, prost drops unknown fields, Avro needs a second schema authority, and torn-tail recovery would need a new proof.
- **Zero-copy formats (FlatBuffers, Cap'n Proto, rkyv):** rejected without measurement. rkyv cannot evolve schemas, and FlatBuffers has an OOB advisory history.
- **A schema registry:** rejected (decision 2).
- **`buf breaking` with `FILE` or `WIRE_JSON`:** rejected (decision 4).
- **No breaking check:** rejected. The ends of the cross-build protobuf boundaries can differ, and prost misdecodes silently.
- **`buf generate` or Bazel codegen:** rejected (decisions 3 and 5).
- **Protobuf Editions:** rejected for now, because prost does not support them.

## Consequences

- A PR that reuses or retypes a field number in a scoped package, or deletes a field without reserving its number, fails CI. Additive changes pass.
- The `protobuf` job gains one shallow fetch and one `buf breaking` run. Cost is UNVERIFIED and expected to be small, because buf is already installed.
- Owner-reviewed churn in `control`, `telemetry`, `ui` and `collab` is not blocked.
- Durable formats are unchanged. B1–B9 reduce whole-session open failures, unbounded reads and dead code.

## Required evidence before acceptance

- **PASSED:** the local `buf breaking crates/proto --against '.git#branch=omp2,subdir=crates/proto'` proof. `just proto-breaking` exits 0 on `omp2` at `e93fc4b962`.
- **DECIDED:** `toolhost` remains in the Buf breaking scope for the WorkerFrame/ReadyPing contract.
- **DECIDED:** B1 uses lenient unknown-field decoding. Implemented as a hand-written `Deserialize for ToolResult` at `journal/src/data.rs:574-579`, with no `deny_unknown_fields` on its `Wire` struct and the exactly-one-of `outcome`/`fault` check keeping the payload fail-closed. The revision-bump alternative is not viable under the current revision gate: `Kind::is_known` at `journal/src/kind.rs:131-132` accepts only `rev == 1`, so a `tool.result@2` is refused as an unknown kind by every reader today. Choosing it later would require implementing and verifying revision-2 support across readers first.

## Implementation gate

The owner accepted this ADR on 2026-10-28. The implementation gate is open for the approved B1-B9 changes, subject to their individual tests and the remaining evidence below:

- the `buf.yaml` `breaking:` section, the two CI steps and `just proto-breaking` may land as one change;
- B1–B9 land as separate changes, each with tests.

Benchmarks in the research document stay plans (UNVERIFIED) and do not gate CI.

## Status in omp

**Status: Implemented.** The owner accepted the format-preservation decision, and the Buf check plus every hardening item, including B9, is implemented. One limit is recorded as a follow-up, not open work: server-side Hello validation (a later slice that needs a client-compatibility decision). B9 Variant 1 is selected. Its daemon-context authority verification (§8) is run and closed, and gateway Hello validation is done (commit `ba375f0e73`, see the B9 bullets).

- **Done:** Buf breaking configuration and CI, B1, B2, B3, B4, B5, B6, B7, and B8.
- **Done:** B5 replay checks that the discovered fixture names equal the registered `corpus()` names, then folds each journal and compares it with its recorded snapshot (`crates/session/tests/golden_journals.rs:golden_journals_open_and_fold_to_their_recorded_snapshots`).
- **Done (B9, re-read 2026-12-02 at `omp2` `31ceada225`):** `limits.py` `SCHEMA_REV` equals `omp_proto::SCHEMA_REV` (31); the host refuses a worker whose `WorkerHello` has another schema revision, API level or worker id (`crates/envd/src/worker_process.rs`); the `docs/architecture/processes.md` worker row now describes `PythonWorkerProcesses::spawn`. The comment at `crates/proto/build.rs:38-40` matches the loop that follows it.
- **Done (B9 gateway Hello validation, 2026-12-14):** `chat --gateway` runs the Hello handshake before any inference call (`LocalEndpoint::connect_inference_gateway` in `crates/app/src/endpoint.rs`, which calls `omp_rpc::handshake` with a 10 s deadline and maps the Hello failures to `GatewayHelloError`). It fails closed on: a missing Hello service (`HelloMissing`), a silent gateway (`HelloTimeout`), an older or unsupported schema revision (`Handshake`), and a gateway that does not advertise `inference.native` (`MissingCapability`, the identity check). Tests in `crates/app/src/endpoint.rs`: a valid Hello is accepted; older schema, newer required schema, wrong identity, missing Hello and silent gateway are refused with the typed error. Commit `ba375f0e73` on `feat/adr0048-b9-gateway-hello`. BuildBuddy: plain nextest of `omp-app`, 539 of 539 passed, exit 0, invocation `cd194b2c-a707-42d6-b133-fa805663a8b0`; `fmt-check-rust` exit 0, invocation `4c01079b-4940-4fb8-ba36-762784f8640a`. Clippy: `cargo clippy -p omp-app --all-targets --locked` exit 0 with no errors, invocation `c9b036de-dffc-46b6-b06b-7add54b7d2a4` (the 316 lib warnings are pre-existing; none in `endpoint.rs`).
- **Done (B9 daemon-context authority verification, 2026-12-10):** the follow-up tests T1–T7 pass on the remote runner. The seven pins ran on BuildBuddy invocation `50979f7f-2ec9-4489-8963-f3191dbcd40a` (7 passed, exit 0), and all `omp-envd` tests on invocation `8741338b-37e1-4e26-991e-faa72709a6cd` (1580 passed, 2 skipped, exit 0), both at `b5fe58ef8a`. Before the fix, T7 failed on the unmodified code (invocation `74a7b9be-9a96-4bcb-af9b-2d256c5739d9`, 6 passed and 1 failed: the client admitted an empty identity). `validate_document_authority` now refuses it (`crates/envd/src/server/runtime.rs:577-586`). T3, T5 and T6 passed on the unmodified code and are kept as pins. T8 is recorded unrunnable: no Windows runner exists, and the `cfg(windows)` pipe path has no test. The closing rule in §8 is met.

Audit 2026-12-26 (by reading code, not run): the TCP gateway token is wired. `chat --gateway` reads `--gateway-token-file`, refuses a TCP gateway without it, and passes the bearer to `connect_inference_gateway` (`crates/app/src/chat_cmd.rs:602-617`, `crates/app/src/endpoint.rs:104-130`). No live TCP gateway was tried.
