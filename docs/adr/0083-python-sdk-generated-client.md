# 0083. A generated Python client for the extension SDK: what it would replace, and ADR 0048 Decision 2's fired trigger

Status: accepted by the owner 2026-12-07, in conversation, with the recommended answers to O2 to O7. O1 answered 2026-12-07 (see "Owner answers"): the first consumer is `clients/python/omp_sessions.py`. S0 to S2 are done; S3 is done (S3b, 2026-12-08: the real-daemon and session-socket tests run on BuildBuddy; prompt streaming stays skipped, ADR 0069 Deferred 7); S4 is done in code (2026-12-09, `feat/adr0083-s4`): the wheel is built and tested in CI, and attached to a draft omp release only by an owner dispatch. No release has carried it yet. Owner ruling 2026-12-11: status is implemented, not released; the wheel ships with the next omp release the owner cuts.
Date: 2026-12-03
Area: interface

Number: 0083 was free on every `origin/*` and local branch on 2026-12-03. The highest number found on any ref is 0082 (`docs/adr0079-combination`); the base branch stops at 0081.

Research: [rpc-clients.md](../research/rpc-clients.md). This record is the "later client record" that [ADR 0069](0069-rpc-clients.md) (D4, O1) says must exist before any generated client is built.

## Terms

- **SDK**: the Python package `omp`, the extension author's API (`crates/py/python/omp/`).
- **CONTROL**, **DATA**: the extension host child's two sockets (`docs/py/00-overview.md:117-123`). **envd**: the project environment daemon. **Daemon**: `omp serve`, the gRPC inference, auth and blob server. **Session host**: the `omp chat` process that serves `SessionControl`.
- **BSR**: the Buf Schema Registry. **WIRE**: the `buf breaking` category that checks tags and types only.
- **UNVERIFIED**: not confirmed by source or a run. **[INFERENCE]**: the author's reasoning. No build, test or run was made for this record; every claim below was read from the tree at `abb1238eb4`.

## Context

### The owner's decision (2026-12-03, his words)

- ADR 0069 O1: the owner wants the generated gRPC clients **built**, not deferred.
- The first consumer: "el SDK deberia ser generico en python para las extensiones; si es el surface de omp2 mucho menos necesito saber el cliente; y typescript ha sido descartado como surface para extensiones en omp2".
- ADR 0048 Decision 2's trigger: "si procede". The trigger has fired by owner decision (ruling dated 2026-12-07); see "ADR 0048 Decision 2's trigger has fired".
- Reading (the author's translation, to be confirmed in O1): the SDK should be one generic Python SDK for extensions; if the consumer is omp2's own surface, the owner needs to know much less about the client; TypeScript is discarded as an extension surface in omp2.

Stated plainly, as the owner decided: **TypeScript is out as an extension surface. Go has no consumer unless the owner names one.** ADR 0069 Deferred item 8 (Go generation) and the Go-module half of item 9 are therefore closed as not applicable (see "Preconditions").

### What the Python SDK is, from code

**(a) The wire. It is not gRPC.** The extension host is the omp binary re-entered with a hidden argument (`crates/app/src/main.rs:119-130`; `crates/envd/src/exthost/spawn.rs:46`, `:86-87` "Same-binary executable to re-enter"). It holds two sockets.

- **CONTROL** is an inherited descriptor (`spawn.rs:48`, `:589` sets `OMP_EXT_CONTROL_FD` to 3). A frame is a 4-byte big-endian length followed by one JSON object `{kind, correlation, body}`.
  - Python side: `crates/py/python/omp/_host.py:190-208` (decode), `:210-227` (read), `:229-248` (write).
  - Rust side: `crates/envd/src/exthost/control.rs:3776-3798` (read) and `:3814-3835` (write); the cap is 64 MiB (`control.rs:1044-1045`, `crates/py/python/omp/limits.py:24-25`).
  - Every SDK operation that leaves the child goes through `_control_request(operation, **arguments)` (`crates/py/python/omp/__init__.py:243-253`), for example `omp.creds.*` (`crates/py/python/omp/creds.py:177-181`).
  - The Rust supervisor classifies operations by prefix (`control.rs:2378-2402`: `omp.sessions.`, `omp.artifacts.`, `omp.creds.`, `omp.secrets.`, `omp.agents.`).
- **DATA** is a Unix socket named by `OMP_EXT_ENV_SOCKET` (`crates/py/python/omp/env.py:690`). Python calls the native function `_open_environment_scope` (`env.py:708-716`; `crates/py/src/bindings.rs:4102-4146`), which calls `ExtensionEnvClient::connect_uds` (`crates/env/src/client.rs:2876-2893`).
  - Frames are varint-length-delimited protobuf `ClientFrame` and `ServerFrame` (`client.rs:5114-5192`; `crates/proto/proto/omp/env/v1/env.proto:12-15`), 64 MiB cap (`client.rs:5092`).
  - `env.proto` declares no `service`. The six gRPC services are in five other files: `Auth`, `Inference`, `Blob`, `Gateway`, `ForwardProxy`, `SessionControl` (`rg '^service '` over `crates/proto/proto`).
- `omp-py` does not depend on `omp-proto` or `tonic` directly (`crates/py/Cargo.toml`, dependencies); the protobuf types it uses arrive through `omp-env` (`crates/env/Cargo.toml`). No Python file imports a protobuf or gRPC library (search over `crates/py/python`, `crates/py/stub`: the only hits are the OTLP string `http/protobuf` at `telemetry.py:617` and unrelated names).
- **Documentation drift, found here.** `crates/proto/proto/omp/toolhost/v1/toolhost.proto:15-16`, `docs/py/00-overview.md:121` and `:1222`, and `docs/py/11-env.md:1769` call CONTROL varint-framed protobuf. The code is u32 big-endian JSON. The `toolhost` protobuf frames are used for the `__omp-py-worker` health exchange `HostFrame{Ping}` and `WorkerFrame{Pong}` (`crates/envd/src/worker_child.rs:13`, `:95-110`). `control.rs:240-247` imports `toolhost` message types; how those bodies ride inside the JSON frame was not traced (UNVERIFIED).

**(b) Hand-written or generated.** No Python message or protobuf code is generated from the `.proto` files.

- Generated: the Rust types, by `crates/proto/build.rs:49-65` (protox plus tonic-prost-build, into `OUT_DIR`, never committed; amended 2026-12-07, owner decision relayed by the agent: the Rust types are still never committed, but the compiled descriptor set `crates/proto/omp_descriptor_set.bin` is committed and `build.rs` decodes it). They derive serde, and that JSON is "Rust-native serde, not the proto3 JSON mapping (enums as ints, `snake_case` fields)"; bytes are "UTF-8-or-Base64 text" (`build.rs:9-15`).
- Hand-written: the CONTROL JSON on both ends (above); the payload dataclasses (`crates/py/python/omp/events.py:1-6`: "hand-written from `docs/py/05-hooks.md`... Part 4 replaces their source with generation from the shared hook protobuf", not done); Python bytes inside CONTROL use `{"$bytes": base64}` (`_host.py:1182`), a third encoding; the Rust-to-Python translation of DATA frames (`crates/py/src/bindings.rs`, 4,393 lines, imports `env_pb`, `document_pb`, `blob_pb` at `:18-33`); the `omp-stub` fakes (`crates/py/stub/omp/`).
- The one generated Python artefact is the type stub `crates/py/python/_omp.pyi`, from PyO3 introspection (`crates/py/src/bin/stubgen.rs:1-28`, `justfile:333`). It is committed.
- The only machine-checked coupling to the schema is one integer: `omp.limits.SCHEMA_REV = 31` (`limits.py:39-45`) equals `omp_proto::SCHEMA_REV` (`crates/proto/src/lib.rs:51`), pinned by `crates/py/tests/frozen_surface.rs:2703-2722`. No CONTROL revision handshake exists in the code searched (`SCHEMA_REV` and `schema_rev` have no hit in `crates/envd/src/exthost` or `_host.py`). [INFERENCE] none is needed, because both ends are one binary.

**(c) Packaging and release.** The SDK that runs is released inside omp.

- `crates/py/build.rs:118-135` and `:193-203` pack `crates/py/python/` into a frozen bytecode blob with `scripts/pack-pymodules.py`. The extension host child loads `omp._host` from that blob (`spawn.rs:763-771`).
- An extension asks for an API level, not a package version: `omp_api = 1` (`extensions/github/omp.toml:4`) against `API_LEVELS` (`limits.py:12-15`). Each host admits by its own binary (`docs/py/14-deploy.md:372`).
- No extension depends on an SDK distribution. Every `extensions/*/pyproject.toml` has `dependencies = []`, except `forge` and `ci`, which list sibling extensions (`extensions/forge/pyproject.toml:6-8`).
- The only separately versioned Python SDK artefact is `omp-stub`, a typed copy with in-process fakes (`crates/py/stub/pyproject.toml:6-8`, version 0.1.0). `docs/py/14-deploy.md:2011-2014` and `:2644` say it is "published". Nothing in `.github/workflows`, `justfile` or `scripts` builds or uploads it (search for `omp-stub`, `uv publish`, `twine`, PyPI: no hit; omp's own release path is GitHub assets and npm, `justfile:581`, `scripts/gen-npm-packages.py`). It contains no protobuf or gRPC code.
- Native code cannot be frozen: `crates/py/requirements.txt:6-8` ("Only pure wheels work... anything native belongs in site-packages"). A gRPC runtime is native in `grpcio`'s case. Whether a free-threaded 3.14 wheel exists for it, and whether a pure-Python gRPC runtime is acceptable, is UNVERIFIED.

**(d) What a generated Python gRPC client would add or replace.**

- It **replaces nothing** on the extension path. CONTROL and DATA are not gRPC, so no existing Python or Rust line goes away.
- It **adds** a way for Python code to call the daemon's `Auth`, `Inference`, `Blob`, `Gateway` and the session host's `SessionControl`. Rust already does so over a Unix socket (`crates/app/src/attach_cmd.rs:47`, `crates/app/src/auth_gateway_cmd.rs:11-12`, `crates/driver/src/auth_backend.rs:42`, `crates/driver/src/bridges.rs:17`; the daemon listens with `omp_rpc::uds::listen`, `crates/app/src/daemon.rs:400-404`).
- [INFERENCE] An extension holding such a channel would bypass the gating CONTROL applies to `omp.creds.*`, `omp.sessions.*` and `omp.agents.*` (`control.rs:2378-2402`; `docs/py/00-overview.md:123`: policy is enforced host-side, "never by a Python-side check"). The SDK should keep reaching these services through CONTROL.
- Generated **message types** (not a client) could replace the hand-written dataclasses in `events.py`. They would have to match the serde JSON shape above, not proto3 JSON, so a stock protobuf generator would decode CONTROL bodies wrongly. Stock generated types help only if CONTROL carries real protobuf, as the documents claim and the code does not.

**(e) Services an extension author needs.** None of the six directly. The author uses CONTROL operations and the `env/v1` DATA frames (with the `document` and `blob` message types inside them, `bindings.rs:29-33`). The six services matter to out-of-process Python programs: `Gateway` for the Hello handshake, `SessionControl` to observe or drive a session, `Auth`, `Inference`, `Blob`.

### Rules that bind (re-read on the base branch)

- ADR 0048 Decision 2 (`docs/adr/0048-schema-and-serialization-boundaries.md:60-67`): git-versioned schemas, no registry, "every producer and consumer compiles from this workspace"; revisit when "independently released external SDKs consume these `.proto` files (then consider the BSR)". Decision 3 (`:69-78`): no `buf generate`, no BSR remote plugins, no generated SDKs. Decision 4 (`:108-113`): WIRE, because "no generated code leaves the workspace". Generated code is never committed (`:11`).
- ADR 0069 cites these at `:12`, `:65-67` and `:111-112`; on this base they are `:11`, `:64-67` and `:110-111`. Its Context also says `SCHEMA_REV` 29; it is 31.
- Protobuf means `protox`; there is no system `protoc` (cited by ADR 0069 as `AGENTS.md:656`; not re-read here).
- ADR 0036 (Python-only) and ADR 0006 were not re-read in this pass (UNVERIFIED); nothing below touches them.

## ADR 0048 Decision 2's trigger has fired

The trigger is "independently released external SDKs consume these `.proto` files". It has fired, by owner decision dated 2026-12-07: the owner's "si procede" on ADR 0069 O1 (first recorded 2026-12-03) is the answer to that trigger, and ADR 0069 already treats it as fired. This record takes the ruling as given.

ADR 0048 Decision 2 attaches one consequence to a fired trigger. Its text: "Revisit when either happens: independently released external SDKs consume these `.proto` files (then consider the BSR)" (`:63-67`). So Decision 2 (no schema registry) is to be revisited and the BSR considered. The text does not say the registry or the BSR must be adopted, and it does not say how the revisit ends.

| Case | Released with omp? | Consumes `.proto`? | Independent release? |
|---|---|---|---|
| The in-binary SDK (`omp`) | Yes (frozen into the binary, (c)) | No: CONTROL is hand-written JSON, DATA goes through Rust | No |
| `omp-stub` | Intended independent, no pipeline today | No | Not today |
| A generated client wheel built in CI from the same commit and attached to the omp release (version equals omp's) | Yes | Yes | No: every producer and consumer still builds from one commit |
| The same wheel on a public registry on its own cadence | No | Yes | **Yes** |

The table classifies cases by whether they are independent releases. It does not decide the trigger, which has fired by owner decision. The revisit that Decision 2 requires weighs these options:

- **Git-versioned schemas (keep Decision 2).** The client is built from a tag, or from the descriptor set that one `protox` command writes (research note section 5). No external account or token. The wheel version equals the omp version, so the pairing is exact. Costs: consumers outside omp's release take the generated code from an omp release asset; there is no hosted remote generation; compatibility depends on `buf breaking` plus the Hello rules.
- **BSR.** Gives hosted generation and per-language packages, and an independent cadence. It needs an external account, a publishing token and a third-party service in the release path. It contradicts Decision 3 (remote plugins, generated SDKs), so an amendment to 0048 is needed. Its commit identities do not map to `SCHEMA_REV`, which is one manual global counter (`crates/proto/src/lib.rs:45-51`; ADR 0069 Deferred item 4). It cannot describe CONTROL at all, because CONTROL is not protobuf on the wire. [INFERENCE] The registry adds a second source of truth with no consumer that needs it.
- **Recommendation (the proposed outcome of the revisit; not owner-reviewed):** after weighing the BSR, keep git-versioned schemas, released with omp. This record does not amend ADR 0048. If the owner later wants a public registry release, that is a new record that answers BSR versus git for that release and switches `buf breaking` to a source-level category for the packages the client exposes.

## Preconditions of ADR 0069 ("Deferred", items 1 to 9)

| # | Precondition | Status here |
|---|---|---|
| 1 | Capabilities: the daemon advertises `auth`, `inference.native`, `gateway.forward` (`crates/app/src/daemon.rs:395-397`), not `blob.v1`, `inference.turn`, `inference.invoke` (`gateway.proto:15-18`) | **Open.** O2 was accepted as "decide before any client record"; the code is unchanged. Owner question O3 below |
| 2 | Transport: plaintext bearer TCP only through `auth-gateway`; no TLS server | **Narrowed.** A local Python client uses the Unix socket only (`daemon.rs:400-404`). Remote use is out of scope here |
| 3 | WIRE allows renames that break generated code | **Settled by choice, O4.** Recommended: no source-compatibility promise while the client ships only with omp and is pinned to one release; switch to a source-level category if a registry release is chosen |
| 4 | Release identity: one manual global `SCHEMA_REV` (now 31) | **Settled.** Name the artefact by the omp version, never by `SCHEMA_REV` alone; embed `SCHEMA_REV` and test it equals `omp_proto::SCHEMA_REV` |
| 5 | Size limits (tonic `OUT_OF_RANGE`, blob `RESOURCE_EXHAUSTED`) | **Listed.** The Python client sets its message limits to the daemon's 64 MiB cap; a runtime default may be lower (UNVERIFIED for the chosen runtime). Acceptance test in S3 |
| 6 | Reference handshake: the Rust revision override is private | **Listed.** The Python handshake applies the same two rules (abort when the server is older; refuse a client below the minimum); S3 tests them |
| 7 | Streaming coverage needs a scripted provider, test-only today (`DaemonHandle::start_for_test`) | **Open.** Unary conformance can run against a real daemon; streaming conformance is blocked on it (S3) |
| 8 | Go generation (`go_package`, the `thread`/`inference` cycle) | **Closed, not applicable:** Go has no consumer unless the owner names one |
| 9 | Distribution: Go module vs "generated code is never committed"; public API of a hand-written layer | **Go half closed.** Python half: the wheel is built in CI and never committed; the hand-written layer is empty or the smallest handshake helper, because its public API would be a promise |

## Decision (recommendation, not decided)

**D1. The extension SDK keeps reaching omp through CONTROL and DATA.** It never holds a daemon gRPC channel. A generated gRPC client is not part of the `omp` package.

**D2. Build the generated Python gRPC client as a product of the omp build and release.** Same commit, same version, schemas in git, no registry. Generated code is never committed. ADR 0048 Decision 2's trigger has fired (owner decision, 2026-12-07). This decision is the proposed outcome of the revisit it requires; ADR 0048 is not amended.

**D3. Scope: `gateway`, `auth`, `blob`, `inference` and `session` only.** `env`, `toolhost`, `control`, `telemetry`, `ui` and `collab` are not client surfaces.

**D4. Fix the documentation first.** The CONTROL framing text in `toolhost.proto`, `docs/py/00-overview.md` and `docs/py/11-env.md` is corrected to what the code does, before any client record relies on it.

**D5. Generated Python message types for the SDK are a separate, later decision** and wait for the owner's choice about CONTROL's wire (O5).

## Options

| Option | What | Released outside omp | Verdict |
|---|---|---|---|
| A | Do nothing: no generated client | none | Rejected: the owner said build it |
| B | Generate the SDK's message types from the protos and replace the hand-written dataclasses | no | Deferred (D5): needs a serde-shaped generator or CONTROL moved to real protobuf; both are bigger than a client |
| **C** | **Generated gRPC client for D3, built in CI, shipped as an omp release asset** | **no** | **Recommended** |
| D | C on a public registry, on its own cadence, with the BSR | yes | Not recommended: needs a 0048 amendment and the BSR; no consumer needs the cadence |
| E | A client inside the extension host | no | Rejected: bypasses CONTROL gating, and a native gRPC runtime cannot be frozen (`requirements.txt:6-8`) |

## Slices (proposed; none starts before the owner answers)

| Slice | Change | Grounded in | Acceptance tests (to be written) | State |
|---|---|---|---|---|
| S0 | Correct the framing text: `toolhost.proto:15-16` (comment only), `docs/py/00-overview.md:121`, `:1222`, `docs/py/11-env.md:1769` | `control.rs:3776-3835`, `_host.py:222-248` | `check-editing-discipline`, `check-adr-bookkeeping`; `buf breaking` passes (comment-only change) | Done 2026-12-07 (docs and comment only) |
| S1 | Emit the compiled descriptor set from `crates/proto/build.rs` (it already holds `fds`, `build.rs:49`). Amended 2026-12-07 (owner decision, relayed by the agent): the set is committed as `crates/proto/omp_descriptor_set.bin`; `build.rs` decodes that file instead of emitting it; `protox` is a dev-dependency run by `just proto-regen`; the drift test fails CI when a `.proto` changes without regeneration. The Status cell is unchanged by this amendment. | `build.rs:49-65` | `descriptor_set_lists_all_19_files_and_6_services`; `descriptor_set_is_deterministic` | Blocked on O6 (reopens ADR 0069 review item m6) |
| S2 | A generator step writes the Python stubs for D3 into the build output; a guard fails if generated Python is committed | ADR 0048 `:11`; `requirements.txt:6-8` | `generated_python_is_never_tracked`; `generation_is_byte_identical_on_rerun`; `generated_modules_cover_the_five_services_and_import` | Done 2026-12-07 on CPython 3.14t (grpclib 0.4.9, protobuf 7.36.2; O2 as accepted). Generator `scripts/gen-python-client.py`; guard `scripts/check-generated-python.py`; tests `scripts/test_gen_python_client.py` (3 of 3). Wired into the `protobuf` job of `ci.yml` |
| S3 | Handshake helper and unary conformance over the daemon's Unix socket | `daemon.rs:400-404`; ADR 0069 Deferred 5 to 7 | `py_client_hello_equal_rev`; `py_client_aborts_when_server_older`; `py_client_refused_below_minimum`; `py_client_respects_64_mib_limit`; streaming tests blocked on the scripted daemon | Done 2026-12-08 in S3b (branch `feat/adr0083-s3b`): the session-socket tests (ListSessions, Attach) run on a real `omp chat` through `clients/python/omp_chat_host.py`; the prompt test stays skipped (ADR 0069 Deferred 7). Earlier, 2026-12-07: O3 corrected the capability text (`gateway.proto`, comment only); helper `clients/python/omp_hello.py` with 4 handshake tests (`test_omp_hello.py`). O1 consumer `clients/python/omp_sessions.py`: 13 tests run in `test_omp_sessions.py`. `clients/python/omp_daemon.py` starts `$OMP_BIN serve`; `test_py_client_hello_equal_rev_on_real_daemon` and `test_real_daemon_refuses_over_64_mib` run only when `OMP_BIN` is set and are NOT RUN here. The two session-socket tests (unary ListSessions, streaming Attach) are BLOCKED: SessionControl is hosted by the chat run (`crates/app/src/chat_cmd.rs`), not `omp serve`, and no harness starts a chat host yet (ADR 0069 Deferred 5 to 7) |
| S4 | Build the wheel in CI and attach it to the omp release | `.github/workflows/python-wheel.yml`, `scripts/build-python-wheel.py` (the earlier anchor `justfile:581` no longer points at release-asset code, and no step attached assets) | `wheel_version_equals_omp_version`; `wheel_schema_rev_equals_omp_proto` | Done 2026-12-09 on `feat/adr0083-s4`. The wheel holds `omp_client`, `omp_hello`, `omp_sessions` and `omp_daemon`; its version is the workspace `Cargo.toml` version; it is attached by a new owner-only step, not by extending `just package-macos` |

No slice touches the extension SDK, CONTROL, DATA, the daemon's Hello response or any `.proto` field.

## Consequences

- Easier: Python programs can call the daemon and the session host with typed stubs; the Rust and Python contracts are tied to one commit; the documents match the code.
- Prohibited: a daemon gRPC channel inside an extension; committed generated Python; a registry release without a new record.
- Costs accepted: a native or pure-Python gRPC runtime to choose and test on 3.14t; no source-compatibility promise across omp releases; the extension SDK's hand-written CONTROL layer stays hand-written.

## Owner questions

- **O1. Confirm the consumer.** The code shows the extension SDK uses no gRPC, so "the Python SDK for extensions" cannot consume a gRPC client without bypassing CONTROL. Is the first consumer (a) an out-of-process Python program you will name, (b) the SDK's message types (option B), or (c) both? Recommendation: (a), with the SDK unchanged (D1); name the program before S3.
- **O2. Runtime and generator.** Which gRPC runtime for 3.14t, and which generator, given `AGENTS.md` says no system `protoc`? Recommendation: decide by a one-day spike (S2) that proves a wheel installs on 3.14t and the generator accepts the protox descriptor set (both UNVERIFIED).
- **O3. Hello capabilities (ADR 0069 O2, Deferred 1).** Advertise `blob.v1` and the inference ids, or change `gateway.proto:15-18`? Recommendation: change the contract text to what the daemon serves; it adds nothing to the wire.
- **O4. Compatibility promise.** Keep WIRE with no source-compatibility promise, pinned per omp release? Recommendation: yes, until a registry release is chosen.
- **O5. CONTROL wire.** Keep u32 JSON and fix the documents (D4), or move CONTROL to the protobuf the documents describe? Recommendation: keep JSON; a wire move is an existing-server change with its own record.
- **O6. Descriptor set in `omp-proto`.** Reopen ADR 0069's rejection of embedding the descriptor set? Recommendation: yes; S1 needs it and it is additive.
- **O7. Go.** Is there a Go consumer? Recommendation: no; items 8 and 9 stay closed.

## Owner answers (2026-12-07, in conversation)

The owner accepted the Decision and the recommended answers. "Si procede" on ADR 0069 O1 means "yes, proceed".

- **O1, consumer (answered 2026-12-07, owner decision; two reviewer models agreed):** the first consumer is an out-of-process Python program in this repository, `clients/python/omp_sessions.py`. It uses only the generated stubs for D3 services and leaves the extension SDK unchanged (D1). The BuildBuddy extension named in the earlier answer is not this consumer: it calls BuildBuddy's REST API over https (`extensions/buildbuddy/src/omp_buildbuddy/client.py:37-45`) and cannot cancel without gRPC (`client.py:272-278`). A gRPC client for BuildBuddy's own protocol would be a different client, generated from BuildBuddy's schemas, and needs its own record.
- **O2, runtime and generator:** decide by the S2 spike.
- **O3, hello capabilities:** change the contract text in `gateway.proto` to what the daemon serves.
- **O4, compatibility promise:** WIRE only, no source-compatibility promise, pinned per omp release.
- **O5, CONTROL wire:** keep u32 JSON and fix the documents (D4).
- **O6, descriptor set:** reopen ADR 0069's rejection; embed the descriptor set in `omp-proto`.
- **O7, Go:** no consumer; Deferred items 8 and 9 stay closed.

**ADR 0048 Decision 2 revisit: closed.** The owner accepted the recommended outcome: schemas stay versioned in git and are released with omp, with no BSR and no registry. ADR 0048 is not amended. A later public registry release needs its own record.

## Implementation gate

Accepted. S0 may land first; S1 and S2 follow in order, one pull request each, each with its named tests. S3 may proceed now that O1 names a consumer; S4 waited for the real-daemon S3 tests; S3b ran them (#929) and S4 followed.

**O1 answered (owner, 2026-12-07):** the consumer is `clients/python/omp_sessions.py`. S3 proceeds on it. The earlier "settled for now" line is superseded by this answer.

## Status in omp

Status: Implemented in code, not yet released (S0 to S4 done; no omp release has carried the wheel).

- Generated client: the descriptor set is embedded in `omp-proto` (S1); `scripts/gen-python-client.py` (S2) builds `omp_client` from it; the output is a build product and `scripts/check-generated-python.py` fails if it is tracked. The SDK's wire is still hand-written CONTROL JSON plus the Rust `omp-env` DATA client, and no SDK code changed (D1).
- S3 handshake: `clients/python/omp_hello.py` mirrors the Rust Hello checks (`crates/rpc/src/hello.rs`); 4 tests in `test_omp_hello.py`.
- First consumer (O1): `clients/python/omp_sessions.py` lists sessions on the owner socket (`<data_dir>/run/session.sock`, hosted by the chat run, `crates/app/src/chat_cmd.rs` (not `omp serve`)) and sends one prompt. It prints the text of every `stream@1` append event after the Welcome cursor. Gaps, stated in the module: tool arguments and thinking are append streams too, so the text is not only the reply; the end of a turn is not detected (that needs a DOM replica); nothing has run against a real session host.
- S0 is done: the `toolhost.proto` comment, `docs/py/00-overview.md` (two places) and `docs/py/11-env.md` now state the JSON framing. A follow-up pass then corrected the wire text in 11 further `docs/py` chapters (`01-devices.md`, `02-verdicts.md`, `03-params.md`, `04-placement.md`, `05-hooks.md`, `06-policy.md`, `08-context.md`, `10-telemetry.md`, `12-agents.md`, `13-inference.md`, `14-deploy.md`; the first count of nine missed `03` and `05`), the second sentence of `00-overview.md:121`, soft mentions in `05-hooks.md`, `06-policy.md` and `07-ui.md`, `crates/proto/README.md` and `docs/research/rpc-clients.md`. Varint-delimited protobuf is real only for the `__omp-py-worker` child's stdio (`crates/envd/src/worker_child.rs`, `worker_process.rs`), for DATA (`omp.env.v1`), and for the proposed telemetry exporter framing in `10-telemetry.md`.
- Before S3b, local run on CPython 3.14t (no `OMP_BIN`): `test_omp_hello.py` 4 of 4; `test_omp_sessions.py` 13 ran, 4 skipped; `test_gen_python_client.py` 3 of 3; guard ok. The real-daemon and session-socket tests were first run against a built binary in S3b (see the Verified remotely line below).
- Verified remotely at `a5c036310a` (BuildBuddy, debug omp, `just remote remote-python-client-tests`, 17 of 18 tests run, 1 skipped): Hello and the 64 MiB refusal against a real `omp serve`; ListSessions and Attach (Welcome) over `<data_dir>/run/session.sock` of a real `omp chat` with no credentials and no gateway (`clients/python/omp_chat_host.py`). Not verified: prompt streaming (needs a scripted provider in the chat host).
- S4 wheel, owner answers 2026-12-09 (relayed in conversation): (1) the wheel holds `omp_client` plus `omp_hello`, `omp_sessions` and `omp_daemon`; (2) its version is the `[workspace.package]` version of `Cargo.toml`, the version `omp serve` reports as Hello `server_version`; (3) a new CI step attaches it to the GitHub release, and the stale `justfile:581` anchor is not extended. `scripts/build-python-wheel.py` writes a reproducible `omp_client-<version>-py3-none-any.whl` (`Requires-Python: >=3.14`, the pins of `requirements.txt`), embeds `OMP_VERSION` and `SCHEMA_REV` in `omp_client/_build_info.py`, and refuses a client whose `CLIENT_SCHEMA_REV` differs from `omp_proto::SCHEMA_REV`. `.github/workflows/python-wheel.yml` builds and tests it on every manual run; the `attach` job runs only for an owner dispatch on `omp2` with `attach_to_release`, requires the draft release `omp-macos-<commit>` that `package-macos.yml` creates, and never creates a release or replaces an asset. The `protobuf` job in `ci.yml` and `just python-client-tests` run `scripts/test_build_python_wheel.py` with `OMP_BIN` set.
- Verified remotely at `e7b6cbed86` (BuildBuddy, `just remote remote-python-client-tests`, https://app.buildbuddy.io/invocation/a46de872-6dcc-45c4-835b-ae9e0a71564f): `test_build_python_wheel.py` 9 of 9, including `wheel_version_equals_omp_version` and `wheel_schema_rev_equals_omp_proto` with a real `omp serve` (Hello `server_version` equals the wheel version, `schema_rev` equals `SCHEMA_REV`); the other three modules unchanged (3, 4, and 18 with 1 skipped). Not verified: the `attach` job (it needs an owner dispatch and a draft release); installing the wheel with `pip`; a public registry release, which needs a new record.

## References

- [ADR 0069](0069-rpc-clients.md), [ADR 0048](0048-schema-and-serialization-boundaries.md), [rpc-clients.md](../research/rpc-clients.md).
- `docs/py/00-overview.md`, `docs/py/11-env.md`, `docs/py/14-deploy.md`.
- `crates/py`, `crates/env`, `crates/envd/src/exthost`, `crates/proto/build.rs`, `crates/proto/proto/omp/`.
